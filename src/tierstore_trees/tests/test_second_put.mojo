# =============================================================================
# test_second_put.mojo: `tierstore tree put` of a folder sends every byte
# once, and a second put of the same folder writes nothing but its root
# (crates/tierstore/src/server/verbs/tree_tests.rs,
# `a_first_put_sends_every_byte_and_a_second_sends_nothing` and
# `a_put_writes_a_root_never_or_of_its_time_to_live`).
#
# The verb runs against a store in memory that logs every request, on a
# virtual clock and a dice that counts from 1, as the Rust tests run it.
# =============================================================================

from std.collections import Optional
from std.testing import assert_equal, assert_false, assert_true

from tierstore_trees.folder_tree import tree_from_folder
from tierstore_trees.memory_store import MemoryStore
from tierstore_trees.seams import CountingDice, LinesSpeaker, VirtualTicks
from tierstore_trees.tree_lock import LockKind
from tierstore_trees.tree_put import Put
from tierstore_trees.tree_verb import finish_put

comptime MODEL = "crates/tierstore/examples/trees/model"
comptime MODEL_ID = "fdb3f472ea0f5663e6f79b02ad0dbd7cee41edcf7a0ff8fab8b50ec3ff890722"
comptime FOLDER = ".tierstore/"


def _creates(log: List[String], start: Int) -> List[String]:
    """The CREATE lines of `log` from line `start` on."""
    var out = List[String]()
    for i in range(start, len(log)):
        if log[i].startswith("CREATE "):
            out.append(log[i])
    return out^


def test_a_first_put_sends_every_byte_and_a_second_sends_nothing() raises:
    """The first put writes the pack, the list, the manifest and the root
    `never`, prints the id alone on stdout and says how much it sent; the
    second finds the manifest, sends no object, and its only writes are its
    lock and the root, which is there already."""
    var tree = tree_from_folder(MODEL, FOLDER)
    var speaker = LinesSpeaker()
    var put = Put(MemoryStore(), VirtualTicks(0), CountingDice(1), speaker.copy(), FOLDER, LockKind.PUT)
    assert_equal(finish_put(put, MODEL, tree, None), 0)
    assert_equal(len(speaker.out_lines()), 1)
    assert_equal(speaker.out_lines()[0], MODEL_ID)
    assert_equal(
        speaker.err_lines()[len(speaker.err_lines()) - 1],
        "files 2, folders 1, bytes 84, packs 1, whole objects 0, uploaded 1212 bytes in 3 objects, kept until deleted",
    )
    var pack = tree.objects[0].key.copy()
    var keys = put.store.keys()
    assert_equal(len(keys), 4)
    assert_true(put.store.holds(pack))
    assert_true(put.store.holds(String(FOLDER, "l/", MODEL_ID)))
    assert_true(put.store.holds(String(FOLDER, "l2/", MODEL_ID)))
    assert_true(put.store.holds(String(FOLDER, "roots/", MODEL_ID, "/never")))
    assert_true(put.store.bytes_of(String(FOLDER, "l/", MODEL_ID)) == tree.list)
    assert_true(put.store.bytes_of(String(FOLDER, "l2/", MODEL_ID)) == tree.manifest)

    var before = len(put.store.log)
    assert_equal(finish_put(put, MODEL, tree, None), 0)
    assert_equal(len(speaker.out_lines()), 2)
    assert_equal(speaker.out_lines()[1], MODEL_ID)
    assert_equal(
        speaker.err_lines()[len(speaker.err_lines()) - 1],
        "files 2, folders 1, bytes 84, packs 1, whole objects 0, uploaded 0 bytes in 0 objects, kept until deleted",
    )
    var creates = _creates(put.store.log, before)
    assert_equal(len(creates), 2)
    assert_true(creates[0].startswith(String("CREATE ", FOLDER, "locks/put-")))
    assert_equal(creates[1], String("CREATE ", FOLDER, "roots/", MODEL_ID, "/never 412"))
    assert_equal(len(put.store.keys()), 4)


def test_a_put_with_a_time_to_live_writes_its_root_and_says_until_when() raises:
    """`--ttl 7d` at a known time writes the root of that time plus seven days
    in milliseconds, twenty digits, and says the time in UTC; a put of a
    whole tree writes its lock, the root and deletes the lock, nothing
    else."""
    var tree = tree_from_folder(MODEL, FOLDER)
    var speaker = LinesSpeaker()
    var put = Put(MemoryStore(), VirtualTicks(1_797_057_015_000), CountingDice(1), speaker.copy(), FOLDER, LockKind.PUT)
    assert_equal(finish_put(put, MODEL, tree, None), 0)
    var before = len(put.store.log)
    assert_equal(finish_put(put, MODEL, tree, Optional[UInt64](7 * 86_400)), 0)
    assert_true(speaker.err_lines()[len(speaker.err_lines()) - 1].endswith(", kept until 2026-12-19T06:30:15Z"))
    var root = String(FOLDER, "roots/", MODEL_ID, "/00000001797661815000")
    assert_true(put.store.holds(root))
    var writes = List[String]()
    for i in range(before, len(put.store.log)):
        if put.store.log[i].startswith("CREATE ") or put.store.log[i].startswith("DELETE "):
            writes.append(put.store.log[i])
    assert_equal(len(writes), 3)
    assert_true(writes[0].startswith(String("CREATE ", FOLDER, "locks/put-")))
    assert_equal(writes[1], String("CREATE ", root, " 200"))
    assert_true(writes[2].startswith(String("DELETE ", FOLDER, "locks/put-")))
    var lock = String(writes[0][byte = 7 : writes[0].byte_length() - 4])
    assert_true(writes[2].startswith(String("DELETE ", lock, " ")))
    assert_false(put.store.holds(lock))


def main() raises:
    test_a_first_put_sends_every_byte_and_a_second_sends_nothing()
    test_a_put_with_a_time_to_live_writes_its_root_and_says_until_when()
    print("test_second_put: PASS")
