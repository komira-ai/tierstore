# =============================================================================
# test_failures.mojo: what the fill does when the store fails a call: a HEAD
# that fails, a GET that fails and is tried again, an object that is gone or
# written again while its GET is held, an entry that cannot be opened, and an
# ask whose client gave up before the engine thread began it.
#
# Nothing here measures time. A store call is held by a gate until the test
# lets it go (or makes it fail); the injected clock is moved by the test;
# threads meet on `Flag`s and on the gates.
# =============================================================================

from std.memory import ArcPointer
from std.os import makedirs
from std.testing import assert_equal, assert_true

from async_rt.runtime.named_thread import NamedThread, ThreadBody
from clock import MonotonicClock
from objectstore import GATE_PRE, Path, STORE_OP_HEAD, StoreError
from tierstore_cache import EntryStore, PackId
from tierstore_fill import FILL_FAILED, FILL_MISS, FILL_TIMEOUT, etag_root, generation_of
from tierstore_fill.testing import Flag, Rig, TestClient, file_bytes
from tierstore_upstream import bytes_of
from tstr_codec import TreeDigest


def _slice(bytes: List[UInt8], offset: Int, size: Int) -> List[UInt8]:
    var out = List[UInt8](capacity=size)
    for i in range(offset, offset + size):
        out.append(bytes[i])
    return out^


struct Asker(ThreadBody):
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


struct Spanner(ThreadBody):
    """A thread that asks the file `digest` of `size` bytes at 0 of `key` and
    says how it ended."""

    var client: TestClient
    var key: String
    var size: UInt64
    var digest: TreeDigest
    var message: String

    def __init__(out self, client: TestClient, key: String, size: UInt64, digest: TreeDigest):
        self.client = client.copy()
        self.key = key
        self.size = size
        self.digest = digest
        self.message = String()

    def run(mut self) raises:
        try:
            _ = self.client.span(self.digest, self.size, self.key, 0)
        except e:
            self.message = String(e)


def test_a_failed_head_fails_the_call_with_the_stores_words() raises:
    """The HEAD that names the object's size and generation is answered with
    an error that is not a 404: the call raises a failure that is not a
    miss, and carries the store's words. Catches: a failed HEAD told as a
    miss (`NoSuchKey`), and a call left waiting for a HEAD that failed."""
    var rig = Rig("fill_head_fails")
    rig.put("obj/h", bytes_of(100_000))
    var gate = rig.endpoint.gate(STORE_OP_HEAD, "obj/h", GATE_PRE)
    var done = ArcPointer[Flag](Flag())
    var asker = NamedThread[Asker]("ask-h", Asker(rig.client(), "obj/h", 1000, done))
    gate.wait_parked()
    _ = gate.release_with(StoreError.throttled(String("slow down")))
    var ended = asker.join()
    assert_equal(ended.kind, FILL_FAILED)
    assert_true(ended.message.startswith("FillError: `obj/h`: "))
    assert_true(ended.message.find("slow down").or_else(-1) >= 0)
    rig.stop()


def test_a_get_that_fails_is_tried_again_and_the_call_is_served() raises:
    """The first GET of a range fails on the wire: the engine asks again, the
    second GET is served, and the call gets its bytes with no new HEAD.
    Catches: a call failed by one lost GET, and a retry that starts over
    with a HEAD."""
    var rig = Rig("fill_get_retried")
    var object = bytes_of(100_000, 6)
    rig.put("obj/t", object)
    var gate = rig.hold_gets("obj/t")
    var done = ArcPointer[Flag](Flag())
    var asker = NamedThread[Asker]("ask-t", Asker(rig.client(), "obj/t", 1000, done))
    gate.wait_parked()
    _ = gate.release_with(StoreError.transport(String("reset by peer")))
    var ended = asker.join()
    assert_true(ended.ok)
    assert_equal(rig.heads(), 1)
    var got = rig.client().fetch("obj/t", 0, 1000)
    assert_equal(_slice(file_bytes(got.path), 0, 1000), _slice(object, 0, 1000))
    rig.stop()


def test_an_object_deleted_while_its_get_is_held_is_a_miss() raises:
    """The store answers the held GET 404 after the object was deleted: the
    engine asks where the object is, the new HEAD finds nothing, and the call
    raises a miss. Catches: a deleted object told as a failure of the fill,
    and a node that goes on with the pack of the deleted object."""
    var rig = Rig("fill_deleted")
    rig.put("obj/d", bytes_of(100_000))
    var gate = rig.hold_gets("obj/d")
    var done = ArcPointer[Flag](Flag())
    var asker = NamedThread[Asker]("ask-d", Asker(rig.client(), "obj/d", 1000, done))
    gate.wait_parked()
    rig.mem.delete(Path.parse("obj/d"))
    _ = gate.release_with(StoreError.not_found(String("gone")))
    var ended = asker.join()
    assert_equal(ended.kind, FILL_MISS)
    assert_equal(ended.message, "FillError: `obj/d` is not in the upstream")
    rig.stop()


def test_an_object_written_again_while_its_get_is_held_is_told_to_ask_again() raises:
    """The held GET is answered 404 after the object was written again with
    other bytes: the new HEAD names another generation, so the fill does not
    put the new object's bytes into the old pack's entry, and the call
    raises a failure that says to ask again. Catches: the new object's bytes
    filled into the entry of the old one."""
    var rig = Rig("fill_rewritten_in_flight")
    rig.put("obj/r", bytes_of(100_000, 1))
    var gate = rig.hold_gets("obj/r")
    var done = ArcPointer[Flag](Flag())
    var asker = NamedThread[Asker]("ask-r", Asker(rig.client(), "obj/r", 1000, done))
    gate.wait_parked()
    rig.put("obj/r", bytes_of(100_000, 2))
    _ = gate.release_with(StoreError.not_found(String("moved")))
    var ended = asker.join()
    assert_equal(ended.kind, FILL_FAILED)
    assert_equal(ended.message, "FillError: `obj/r`: the object was written again in the upstream; ask again")
    rig.stop()


def test_a_head_that_fails_while_the_engine_asks_again_is_asked_again_later() raises:
    """A held GET is answered 404, and the HEAD the engine then makes to find
    the object fails on the wire: the engine waits (on the injected clock),
    asks again once the clock has moved, and, the copy that answered 404 not
    being tried again, ends the call with a failure of the fill. Catches: a
    call left waiting for ever after a lost HEAD of a second look."""
    var rig = Rig("fill_locate_retried", 3, 1_000_000_000)
    rig.put("obj/l", bytes_of(100_000, 3))
    var gate = rig.hold_gets("obj/l")
    var done = ArcPointer[Flag](Flag())
    var asker = NamedThread[Asker]("ask-l", Asker(rig.client(), "obj/l", 1000, done))
    gate.wait_parked()
    var head = rig.endpoint.gate(STORE_OP_HEAD, "obj/l", GATE_PRE)
    _ = gate.release_with(StoreError.not_found(String("moved")))
    head.wait_parked()
    _ = head.release_with(StoreError.transport(String("reset by peer")))
    # The engine arms its wait at the clock it reads when it hears of the
    # failure, so the clock goes on in small steps until the call has ended.
    var real = MonotonicClock()
    var steps = 0
    while not done[].is_up():
        rig.clock.advance_ns(100_000_000)
        _ = done[].cv.wait_until(real, real.now_ns() + 1_000_000)
        steps += 1
        assert_true(steps < 100_000)
    var ended = asker.join()
    assert_equal(ended.kind, FILL_FAILED)
    assert_true(ended.message.startswith("FillError: `obj/l`: the fill failed at cell "))
    rig.stop()


def test_an_object_written_again_while_its_get_runs_is_refused_and_then_served() raises:
    """The object is written again with other bytes while the GET of its
    range is held: the GET reads the new object, which the worker sees is not
    the generation asked for, and the client's check refuses the range (its
    bytes hash to another digest); the node then learns the key, and the next
    call is served from the new object. Catches: the new object's bytes
    served for the old one's digest, and a key the node never learns again."""
    var rig = Rig("fill_rewritten_while_getting")
    var old = bytes_of(100_000, 1)
    var new = bytes_of(100_000, 2)
    rig.put("obj/w", old)
    var gate = rig.hold_gets("obj/w")
    var client = rig.client()
    var asker = NamedThread[Spanner](
        "span-w", Spanner(client, "obj/w", 50_000, TreeDigest.of(Span(_slice(old, 0, 50_000))))
    )
    gate.wait_parked()
    rig.put("obj/w", new)
    _ = gate.release()
    var refused = asker.join()
    assert_true(refused.message.startswith("FillError: `obj/w`: the 50000 bytes at 0 hash to "))
    var want = _slice(new, 0, 50_000)
    var held = client.span(TreeDigest.of(Span(want)), 50_000, "obj/w", 0)
    assert_equal(_slice(file_bytes(held.path), 0, 50_000), want)
    rig.stop()


def test_an_entry_that_cannot_be_opened_fails_the_call_naming_why() raises:
    """The data file of the pack's entry cannot be opened (a directory is in
    its place): the call raises a failure of the fill that says at which cell
    and why. Catches: a call left waiting for an entry that never opens, and
    a failure that does not say why."""
    var rig = Rig("fill_open_fails")
    rig.put("obj/o", bytes_of(100_000))
    var root = etag_root(generation_of(rig.mem.head(Path.parse("obj/o")).etag))
    var paths = EntryStore(rig.dir).paths_of(PackId(String("obj/o"), root^))
    makedirs(paths.data(), exist_ok=True)
    var done = ArcPointer[Flag](Flag())
    var asker = NamedThread[Asker]("ask-o", Asker(rig.client(), "obj/o", 1000, done))
    var ended = asker.join()
    assert_equal(ended.kind, FILL_FAILED)
    assert_true(ended.message.startswith("FillError: `obj/o`: the fill failed at cell "))
    assert_true(ended.message.find("open data file").or_else(-1) >= 0)
    rig.stop()


def _queued(client: TestClient) -> Int:
    """The asks the client's service holds now."""
    ref shared = client._shared[]
    shared.lock.lock()
    var n = len(shared.asks)
    shared.lock.unlock()
    return n


def test_an_ask_given_up_before_the_engine_begins_it_is_dropped() raises:
    """Two asks (`obj/y`, `obj/b`) wait behind a held HEAD and the engine
    takes both at once; while it is held in the HEAD of `obj/y`, both
    clients give up (the injected clock moves past their bound, and the test
    waits until each call has ended). The engine then drops the ask of
    `obj/b`: it reads nothing for it. Catches: a HEAD and a fill for a call
    that is over."""
    var rig = Rig("fill_given_up", 3, 50)
    rig.put("obj/y", bytes_of(100_000))
    rig.put("obj/b", bytes_of(100_000, 4))
    var first = rig.endpoint.gate(STORE_OP_HEAD, "obj/z", GATE_PRE)
    var second = rig.endpoint.gate(STORE_OP_HEAD, "obj/y", GATE_PRE)
    var client = rig.client()
    var done_z = ArcPointer[Flag](Flag())
    var done_y = ArcPointer[Flag](Flag())
    var done_b = ArcPointer[Flag](Flag())
    var asker_z = NamedThread[Asker]("ask-z", Asker(client, "obj/z", 1000, done_z))
    first.wait_parked()
    var asker_y = NamedThread[Asker]("ask-y", Asker(client, "obj/y", 1000, done_y))
    var asker_b = NamedThread[Asker]("ask-b", Asker(client, "obj/b", 1000, done_b))
    var spins = 0
    while _queued(client) < 3:
        spins += 1
        assert_true(spins < 100_000_000)
    _ = first.release()
    second.wait_parked()
    var heads = rig.heads()
    spins = 0
    while not (done_y[].is_up() and done_b[].is_up()):
        rig.clock.advance_ns(100_000_000)
        spins += 1
        assert_true(spins < 100_000_000)
    _ = second.release()
    var ended_z = asker_z.join()
    var ended_y = asker_y.join()
    var ended_b = asker_b.join()
    assert_equal(ended_z.kind, FILL_MISS)
    assert_equal(ended_y.kind, FILL_TIMEOUT)
    assert_equal(ended_b.kind, FILL_TIMEOUT)
    rig.stop()
    # The engine thread has ended: the one HEAD it was held in has reached the store, and none for the ask given up.
    assert_equal(rig.heads(), heads + 1)


def main() raises:
    test_a_failed_head_fails_the_call_with_the_stores_words()
    test_a_get_that_fails_is_tried_again_and_the_call_is_served()
    test_an_object_deleted_while_its_get_is_held_is_a_miss()
    test_an_object_written_again_while_its_get_is_held_is_told_to_ask_again()
    test_a_head_that_fails_while_the_engine_asks_again_is_asked_again_later()
    test_an_object_written_again_while_its_get_runs_is_refused_and_then_served()
    test_an_entry_that_cannot_be_opened_fails_the_call_naming_why()
    test_an_ask_given_up_before_the_engine_begins_it_is_dropped()
