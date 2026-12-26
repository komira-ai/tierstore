# =============================================================================
# test_open_entries.mojo: the set of open entries the evictor reads
# (`OpenEntries`), and the use and last use an entry reports to it.
#
# The Rust release's evictor tests read the store through its `EntryStore`
# trait (crates/tierstore-evict/tests/support, crates/tierstore-fetch-api/
# src/entry.rs); this file proves the Mojo form of what they rely on: one
# entry per pack, `get`, `infos` in a fixed order, and `remove` that keeps a
# held entry, unlinks an unheld one and keeps one whose files cannot be
# unlinked. It also proves `PackEntry.touch`, `last_use` and `used_cells`
# (the Rust `FsEntry::touch` and `counts.used()`).
# =============================================================================

from std.memory import ArcPointer
from std.os import getenv, makedirs
from std.testing import assert_equal, assert_false, assert_true

from libc.path_calls import lstat

from tierstore_cache import EntryStore, HolderId, PackId, PackRoot
from tierstore_cache.pack_entry import PackEntry
from tierstore_cache.open_entries import OpenEntries
from tierstore_cache.pack_layout import entry_file_hash

comptime MIB = 1 << 20


def _pack(key: String) raises -> PackId:
    return PackId(String(key), PackRoot.digest(List[UInt8](length=32, fill=UInt8(2))))


def _scratch(name: String) raises -> String:
    var tmp = getenv("TEST_TMPDIR", "")
    assert_true(tmp.byte_length() > 0, "TEST_TMPDIR is unset; run under the test runner")
    var dir = String(tmp, "/", name)
    makedirs(dir, exist_ok=True)
    return dir^


def _write(path: String, text: String) raises:
    with open(path, "w") as f:
        f.write(text)


def test_touch_keeps_the_greatest_time_and_a_new_entry_was_never_used() raises:
    """An entry's last use is 0 when it opens, a touch raises it, and an
    earlier or equal touch does not lower it."""
    var store = EntryStore(_scratch("open-entries-touch"))
    var entry = store.open(_pack("p"), UInt64(MIB))
    assert_equal(entry.last_use(), UInt64(0))
    entry.touch(500)
    assert_equal(entry.last_use(), UInt64(500))
    entry.touch(200)
    assert_equal(entry.last_use(), UInt64(500))
    entry.touch(500)
    assert_equal(entry.last_use(), UInt64(500))
    entry.touch(501)
    assert_equal(entry.last_use(), UInt64(501))
    _ = entry^


def test_used_cells_counts_claimed_and_present_not_absent_or_bad() raises:
    """Use is the cells `present`, `claimed` or `recheck`: a claimed cell and
    a published one count, an abandoned cell (absent again) and a cell marked
    bad do not, and a short last cell counts as a cell."""
    var store = EntryStore(_scratch("open-entries-used"))
    var entry = store.open(_pack("p"), UInt64(4 * MIB + 5))
    assert_equal(entry.used_cells(), UInt64(0))
    assert_true(entry.claim(0))
    assert_equal(entry.used_cells(), UInt64(1))
    var bytes = List[UInt8](length=MIB, fill=UInt8(1))
    entry.publish(0, Span(bytes))
    assert_equal(entry.used_cells(), UInt64(1))
    assert_true(entry.claim(1))
    assert_true(entry.claim(2))
    assert_equal(entry.used_cells(), UInt64(3))
    assert_true(entry.abandon(2))
    assert_equal(entry.used_cells(), UInt64(2))
    assert_true(entry.claim(3))
    assert_true(entry.mark_bad(3))
    assert_equal(entry.used_cells(), UInt64(2))
    assert_true(entry.claim(4))
    assert_equal(entry.used_cells(), UInt64(3))
    _ = entry^


def test_a_second_entry_of_a_pack_is_refused_and_the_set_is_unchanged() raises:
    """Two entries of one pack (opened in two cache directories) cannot both
    be in a set: the second add is refused with the exact text, the first
    stays, and the set still has one entry."""
    var first_store = EntryStore(_scratch("open-entries-dup-a"))
    var second_store = EntryStore(_scratch("open-entries-dup-b"))
    var entries = OpenEntries()
    var kept = entries.add(first_store.open(_pack("p"), UInt64(MIB)))
    var refusal = String("")
    try:
        _ = entries.add(second_store.open(_pack("p"), UInt64(MIB)))
    except e:
        refusal = String(e)
    assert_equal(refusal, "EntryError: pack `p`: already open in this set")
    assert_equal(len(entries), 1)
    var found = entries.get(_pack("p")).value().copy()
    assert_equal(kept[].paths.data(), found[].paths.data())


def test_get_gives_the_shared_entry_or_nothing() raises:
    """`get` finds an added pack and answers none for another; the handle it
    gives is the entry itself, so a hold taken through it is seen through the
    handle `add` gave."""
    var store = EntryStore(_scratch("open-entries-get"))
    var entries = OpenEntries()
    var added = entries.add(store.open(_pack("p"), UInt64(MIB)))
    assert_false(Bool(entries.get(_pack("other"))))
    var found = entries.get(_pack("p"))
    assert_true(Bool(found))
    var handle = found.value().copy()
    handle[].hold(HolderId(1))
    assert_equal(added[].holders(), 1)
    assert_true(added[].release(HolderId(1)))
    assert_equal(handle[].holders(), 0)


def test_infos_follow_the_file_hash_whatever_the_order_of_the_adds() raises:
    """`infos` lists every entry once, in increasing order of `entry_file_hash`,
    and two sets built in opposite orders list the same packs in the same
    order."""
    var store = EntryStore(_scratch("open-entries-order"))
    var keys = List[String]()
    for i in range(6):
        keys.append(String("k", i))
    var forward = OpenEntries()
    var kept = List[ArcPointer[PackEntry]]()
    for i in range(len(keys)):
        kept.append(forward.add(store.open(_pack(keys[i]), UInt64(MIB))))
    var infos = forward.infos()
    assert_equal(len(infos), 6)
    for i in range(1, len(infos)):
        assert_true(entry_file_hash(infos[i - 1].pack) < entry_file_hash(infos[i].pack))
    _ = kept^
    _ = forward^
    var back_store = EntryStore(_scratch("open-entries-order-back"))
    var backward = OpenEntries()
    var kept_back = List[ArcPointer[PackEntry]]()
    for i in range(len(keys) - 1, -1, -1):
        kept_back.append(backward.add(back_store.open(_pack(keys[i]), UInt64(MIB))))
    var back_infos = backward.infos()
    assert_equal(len(back_infos), 6)
    for i in range(6):
        assert_equal(back_infos[i].pack.key, infos[i].pack.key)
    _ = kept_back^


def test_infos_say_holders_last_use_and_used_cells() raises:
    """Each info carries the pack, the holders now, the last use and the
    used cells of its entry, and an empty set lists nothing."""
    var store = EntryStore(_scratch("open-entries-infos"))
    var entries = OpenEntries()
    assert_equal(len(entries.infos()), 0)
    var entry = entries.add(store.open(_pack("p"), UInt64(3 * MIB)))
    assert_true(entry[].claim(0))
    assert_true(entry[].claim(2))
    entry[].touch(42)
    entry[].hold(HolderId(9))
    var infos = entries.infos()
    assert_equal(len(infos), 1)
    assert_true(infos[0].pack == _pack("p"))
    assert_equal(infos[0].holders, 1)
    assert_equal(infos[0].last_use, UInt64(42))
    assert_equal(infos[0].used_cells, UInt64(2))


def test_remove_of_an_unknown_pack_is_false() raises:
    """Removing a pack the set does not hold answers False and changes
    nothing."""
    var store = EntryStore(_scratch("open-entries-remove-unknown"))
    var entries = OpenEntries()
    var entry = entries.add(store.open(_pack("p"), UInt64(MIB)))
    assert_false(entries.remove(_pack("other")))
    assert_equal(len(entries), 1)
    assert_true(Bool(lstat(entry[].paths.data())))


def test_a_held_entry_is_not_removed_and_an_unheld_one_is_unlinked_and_dropped() raises:
    """A held entry answers False with its files and its place in the set
    kept; once released it answers True, its files are unlinked, it leaves the
    set, and the set does not find it."""
    var store = EntryStore(_scratch("open-entries-remove"))
    var entries = OpenEntries()
    var entry = entries.add(store.open(_pack("p"), UInt64(MIB)))
    _write(entry[].paths.journal(), "journal")
    entry[].hold(HolderId(3))
    assert_false(entries.remove(_pack("p")))
    assert_equal(len(entries), 1)
    assert_true(Bool(entries.get(_pack("p"))))
    assert_true(Bool(lstat(entry[].paths.data())))
    assert_true(Bool(lstat(entry[].paths.journal())))
    assert_true(entry[].release(HolderId(3)))
    assert_true(entries.remove(_pack("p")))
    assert_equal(len(entries), 0)
    assert_false(Bool(entries.get(_pack("p"))))
    assert_false(Bool(lstat(entry[].paths.data())))
    assert_false(Bool(lstat(entry[].paths.journal())))
    assert_false(entries.remove(_pack("p")))


def test_a_remove_that_cannot_unlink_raises_and_the_entry_stays() raises:
    """A journal path that is a directory with a file in it cannot be
    unlinked: the remove raises the entry's error, and the entry stays in the
    set and is found by `get`."""
    var store = EntryStore(_scratch("open-entries-remove-error"))
    var entries = OpenEntries()
    var entry = entries.add(store.open(_pack("p"), UInt64(MIB)))
    makedirs(entry[].paths.journal(), exist_ok=True)
    _write(String(entry[].paths.journal(), "/inside"), "inside")
    var refusal = String("")
    try:
        _ = entries.remove(_pack("p"))
    except e:
        refusal = String(e)
    assert_true(
        refusal.startswith("EntryError: pack `p`: unlink entry file: "),
        String("unexpected: ", refusal),
    )
    assert_equal(len(entries), 1)
    assert_true(Bool(entries.get(_pack("p"))))


def main() raises:
    test_touch_keeps_the_greatest_time_and_a_new_entry_was_never_used()
    test_used_cells_counts_claimed_and_present_not_absent_or_bad()
    test_a_second_entry_of_a_pack_is_refused_and_the_set_is_unchanged()
    test_get_gives_the_shared_entry_or_nothing()
    test_infos_follow_the_file_hash_whatever_the_order_of_the_adds()
    test_infos_say_holders_last_use_and_used_cells()
    test_remove_of_an_unknown_pack_is_false()
    test_a_held_entry_is_not_removed_and_an_unheld_one_is_unlinked_and_dropped()
    test_a_remove_that_cannot_unlink_raises_and_the_entry_stays()
    print("test_open_entries: PASS")
