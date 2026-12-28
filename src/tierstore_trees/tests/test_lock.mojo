# =============================================================================
# test_lock.mojo: the put lock (crates/tierstore/src/server/verbs/
# tree_lock.rs and its tests; docs/design/trees-for-users.md, section 5.4).
#
# A put writes `<folder>locks/put-<expiry>-<random>`, an empty object, before
# it reads the tree's keys, waits while a collection's lock counts, renews its
# lock while it works, takes it again when it lapsed, and deletes its locks at
# the end, unless the store refused it a delete. The clock is virtual: waits
# are logged numbers, and a clock that moves on each reading stands for a put
# that takes long.
# =============================================================================

from std.collections import Optional
from std.testing import assert_equal, assert_false, assert_true

from tierstore_trees.folder_tree import tree_from_folder
from tierstore_trees.memory_store import MemoryStore
from tierstore_trees.seams import CountingDice, LinesSpeaker, VirtualTicks
from tierstore_trees.testing import scratch, write_file
from tierstore_trees.tree_lock import (
    AHEAD_MS,
    COUNTS_PAST_MS,
    LockKind,
    TOO_FAR_MS,
    counts,
    lock_name,
    parse_lock,
)
from tierstore_trees.tree_put import Put

comptime FOLDER = "cas/"
comptime MINUTE: UInt64 = 60_000


def _folder(name: String) raises -> String:
    var root = scratch(name)
    var bytes = List[UInt8]()
    for b in String("one file").as_bytes():
        bytes.append(b)
    write_file(String(root, "/file"), bytes, 0o644)
    return root^


def _verbs(log: List[String], verb: String, under: String) -> List[String]:
    """The lines of `log` of `verb` on a key under `under`."""
    var out = List[String]()
    for line in log:
        if line.startswith(String(verb, " ", under)):
            out.append(line)
    return out^


def test_a_lock_is_named_by_its_kind_its_expiry_and_a_random_number() raises:
    """Twenty digits of milliseconds and sixteen lower-case hex digits; a name
    in any other form is no lock."""
    assert_equal(lock_name(LockKind.PUT, 1_800_000, 1), "put-00000000000001800000-0000000000000001")
    assert_equal(lock_name(LockKind.GC, 7, 0xABCDEF), "gc-00000000000000000007-0000000000abcdef")
    var parsed = parse_lock("gc-00000000000000000007-0000000000abcdef").value()
    assert_true(parsed.kind == LockKind.GC)
    assert_equal(parsed.expiry, UInt64(7))
    var bad = List[String]()
    bad.append("put-0000000000000180000-0000000000000001")
    bad.append("put-00000000000001800000-000000000000001")
    bad.append("put-00000000000001800000-000000000000000G")
    bad.append("put-00000000000001800000-000000000000000A")
    bad.append("pot-00000000000001800000-0000000000000001")
    bad.append("put-99999999999999999999-0000000000000001")
    bad.append("put")
    bad.append("put-00000000000001800000")
    for name in bad:
        assert_false(parse_lock(name), name)


def test_a_lock_counts_from_60_minutes_ahead_to_30_minutes_past() raises:
    """A lock counts while its expiry is at most an hour ahead of now and now
    is at most half an hour past its expiry."""
    var now: UInt64 = 10 * 60 * MINUTE
    assert_true(counts(now + TOO_FAR_MS, now))
    assert_false(counts(now + TOO_FAR_MS + 1, now))
    assert_true(counts(now - COUNTS_PAST_MS, now))
    assert_false(counts(now - COUNTS_PAST_MS - 1, now))
    assert_equal(AHEAD_MS, 30 * MINUTE)


def test_a_put_waits_while_a_collections_lock_counts() raises:
    """A collection's lock that counts for ten more seconds: the put deletes
    its own lock, says it waits, waits 30 s and the second draw of the dice,
    then finds the lock passed and goes on; its own locks are gone after."""
    var root = _folder("waits")
    var tree = tree_from_folder(root, FOLDER)
    var now: UInt64 = 2 * 60 * MINUTE
    var store = MemoryStore()
    store.plant(String(FOLDER, "locks/", lock_name(LockKind.GC, now - COUNTS_PAST_MS + 10_000, 9)), List[UInt8]())
    var speaker = LinesSpeaker()
    var put = Put(store^, VirtualTicks(now), CountingDice(1), speaker.copy(), FOLDER, LockKind.PUT)
    _ = put.put(root, tree, None)
    assert_equal(speaker.err_lines()[0], "tierstore tree put: waiting for a collection")
    assert_equal(len(put.ticks.sleeps), 1)
    assert_equal(put.ticks.sleeps[0], UInt64(30_000 + 2))
    var mine = _verbs(put.store.log, "CREATE", String(FOLDER, "locks/put-"))
    assert_equal(len(mine), 2)
    assert_equal(len(_verbs(put.store.log, "DELETE", String(FOLDER, "locks/put-"))), 2)
    var left = put.store.keys_under(String(FOLDER, "locks/"))
    assert_equal(len(left), 1)
    assert_true(left[0].startswith(String(FOLDER, "locks/gc-")))


def test_a_lock_of_another_put_does_not_make_a_put_wait() raises:
    """Puts do not wait for each other: a counting put lock is passed over."""
    var root = _folder("no_wait")
    var tree = tree_from_folder(root, FOLDER)
    var store = MemoryStore()
    store.plant(String(FOLDER, "locks/", lock_name(LockKind.PUT, AHEAD_MS, 5)), List[UInt8]())
    var speaker = LinesSpeaker()
    var put = Put(store^, VirtualTicks(0), CountingDice(1), speaker.copy(), FOLDER, LockKind.PUT)
    _ = put.put(root, tree, None)
    assert_equal(len(put.ticks.sleeps), 0)
    assert_equal(len(speaker.err_lines()), 0)


def test_a_lock_the_store_may_not_delete_is_left_to_lapse() raises:
    """After a 403 to the delete of its lock, the put deletes no lock of its
    own again, and the put itself succeeds."""
    var root = _folder("no_delete")
    var tree = tree_from_folder(root, FOLDER)
    var now: UInt64 = 2 * 60 * MINUTE
    var store = MemoryStore()
    store.plant(String(FOLDER, "locks/", lock_name(LockKind.GC, now - COUNTS_PAST_MS + 10_000, 9)), List[UInt8]())
    store.refuse("DELETE", String(FOLDER, "locks/"), 403)
    var put = Put(store^, VirtualTicks(now), CountingDice(1), LinesSpeaker(), FOLDER, LockKind.PUT)
    var done = put.put(root, tree, None)
    assert_equal(done.objects, UInt64(3))
    assert_equal(len(_verbs(put.store.log, "DELETE", String(FOLDER, "locks/"))), 1)
    assert_equal(len(put.store.keys_under(String(FOLDER, "locks/put-"))), 2)


def test_a_lock_is_renewed_while_the_put_works() raises:
    """With two minutes passing at each reading of the clock, the put writes
    a new lock every five minutes and deletes the one before; it never
    lapses, and it ends holding none."""
    var root = scratch("renewed")
    for n in range(4):
        var bytes = List[UInt8]()
        for _ in range(100):
            bytes.append(UInt8(48 + n))
        write_file(String(root, "/f", n), bytes, 0o644)
    var tree = tree_from_folder(root, FOLDER)
    var ticks = VirtualTicks(0)
    ticks.step = 2 * MINUTE
    var put = Put(MemoryStore(), ticks^, CountingDice(1), LinesSpeaker(), FOLDER, LockKind.PUT)
    _ = put.put(root, tree, None)
    var created = _verbs(put.store.log, "CREATE", String(FOLDER, "locks/put-"))
    var deleted = _verbs(put.store.log, "DELETE", String(FOLDER, "locks/put-"))
    assert_true(len(created) > 1)
    assert_equal(len(created), len(deleted))
    assert_equal(len(put.store.keys_under(String(FOLDER, "locks/"))), 0)


def test_a_lapsed_lock_is_taken_again_and_the_tree_sent_again() raises:
    """Sixteen minutes with no renewal: the put takes the lock again, lists
    the locks again, and goes through the tree again before its list and
    manifest; it still succeeds."""
    var root = _folder("lapsed")
    var tree = tree_from_folder(root, FOLDER)
    var put = Put(MemoryStore(), VirtualTicks(0), CountingDice(1), LinesSpeaker(), FOLDER, LockKind.PUT)
    _ = put.acquire()
    put.ticks.now += 16 * MINUTE
    var done = put.send(root, tree, None)
    put.stop_holding()
    assert_equal(done.objects, UInt64(3))
    assert_equal(len(_verbs(put.store.log, "CREATE", String(FOLDER, "locks/put-"))), 2)
    assert_equal(len(_verbs(put.store.log, "LIST", String(FOLDER, "locks/"))), 2)
    assert_equal(len(put.store.keys_under(String(FOLDER, "locks/"))), 0)


def main() raises:
    test_a_lock_is_named_by_its_kind_its_expiry_and_a_random_number()
    test_a_lock_counts_from_60_minutes_ahead_to_30_minutes_past()
    test_a_put_waits_while_a_collections_lock_counts()
    test_a_lock_of_another_put_does_not_make_a_put_wait()
    test_a_lock_the_store_may_not_delete_is_left_to_lapse()
    test_a_lock_is_renewed_while_the_put_works()
    test_a_lapsed_lock_is_taken_again_and_the_tree_sent_again()
    print("test_lock: PASS")
