# =============================================================================
# test_put_answers.mojo: what a put does with each answer of the store
# (crates/tierstore/src/server/verbs/tree_put_tests.rs; docs/design/
# trees-for-users.md, sections 3.3 to 3.5).
#
# The put runs against a store in memory that logs every request as
# `<VERB> <key> <status>` and answers from a script: once, or always, for a
# verb and a key. The clock is virtual: a wait moves it on and is logged, so
# the waits are asserted as numbers, never timed.
#
# A request that got no answer is raised in komira's words for it
# (`s3_send_error`), from a store that fails its first request so.
# =============================================================================

from std.collections import Optional
from std.os import makedirs, remove
from std.testing import assert_equal, assert_false, assert_true

from http_client.error import HTTP_ERROR_CONNECT_FAILED, HTTP_ERROR_NONE, HTTP_ERROR_STALLED
from objectstore.types import STORE_ERR_NOT_SENT, STORE_ERR_STALLED, STORE_ERR_TRANSPORT, StoreError
from objectstore_s3.errors import s3_send_error
from tstr_codec import TreeDigest

from tierstore_trees.folder_tree import FolderTree, tree_from_folder
from tierstore_trees.memory_store import MemoryStore
from tierstore_trees.seams import CountingDice, LinesSpeaker, VirtualTicks
from tierstore_trees.store import Body, KeyPage, TreeStore, answer_text, tried_again
from tierstore_trees.testing import scratch, write_file
from tierstore_trees.tree_lock import LockKind
from tierstore_trees.tree_put import Put, root_expiry

comptime FOLDER = "cas/"
comptime MIB = 1 << 20


def _repeat(byte: String, count: Int) -> List[UInt8]:
    var out = List[UInt8](capacity=count)
    var b = byte.as_bytes()[0]
    for _ in range(count):
        out.append(b)
    return out^


def _small(name: String) raises -> String:
    """A folder of `a.txt` (10 bytes) and `sub/b.txt` (20 bytes): one pack."""
    var root = scratch(name)
    makedirs(String(root, "/sub"), exist_ok=True)
    write_file(String(root, "/a.txt"), _repeat("a", 10), 0o644)
    write_file(String(root, "/sub/b.txt"), _repeat("b", 20), 0o644)
    return root^


def _put(var store: MemoryStore, now: UInt64) -> Put[MemoryStore, VirtualTicks, CountingDice, LinesSpeaker]:
    return Put(store^, VirtualTicks(now), CountingDice(1), LinesSpeaker(), FOLDER, LockKind.PUT)


def _failure(mut put: Put[MemoryStore, VirtualTicks, CountingDice, LinesSpeaker], root: String, tree: FolderTree) -> String:
    """What the put raises, or `put`."""
    try:
        _ = put.send(root, tree, None)
    except e:
        return String(e)
    return String("put")


def _lines_of(log: List[String], key: String) -> List[String]:
    """The lines of `log` about `key` exactly."""
    var out = List[String]()
    for line in log:
        var parts = line.split(" ")
        if len(parts) == 3 and parts[1] == key:
            out.append(line)
    return out^


def test_a_put_writes_the_objects_then_the_list_then_the_manifest_then_the_root() raises:
    """A pack and a whole file, then `l/<id>`, `l2/<id>` and the root `never`,
    in that order; the bytes said are the objects', the list's and the
    manifest's, and nothing waited."""
    var root = _small("order")
    write_file(String(root, "/big"), _repeat("w", 4 * MIB), 0o644)
    var tree = tree_from_folder(root, FOLDER)
    assert_equal(len(tree.objects), 2)
    var put = _put(MemoryStore(), 0)
    var done = put.send(root, tree, None)
    var creates = List[String]()
    for line in put.store.log:
        if line.startswith("CREATE "):
            creates.append(line)
    var id = tree.id.hex()
    assert_equal(len(creates), 5)
    assert_equal(creates[2], String("CREATE ", FOLDER, "l/", id, " 200"))
    assert_equal(creates[3], String("CREATE ", FOLDER, "l2/", id, " 200"))
    assert_equal(creates[4], String("CREATE ", FOLDER, "roots/", id, "/never 200"))
    var every = tree.objects[0].size + tree.objects[1].size + UInt64(len(tree.list) + len(tree.manifest))
    assert_equal(done.bytes, every)
    assert_equal(done.objects, UInt64(4))
    assert_equal(done.expiry.name(), "never")
    assert_equal(len(put.store.bytes_of(String(FOLDER, "roots/", id, "/never"))), 0)
    assert_equal(len(put.ticks.sleeps), 0)


def test_conflicts_and_server_errors_are_tried_again_and_a_refusal_is_not() raises:
    """A 503 to a HEAD, a 409 to a create and a 500 to the list's create are
    each tried again after 100 ms, doubling for one key and starting again
    for the next; a 403 fails the put at once, naming the key and the
    answer."""
    var root = _small("answers")
    var tree = tree_from_folder(root, FOLDER)
    var pack = tree.objects[0].key.copy()
    var store = MemoryStore()
    store.answer_once("HEAD", pack, 503)
    store.answer_once("CREATE", pack, 409)
    store.answer_once("CREATE", String(FOLDER, "l/", tree.id.hex()), 500)
    var put = _put(store^, 0)
    var done = put.send(root, tree, None)
    assert_equal(done.objects, UInt64(3))
    assert_equal(len(put.ticks.sleeps), 3)
    assert_equal(put.ticks.sleeps[0], UInt64(100))
    assert_equal(put.ticks.sleeps[1], UInt64(200))
    assert_equal(put.ticks.sleeps[2], UInt64(100))

    var refusing = MemoryStore()
    refusing.refuse("CREATE", pack, 403)
    var denied = _put(refusing^, 0)
    var said = _failure(denied, root, tree)
    assert_true(said.startswith(String(pack, ": store answered 403")), said)
    assert_equal(len(denied.ticks.sleeps), 0)
    assert_false(denied.store.holds(String(FOLDER, "l2/", tree.id.hex())))


struct _FirstGetsNoAnswer(Movable, TreeStore):
    """The store in memory, but its first request raises `said`."""

    var inner: MemoryStore
    var said: Optional[String]

    def __init__(out self, said: String):
        self.inner = MemoryStore()
        self.said = said.copy()

    def _first(mut self) raises:
        if self.said:
            var said = self.said.take()
            raise Error(said^)

    def length(mut self, key: String) raises -> Optional[UInt64]:
        self._first()
        return self.inner.length(key)

    def create(mut self, key: String, size: UInt64, mut body: Body, sha256: TreeDigest) raises:
        self._first()
        self.inner.create(key, size, body, sha256)

    def remove(mut self, key: String) raises:
        self._first()
        self.inner.remove(key)

    def page(mut self, prefix: String, after: Optional[String]) raises -> KeyPage:
        self._first()
        return self.inner.page(prefix, after)


def test_a_request_that_got_no_answer_is_tried_again_however_far_it_got() raises:
    """komira names a request that got no answer by how far it got: NOT_SENT
    (the dial failed), STALLED (sent, and no byte of an answer within the
    request timeout) or TRANSPORT (anything else). Each, raised by the put's
    first request, the HEAD of the manifest, is tried again after 100 ms, and
    the put then sends the tree, as the Rust release tries every transport
    error again."""
    var root = _small("no_answer")
    var tree = tree_from_folder(root, FOLDER)
    var manifest = String(FOLDER, "l2/", tree.id.hex())
    var outcomes = List[UInt8]()
    outcomes.append(HTTP_ERROR_CONNECT_FAILED)
    outcomes.append(HTTP_ERROR_STALLED)
    outcomes.append(HTTP_ERROR_NONE)
    var kinds = List[UInt8]()
    kinds.append(STORE_ERR_NOT_SENT)
    kinds.append(STORE_ERR_STALLED)
    kinds.append(STORE_ERR_TRANSPORT)
    for i in range(len(outcomes)):
        var said = String(s3_send_error(outcomes[i], "HEAD", String("s3://tier-bucket/", manifest), "no answer"))
        assert_equal(StoreError.kind_of(said), kinds[i], said)
        var put = Put(_FirstGetsNoAnswer(said), VirtualTicks(0), CountingDice(1), LinesSpeaker(), FOLDER, LockKind.PUT)
        var done = put.send(root, tree, None)
        assert_equal(done.objects, UInt64(3), said)
        assert_equal(len(put.ticks.sleeps), 1, said)
        assert_equal(put.ticks.sleeps[0], UInt64(100), said)
        assert_true(put.store.inner.holds(manifest), said)


def test_a_store_that_always_answers_503_fails_the_put_after_the_budget() raises:
    """The first request, the HEAD of the manifest, is tried for 60 s of
    waits that double from 100 ms to 5 s, the last cut to what is left."""
    var root = _small("budget")
    var tree = tree_from_folder(root, FOLDER)
    var store = MemoryStore()
    store.refuse("", "", 503)
    var put = _put(store^, 0)
    var said = _failure(put, root, tree)
    var manifest = String(FOLDER, "l2/", tree.id.hex())
    assert_true(said.startswith(String(manifest, ": store answered 503")), said)
    assert_true(said.endswith(", and so for 60 s of tries"), said)
    var expected = List[UInt64]()
    var wait: UInt64 = 100
    for _ in range(6):
        expected.append(wait)
        wait *= 2
    for _ in range(10):
        expected.append(UInt64(5000))
    expected.append(UInt64(3700))
    assert_equal(len(put.ticks.sleeps), len(expected))
    for i in range(len(expected)):
        assert_equal(put.ticks.sleeps[i], expected[i])
    assert_equal(put.ticks.now, UInt64(60_000))


def test_an_object_of_the_wrong_length_is_deleted_and_written_again() raises:
    """A pack of 3 bytes where 30 belong is deleted (a 503 to the delete is
    tried again, after another HEAD) and written at once; a key that may not delete fails naming the
    pack; a delete that leaves the object fails naming both lengths."""
    var root = _small("cut")
    var tree = tree_from_folder(root, FOLDER)
    var pack = tree.objects[0].key.copy()
    var store = MemoryStore()
    store.plant(pack, _repeat("c", 3))
    store.answer_once("DELETE", pack, 503)
    var put = _put(store^, 0)
    var done = put.send(root, tree, None)
    assert_equal(done.objects, UInt64(3))
    var lines = _lines_of(put.store.log, pack)
    assert_equal(len(lines), 5)
    assert_equal(lines[0], String("HEAD ", pack, " 200"))
    assert_equal(lines[1], String("DELETE ", pack, " 503"))
    assert_equal(lines[2], String("HEAD ", pack, " 200"))
    assert_equal(lines[3], String("DELETE ", pack, " 204"))
    assert_equal(lines[4], String("CREATE ", pack, " 200"))
    assert_equal(len(put.store.bytes_of(pack)), 30)

    var no_delete = MemoryStore()
    no_delete.plant(pack, _repeat("c", 3))
    no_delete.refuse("DELETE", pack, 403)
    var denied = _put(no_delete^, 0)
    var said = _failure(denied, root, tree)
    assert_true(said.startswith(String(pack, ": store answered 403")), said)

    var keeping = MemoryStore()
    keeping.plant(pack, _repeat("c", 3))
    keeping.keep_deleted()
    var kept = _put(keeping^, 0)
    assert_equal(_failure(kept, root, tree), String(pack, ": the object there is 3 bytes after it was deleted, not 30"))


def test_a_packed_file_changed_between_the_reads_fails_the_put_naming_it() raises:
    """`a.txt` rewritten with other bytes of its size, with one byte fewer or
    one more, is named as changed; removed, it cannot be read; either way the
    pack, the list and the manifest are not stored."""
    var file_bytes = List[List[UInt8]]()
    file_bytes.append(_repeat("z", 10))
    file_bytes.append(_repeat("a", 9))
    file_bytes.append(_repeat("a", 11))
    for i in range(len(file_bytes)):
        var root = _small(String("changed_", i))
        var tree = tree_from_folder(root, FOLDER)
        write_file(String(root, "/a.txt"), file_bytes[i], 0o644)
        var put = _put(MemoryStore(), 0)
        assert_equal(
            _failure(put, root, tree), String(root, "/a.txt: changed while it was being put; put the folder again")
        )
        assert_false(put.store.holds(tree.objects[0].key))
        assert_false(put.store.holds(String(FOLDER, "l/", tree.id.hex())))
        assert_false(put.store.holds(String(FOLDER, "l2/", tree.id.hex())))
    # A folder where the file was opens but cannot be read; a body asked
    # again after its fault gives the same fault.
    var dir_root = _small("made_a_folder")
    var dir_tree = tree_from_folder(dir_root, FOLDER)
    remove(String(dir_root, "/a.txt"))
    makedirs(String(dir_root, "/a.txt"))
    var body = Body(dir_root, dir_tree.objects[0])
    var chunk = List[UInt8](length=64, fill=0)
    var first = String("read")
    try:
        _ = body.read_chunk(Span(chunk))
    except e:
        first = String(e)
    assert_true(first.startswith(String(dir_root, "/a.txt: cannot read: ")), first)
    var again = String("read")
    try:
        _ = body.read_chunk(Span(chunk))
    except e:
        again = String(e)
    assert_equal(again, first)
    var root = _small("removed")
    var tree = tree_from_folder(root, FOLDER)
    remove(String(root, "/a.txt"))
    var put = _put(MemoryStore(), 0)
    var said = _failure(put, root, tree)
    assert_true(said.startswith(String(root, "/a.txt: cannot read: ")), said)
    assert_false(put.store.holds(String(FOLDER, "l2/", tree.id.hex())))


def test_an_object_not_as_planned_is_refused_before_it_is_stored() raises:
    """A pack whose planned SHA-256 its files do not give is refused as
    changed when its body ends, and nothing is stored at its key."""
    var root = _small("not_planned")
    var tree = tree_from_folder(root, FOLDER)
    tree.objects[0].sha256 = TreeDigest.of(Span(_repeat("o", 30)))
    var put = _put(MemoryStore(), 0)
    var said = _failure(put, root, tree)
    assert_true(said.endswith(": changed while it was being put; put the folder again"), said)
    assert_false(put.store.holds(tree.objects[0].key))


def test_a_put_cut_after_the_third_create_leaves_no_manifest_and_a_rerun_sends_what_is_missing() raises:
    """Five whole files; the fourth create always fails, so three objects are
    kept and neither the list nor the manifest; the rerun sends the two
    missing objects, the list and the manifest."""
    var root = scratch("cut_halfway")
    for n in range(5):
        write_file(String(root, "/f", n), _repeat(String(n), 4 * MIB), 0o644)
    var tree = tree_from_folder(root, FOLDER)
    assert_equal(len(tree.objects), 5)
    var store = MemoryStore()
    store.refuse("CREATE", tree.objects[3].key, 503)
    var put = _put(store^, 0)
    var said = _failure(put, root, tree)
    assert_true(said.startswith(String(tree.objects[3].key, ": store answered 503")), said)
    assert_true(said.endswith(", and so for 60 s of tries"), said)
    for n in range(3):
        assert_true(put.store.holds(tree.objects[n].key))
    assert_false(put.store.holds(String(FOLDER, "l/", tree.id.hex())))
    assert_false(put.store.holds(String(FOLDER, "l2/", tree.id.hex())))
    put.store.clear_answers()
    var done = put.send(root, tree, None)
    assert_equal(done.objects, UInt64(4))
    assert_equal(done.bytes, UInt64(2 * 4 * MIB + len(tree.list) + len(tree.manifest)))


def test_a_tree_is_whole_unless_every_root_of_it_has_passed() raises:
    """A tree whose only root has passed is sent again (each object found,
    the list and manifest answered 412, a root `never` written), through a
    listing of one key a page and a 503 to it, with a key that is not a root
    passed over; a tree with a root `never`, or with no root at all, is
    whole."""
    var root = _small("whole")
    var tree = tree_from_folder(root, FOLDER)
    var id = tree.id.hex()
    var roots = String(FOLDER, "roots/", id, "/")
    var store = MemoryStore()
    store.page_size = 1
    var put = _put(store^, 0)
    _ = put.send(root, tree, Optional[UInt64](1))
    assert_true(put.store.holds(String(roots, "00000000000000001000")))
    put.ticks.now = 5000
    put.store.plant(String(roots, "not-a-root"), List[UInt8]())
    put.store.answer_once("LIST", roots, 503)
    var before = len(put.store.log)
    var done = put.send(root, tree, None)
    assert_equal(done.objects, UInt64(0))
    assert_equal(done.bytes, UInt64(0))
    var creates = List[String]()
    var lists = 0
    for i in range(before, len(put.store.log)):
        if put.store.log[i].startswith("CREATE "):
            creates.append(put.store.log[i])
        if put.store.log[i].startswith("LIST "):
            lists += 1
    assert_equal(len(creates), 3)
    assert_equal(creates[0], String("CREATE ", FOLDER, "l/", id, " 412"))
    assert_equal(creates[1], String("CREATE ", FOLDER, "l2/", id, " 412"))
    assert_equal(creates[2], String("CREATE ", roots, "never 200"))
    assert_equal(lists, 3)

    before = len(put.store.log)
    _ = put.send(root, tree, None)
    var again = List[String]()
    for i in range(before, len(put.store.log)):
        if put.store.log[i].startswith("CREATE "):
            again.append(put.store.log[i])
    assert_equal(len(again), 1)
    assert_equal(again[0], String("CREATE ", roots, "never 412"))

    put.store.forget(String(roots, "never"))
    put.store.forget(String(roots, "00000000000000001000"))
    put.store.forget(String(roots, "not-a-root"))
    before = len(put.store.log)
    _ = put.send(root, tree, None)
    var bare = List[String]()
    for i in range(before, len(put.store.log)):
        if put.store.log[i].startswith("CREATE "):
            bare.append(put.store.log[i])
    assert_equal(len(bare), 1)
    assert_equal(bare[0], String("CREATE ", roots, "never 200"))


def test_which_answers_are_tried_again() raises:
    """409, 500, 503, 599 and an answer that never came (TRANSPORT, NOT_SENT,
    STALLED) are tried again; 400, 403, 404, 412, a body the put itself
    ended and any other kind with no status are not."""
    var again = List[Int]()
    again.append(409)
    again.append(500)
    again.append(503)
    again.append(599)
    for status in again:
        assert_true(tried_again(String("StoreError[TRANSPORT] PUT s3://b/k status=", status)), String(status))
    assert_true(tried_again("StoreError[TRANSPORT] PUT s3://b/k: connection reset"))
    assert_true(tried_again("StoreError[NOT_SENT] HEAD s3://b/k: HttpError[CONNECT_FAILED] connect refused"))
    assert_true(tried_again("StoreError[STALLED] PutObject s3://b/k: HttpError[TIMEOUT] no answer"))
    assert_true(tried_again("StoreError[NOT_SENT] no credential for s3://b: none is configured"))
    var not_again = List[Int]()
    not_again.append(400)
    not_again.append(403)
    not_again.append(404)
    not_again.append(412)
    for status in not_again:
        assert_false(tried_again(String("StoreError[MALFORMED] PUT s3://b/k status=", status)), String(status))
    assert_false(tried_again("cas/l/x: changed while it was being put; put the folder again"))
    assert_false(tried_again("StoreError[TRANSPORT with no end"))
    # With no status, only a request that got no answer is tried again, as the
    # Rust release tries its transport errors and nothing else with no status.
    assert_false(tried_again("StoreError[THROTTLED] PUT s3://b/k: slow down"))
    assert_false(tried_again("StoreError[CONFLICT] PUT s3://b/k: busy"))
    assert_false(tried_again("StoreError[NOT_FOUND] HEAD s3://b/k: none"))
    assert_false(tried_again("StoreError[UNKNOWN] HEAD s3://b/k: what"))
    assert_false(tried_again("HEAD s3://b/k: NOT_SENT"))


def test_a_refusal_is_said_by_its_status_or_else_its_words() raises:
    """An answer is said by its status; a refusal with no status by the words
    after its kind; any other error as it is."""
    assert_equal(answer_text("StoreError[PERMISSION_DENIED] PUT s3://b/k status=403"), "store answered 403")
    assert_equal(answer_text("StoreError[TRANSPORT] PUT s3://b/k: connection reset"), "PUT s3://b/k: connection reset")
    assert_equal(answer_text("cas/l/x: changed"), "cas/l/x: changed")


def test_the_store_in_memory_refuses_as_s3_would() raises:
    """A body that is not the size or the SHA-256 given is refused with 400
    BAD_DIGEST and not stored; an answer of 400 is MALFORMED; reading a key
    that holds nothing raises naming it."""
    var store = MemoryStore()
    var bytes = _repeat("q", 5)
    var body = Body(bytes.copy())
    var said = String("stored")
    try:
        store.create("cas/x", 5, body, TreeDigest.of(Span(_repeat("r", 5))))
    except e:
        said = String(e)
    assert_equal(said, "StoreError[BAD_DIGEST] CREATE mem://cas/x status=400")
    assert_false(store.holds("cas/x"))
    store.answer_once("CREATE", "cas/x", 400)
    var refused = String("stored")
    var again = Body(bytes.copy())
    try:
        store.create("cas/x", 5, again, TreeDigest.of(Span(bytes)))
    except e:
        refused = String(e)
    assert_true(refused.startswith("StoreError[MALFORMED] "), refused)
    assert_true(refused.endswith("status=400"), refused)
    var missing = String("read")
    try:
        _ = store.bytes_of("cas/none")
    except e:
        missing = String(e)
    assert_equal(missing, "the store holds nothing at cas/none")


def test_a_roots_name_is_never_or_twenty_digits() raises:
    """`never` is the latest time; twenty digits are milliseconds; nineteen
    digits, a letter, or a number past 64 bits name no root."""
    assert_equal(root_expiry("never").value(), UInt64.MAX)
    assert_equal(root_expiry("00000000000604800000").value(), UInt64(604_800_000))
    assert_false(root_expiry("0000000000060480000"))
    assert_false(root_expiry("0000000000060480000x"))
    assert_false(root_expiry("99999999999999999999"))


def main() raises:
    test_a_put_writes_the_objects_then_the_list_then_the_manifest_then_the_root()
    test_conflicts_and_server_errors_are_tried_again_and_a_refusal_is_not()
    test_a_request_that_got_no_answer_is_tried_again_however_far_it_got()
    test_a_store_that_always_answers_503_fails_the_put_after_the_budget()
    test_an_object_of_the_wrong_length_is_deleted_and_written_again()
    test_a_packed_file_changed_between_the_reads_fails_the_put_naming_it()
    test_an_object_not_as_planned_is_refused_before_it_is_stored()
    test_a_put_cut_after_the_third_create_leaves_no_manifest_and_a_rerun_sends_what_is_missing()
    test_a_tree_is_whole_unless_every_root_of_it_has_passed()
    test_which_answers_are_tried_again()
    test_a_refusal_is_said_by_its_status_or_else_its_words()
    test_the_store_in_memory_refuses_as_s3_would()
    test_a_roots_name_is_never_or_twenty_digits()
    print("test_put_answers: PASS")
