# =============================================================================
# test_parts.mojo: the parts of the fill that its threads are made of, each
# on its own: the answer of an ask, a GET's sink, the check of a GET's
# generation, a start that fails part way, the join of the threads, and a
# file the client cannot read back.
# =============================================================================

from std.memory import ArcPointer
from std.testing import assert_equal, assert_true

from async_rt.runtime.named_thread import NamedThread, ThreadBody
from clock import ManualClock, MonotonicClock
from containers.slab import Slab
from objectstore import SharedInMemoryConditionalStore
from runtime_paths import test_tmpdir
from tierstore_cache import EntryStore
from tierstore_fetch import FetchEngine, UPSTREAM_PRECONDITION_FAILED, UPSTREAM_TRANSPORT
from tierstore_fill import FILL_MISS, FILL_STOPPED, FillBudget, FillConfig, FillEntry, FillError, generation_of
from tierstore_fill.service import _join_all, _spawn, _unwind
from tierstore_fill.worker import WorkerBody
from tierstore_fill.shared import _Ask, _GetLink, _Shared, _Worker
from tierstore_fill.testing import Endpoint, Rig, upstreams_of
from tierstore_fill.worker import _Sink, check_generation
from tierstore_upstream import CutStore, bytes_of
from tstr_codec import TreeDigest


def test_the_first_answer_of_an_ask_is_the_only_one() raises:
    """An ask answered with a failure is not answered again: the later answer
    with bytes is refused, and the ask keeps the failure. Catches: an answer
    that overwrites the one a client already holds."""
    var ask = _Ask(1, String("k"), 0, 10, False)
    assert_true(ask.finish_failed(FillError(FILL_MISS, String("FillError: first"))))
    assert_true(not ask.finish_ok(String("path"), 10, 10))
    var given = ask.given()
    assert_equal(given.kind, Int(FILL_MISS))
    assert_equal(given.message, "FillError: first")


def test_a_fill_error_is_its_message_when_written() raises:
    """A `FillError` written as text is its one-line message. Catches: an
    error that prints its kind or nothing."""
    var error = FillError(FILL_STOPPED, String("FillError: the fill service is stopped"))
    assert_equal(String(error), "FillError: the fill service is stopped")


def test_an_empty_chunk_is_not_handed_to_the_engine_thread() raises:
    """A store that gives the sink a chunk of no bytes leaves the GET as it
    was: nothing is handed over, so no answer is told and the worker does not
    wait for a chunk the engine thread will never take. Catches: a worker
    that waits for ever for the engine to take an empty chunk."""
    var link = ArcPointer[_GetLink](_GetLink())
    var sink = _Sink(link, ArcPointer[_Shared](_Shared()))
    var none = List[UInt8]()
    sink.take_chunk(Span(none))
    var pending = List[UInt8]()
    var seen = link[].collect(pending)
    assert_true(not seen.answered)
    assert_equal(len(pending), 0)
    assert_true(link[].is_taken())


def test_a_chunk_of_a_cancelled_get_is_refused() raises:
    """A chunk offered after the engine cancelled the GET is not kept and the
    sink raises, so the store stops reading. Catches: a cancelled GET that
    goes on reading the object."""
    var link = ArcPointer[_GetLink](_GetLink())
    var sink = _Sink(link, ArcPointer[_Shared](_Shared()))
    link[].cancel()
    var chunk = bytes_of(10)
    var said = String()
    try:
        sink.take_chunk(Span(chunk))
    except e:
        said = String(e)
    assert_equal(said, "FillError: the GET was cancelled")


def test_a_body_is_of_the_asked_generation_only_when_its_etag_names_it() raises:
    """A store answer with the ETag of the generation asked for is no
    failure; one with no ETag is a transport failure that says why; one with
    another object's ETag is a precondition failure that names the
    generation the object holds. Catches: bytes of another object taken for
    the asked one, and an answer with no ETag taken for a good one."""
    var etag = String('"0123456789abcdef0123456789abcdef"')
    var asked = generation_of(etag)
    assert_true(not check_generation(etag, asked))
    var missing = check_generation(String(), asked).value().copy()
    assert_equal(missing.kind, UPSTREAM_TRANSPORT)
    assert_equal(missing.reason, "the store's answer has no ETag: which object its bytes are of cannot be told")
    assert_true(not missing.actual)
    var other = generation_of(String('"fedcba9876543210fedcba9876543210"'))
    var wrong = check_generation(String('"fedcba9876543210fedcba9876543210"'), asked).value().copy()
    assert_equal(wrong.kind, UPSTREAM_PRECONDITION_FAILED)
    assert_equal(wrong.reason, String("the object holds another generation (", other, ")"))
    assert_true(wrong.actual.value() == other)


struct Offers(ThreadBody):
    """A thread that offers its sink a chunk and says how that ended."""

    var sink: _Sink
    var said: String

    def __init__(out self, var sink: _Sink):
        self.sink = sink^
        self.said = String()

    def run(mut self) raises:
        var chunk = bytes_of(10)
        try:
            self.sink.take_chunk(Span(chunk))
        except e:
            self.said = String(e)


def test_a_get_cancelled_while_its_chunk_waits_to_be_taken_stops() raises:
    """A worker that handed a chunk and waits for the engine thread to take
    it stops with `the GET was cancelled` once the GET is cancelled, though
    the chunk was never taken. Catches: a worker that waits for ever for an
    engine thread that cancelled its GET."""
    var link = ArcPointer[_GetLink](_GetLink())
    var offered = NamedThread[Offers]("offers", Offers(_Sink(link, ArcPointer[_Shared](_Shared()))))
    var pending = List[UInt8]()
    var spins = 0
    while len(pending) == 0:
        _ = link[].collect(pending)
        spins += 1
        assert_true(spins < 100_000_000)
    assert_equal(len(pending), 10)
    link[].cancel()
    var ended = offered.join()
    assert_equal(ended.said, "FillError: the GET was cancelled")


struct Waits(ThreadBody):
    """A thread that runs until its worker cell is told to stop."""

    var cell: ArcPointer[_Worker]

    def __init__(out self, cell: ArcPointer[_Worker]):
        self.cell = cell.copy()

    def run(mut self) raises:
        var real = MonotonicClock()
        while not self.cell[].is_stopping():
            _ = self.cell[].cv.wait_until(real, real.now_ns() + UInt64(5_000_000))


struct Ends(ThreadBody):
    """A thread that ends at once, raising `message` if it has one."""

    var message: String

    def __init__(out self, message: String):
        self.message = message

    def run(mut self) raises:
        if self.message.byte_length() > 0:
            raise Error(self.message)


def test_a_start_that_fails_part_way_stops_and_joins_the_threads_it_made() raises:
    """The threads a start made before it failed are told to stop and are all
    joined (one that raised is not reported); the shared state is stopping, so
    no call is accepted. Catches: a failed start that leaves threads
    running."""
    var shared = ArcPointer[_Shared](_Shared())
    var cells = List[ArcPointer[_Worker]]()
    var threads = Slab[NamedThread[Waits]](capacity=2)
    for i in range(2):
        var cell = ArcPointer[_Worker](_Worker())
        threads.append(NamedThread[Waits](String("wait-", i), Waits(cell)))
        cells.append(cell^)
    _unwind(shared, cells, threads)
    assert_equal(len(threads), 0)
    assert_true(shared[].is_stopping())
    assert_true(cells[0][].is_stopping())
    assert_true(cells[1][].is_stopping())
    var failing = Slab[NamedThread[Ends]](capacity=1)
    failing.append(NamedThread[Ends]("ends", Ends(String("it broke"))))
    _unwind(shared, cells, failing)
    assert_equal(len(failing), 0)


def test_a_thread_that_cannot_be_started_stops_the_ones_started_before_it() raises:
    """The engine thread cannot be started (its name is too long for a
    thread): the start raises the thread's own error, and the two GET workers
    started before it are stopped and joined, with the service stopping so no
    call is accepted. Catches: a failed start that leaves workers running, and
    one that hides why it failed."""
    var mem = SharedInMemoryConditionalStore()
    var endpoint = Endpoint(CutStore[SharedInMemoryConditionalStore](mem.clone()))
    var upstreams = upstreams_of(endpoint, 3)
    var heads = upstreams.take_at(2)
    var clock = ManualClock(start_ns=0)
    var store = EntryStore(String(test_tmpdir(), "/fill_spawn"))
    var engine = FetchEngine[FillBudget, ManualClock, FillEntry](
        FillBudget(2), clock.copy(), FillConfig().engine_config()
    )
    var shared = ArcPointer[_Shared](_Shared())
    var cells = List[ArcPointer[_Worker]]()
    var threads = Slab[NamedThread[WorkerBody[Endpoint, ManualClock]]](capacity=2)
    var said = String()
    try:
        _ = _spawn(
            String("w-"),
            String("an-engine-name-too-long"),
            shared,
            upstreams,
            2,
            heads^,
            engine^,
            store^,
            clock,
            UInt64(5),
            cells,
            threads,
        )
    except e:
        said = String(e)
    assert_true(said.startswith("NamedThread an-engine-name-too-long: a thread name is at most 15 bytes"))
    assert_equal(len(threads), 0)
    assert_equal(len(cells), 2)
    assert_true(shared[].is_stopping())
    assert_true(cells[0][].is_stopping())
    assert_true(cells[1][].is_stopping())


def _joined(engine: String, workers: List[String]) raises -> String:
    """What `_join_all` raises (empty if nothing) for an engine thread that
    ends with `engine` and worker threads that end with `workers`."""
    var threads = Slab[NamedThread[Ends]](capacity=len(workers))
    for i in range(len(workers)):
        try:
            threads.append(NamedThread[Ends](String("end-", i), Ends(workers[i])))
        except e:
            return String("no thread: ", String(e))
    try:
        _join_all(NamedThread[Ends]("end-engine", Ends(engine)), threads)
    except e:
        return String(e)
    return String()


def test_the_threads_are_all_joined_and_the_first_failure_is_raised() raises:
    """With every thread ending well nothing is raised; a failure of a worker
    thread is raised once all are joined; when the engine thread and a worker
    both failed, the engine thread's is the one raised. Catches: a stop that
    hides a thread's failure, and one that raises the later of two."""
    var calm = List[String]()
    calm.append(String())
    calm.append(String())
    assert_equal(_joined(String(), calm), "")
    var broken = List[String]()
    broken.append(String())
    broken.append(String("worker broke"))
    assert_true(_joined(String(), broken).find("worker broke").or_else(-1) >= 0)
    var said = _joined(String("engine broke"), broken)
    assert_true(said.find("engine broke").or_else(-1) >= 0)
    assert_true(said.find("worker broke").or_else(-1) < 0)


def test_a_file_cut_short_after_its_fill_is_not_served() raises:
    """A range whose cells are filled is asked again after its `.pack` file
    was cut to nothing: the client cannot read the bytes back and raises a
    failure that says so, instead of a digest it would have computed over
    nothing. Catches: a span handed out for a file that no longer holds its
    bytes."""
    var rig = Rig("fill_cut_short")
    var pack = bytes_of(1_200_000, 4)
    rig.put("packs/t", pack)
    var client = rig.client()
    var want = List[UInt8](capacity=500_000)
    for i in range(500_000):
        want.append(pack[i])
    var digest = TreeDigest.of(Span(want))
    var held = client.span(digest, 500_000, "packs/t", 0)
    with open(held.path, "w") as file:
        file.write(String())
    var said = String()
    try:
        _ = client.span(digest, 500_000, "packs/t", 0)
    except e:
        said = String(e)
    assert_equal(
        said,
        "FillError: `packs/t`: the bytes of the range cannot be read back: the file ends 500000 bytes before the range"
        " does",
    )
    rig.stop()


def main() raises:
    test_the_first_answer_of_an_ask_is_the_only_one()
    test_a_fill_error_is_its_message_when_written()
    test_an_empty_chunk_is_not_handed_to_the_engine_thread()
    test_a_chunk_of_a_cancelled_get_is_refused()
    test_a_get_cancelled_while_its_chunk_waits_to_be_taken_stops()
    test_a_body_is_of_the_asked_generation_only_when_its_etag_names_it()
    test_a_start_that_fails_part_way_stops_and_joins_the_threads_it_made()
    test_a_thread_that_cannot_be_started_stops_the_ones_started_before_it()
    test_the_threads_are_all_joined_and_the_first_failure_is_raised()
    test_a_file_cut_short_after_its_fill_is_not_served()
