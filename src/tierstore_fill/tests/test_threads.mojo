# =============================================================================
# test_threads.mojo: calls from several threads: single flight, a stalled
# upstream, a stop while a call waits, an object that was written again.
#
# Nothing here measures time. A call's wait runs out on the `ManualClock` the
# test moves; a GET is held in the store by a gate until the test lets it
# go; threads meet on `Flag`s.
# =============================================================================

from std.memory import ArcPointer
from std.testing import assert_equal, assert_true

from async_rt.runtime.named_thread import NamedThread, ThreadBody
from objectstore import StoreGate
from tierstore_fill import FILL_STOPPED, FILL_TIMEOUT
from tierstore_fill.testing import Flag, Rig, TestClient, file_bytes
from tierstore_upstream import bytes_of
from tstr_codec import TreeDigest


def _slice(bytes: List[UInt8], offset: Int, size: Int) -> List[UInt8]:
    var out = List[UInt8](capacity=size)
    for i in range(offset, offset + size):
        out.append(bytes[i])
    return out^


struct FetchBody(ThreadBody):
    """A thread that fetches the first `length` bytes of `key` and says how
    it ended."""

    var client: TestClient
    var key: String
    var length: UInt64
    var done: ArcPointer[Flag]
    var ok: Bool
    var kind: UInt8
    var message: String

    def __init__(out self, client: TestClient, key: String, length: UInt64, done: ArcPointer[Flag]):
        self.client = client.copy()
        self.key = key
        self.length = length
        self.done = done.copy()
        self.ok = False
        self.kind = 255
        self.message = String()

    def run(mut self) raises:
        try:
            _ = self.client.fetch(self.key, 0, self.length)
            self.ok = True
        except e:
            self.kind = e.kind
            self.message = e.message
        self.done[].raise_()


struct SpanBody(ThreadBody):
    """A thread that asks the file `digest` of `size` bytes at `offset` of
    `key`, and keeps the bytes it was given."""

    var client: TestClient
    var key: String
    var offset: UInt64
    var size: UInt64
    var digest: TreeDigest
    var bytes: List[UInt8]
    var message: String

    def __init__(out self, client: TestClient, key: String, offset: UInt64, size: UInt64, digest: TreeDigest):
        self.client = client.copy()
        self.key = key
        self.offset = offset
        self.size = size
        self.digest = digest
        self.bytes = List[UInt8]()
        self.message = String()

    def run(mut self) raises:
        try:
            var held = self.client.span(self.digest, self.size, self.key, self.offset)
            self.bytes = _slice(file_bytes(held.path), Int(held.offset), Int(self.size))
        except e:
            self.message = String(e)


struct ReleaseBody(ThreadBody):
    """A thread that lets a held GET go once `after` is given."""

    var gate: StoreGate
    var after: ArcPointer[Flag]

    def __init__(out self, var gate: StoreGate, after: ArcPointer[Flag]):
        self.gate = gate^
        self.after = after.copy()

    def run(mut self) raises:
        self.after[].wait()
        _ = self.gate.release()


def test_two_threads_asking_one_pack_fill_each_cell_once() raises:
    """Two threads ask the two halves of a pack of three cells (the middle
    cell is in both) at once: both get their bytes, the store is asked for
    the pack once (one HEAD) and every cell is read once (3 MiB in all).
    Catches: a second fill of a pack in flight, and a cell fetched for each
    of the callers that wait for it."""
    var rig = Rig("fill_single_flight")
    var pack = bytes_of(3 * 1048576, 11)
    rig.put("packs/sf", pack)
    var first = _slice(pack, 0, 1_572_864)
    var second = _slice(pack, 1_572_864, 1_572_864)
    var a = NamedThread[SpanBody](
        "span-a", SpanBody(rig.client(), "packs/sf", 0, 1_572_864, TreeDigest.of(Span(first)))
    )
    var b = NamedThread[SpanBody](
        "span-b", SpanBody(rig.client(), "packs/sf", 1_572_864, 1_572_864, TreeDigest.of(Span(second)))
    )
    var got_a = a.join()
    var got_b = b.join()
    assert_equal(got_a.message, "")
    assert_equal(got_b.message, "")
    assert_equal(got_a.bytes, first)
    assert_equal(got_b.bytes, second)
    assert_equal(rig.heads(), 1)
    assert_equal(rig.got(), 3 * 1048576)
    rig.stop()


def test_a_call_to_a_stalled_upstream_runs_out_on_the_injected_clock() raises:
    """A GET that the store holds makes the call raise `FILL_TIMEOUT` once
    the service's clock has passed the 50 ms bound, and the wait is given
    up: the held GET that goes on afterwards ends with the service. Catches:
    a call that waits for ever for a store that does not answer."""
    var rig = Rig("fill_stalled", 3, 50)
    rig.put("obj/s", bytes_of(100_000))
    var gate = rig.hold_gets("obj/s")
    var done = ArcPointer[Flag](Flag())
    var asker = NamedThread[FetchBody]("fetch-s", FetchBody(rig.client(), "obj/s", 1000, done))
    gate.wait_parked()
    rig.clock.advance_ns(100_000_000)
    var ended = asker.join()
    assert_equal(ended.kind, FILL_TIMEOUT)
    assert_equal(ended.message, "FillError: `obj/s`: the range of 1000 bytes at 0 was not there in 50 ms")
    _ = gate.release()
    rig.stop()


def test_a_stop_answers_the_call_that_waits() raises:
    """A call waits for a GET the store holds; `stop` answers it `the fill
    service is stopped` at once, and ends the threads once the GET the store
    held returns. Catches: a call left waiting by a service that stopped."""
    var rig = Rig("fill_stop_waiting")
    rig.put("obj/w", bytes_of(100_000))
    var gate = rig.hold_gets("obj/w")
    var done = ArcPointer[Flag](Flag())
    var asker = NamedThread[FetchBody]("fetch-w", FetchBody(rig.client(), "obj/w", 1000, done))
    gate.wait_parked()
    var releaser = NamedThread[ReleaseBody]("release-w", ReleaseBody(gate^, done))
    rig.stop()
    var ended = asker.join()
    _ = releaser.join()
    assert_equal(ended.kind, FILL_STOPPED)
    assert_equal(ended.message, "FillError: the fill service is stopped")


def test_an_object_written_again_is_served_after_the_node_learns_it() raises:
    """A file of a pack whose cell the node holds is asked again after the
    object was written again with other bytes: the cell it holds is the
    old object's, so the client's check refuses it; the next call is of the
    new object (a new HEAD, a new entry) and is served. Catches: an
    old object's bytes served for a new one, and a node that never learns
    that a key changed."""
    var rig = Rig("fill_rewritten")
    var old = bytes_of(1_100_000, 1)
    rig.put("packs/h", old)
    var client = rig.client()
    var first = _slice(old, 0, 500_000)
    _ = client.span(TreeDigest.of(Span(first)), 500_000, "packs/h", 0)
    var heads = rig.heads()
    var new = bytes_of(1_100_000, 2)
    rig.put("packs/h", new)
    var want = _slice(new, 600_000, 400_000)
    var digest = TreeDigest.of(Span(want))
    var refused = String()
    try:
        _ = client.span(digest, 400_000, "packs/h", 600_000)
    except e:
        refused = String(e)
    assert_true(refused.startswith("FillError: `packs/h`: the 400000 bytes at 600000 hash to "))
    assert_equal(rig.heads(), heads)
    var held = client.span(digest, 400_000, "packs/h", 600_000)
    assert_equal(_slice(file_bytes(held.path), 600_000, 400_000), want)
    assert_equal(rig.heads(), heads + 1)
    rig.stop()


def test_a_service_of_one_upstream_is_refused() raises:
    """The engine thread keeps one upstream for its HEADs and the GET workers
    have the others, so one upstream is not enough. Catches: a service that
    starts with no worker to read with."""
    var said = String()
    try:
        _ = Rig("fill_one_upstream", 1)
    except e:
        said = String(e)
    assert_equal(
        said, "FillError: the fill needs at least two upstreams, one for its HEADs and one for its GETs, 1 given"
    )


def main() raises:
    test_two_threads_asking_one_pack_fill_each_cell_once()
    test_a_call_to_a_stalled_upstream_runs_out_on_the_injected_clock()
    test_a_stop_answers_the_call_that_waits()
    test_an_object_written_again_is_served_after_the_node_learns_it()
    test_a_service_of_one_upstream_is_refused()
