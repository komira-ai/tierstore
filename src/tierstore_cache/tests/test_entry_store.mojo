# =============================================================================
# test_entry_store.mojo: the store of a cache directory's `packs-v2/`
# entries: the lock that keeps one open entry per pack, the refusals of an
# open, and the holds that keep an entry from being removed.
#
# The cases follow the Rust release's store tests (crates/tierstore-entry/
# src/tests/store_tests.rs and src/inproc_tests/store_tests.rs): a second
# opener of one data file is refused before it changes anything, a pack too
# large is refused before any file is made, each failed step of an open is
# named, and a held entry is never removed; and, beyond them, a remove that
# cannot unlink a file is refused by name.
# =============================================================================

from std.os import getenv, makedirs, remove
from std.testing import assert_equal, assert_false, assert_true

from libc.dir_walk import list_dir
from libc.path_calls import lstat

from tierstore_cache import EntryStore, HolderId, PackEntry, PackId, PackRoot

comptime MIB = 1 << 20


def _pack(key: String) raises -> PackId:
    return PackId(String(key), PackRoot.digest(List[UInt8](length=32, fill=UInt8(2))))


def _scratch(name: String) raises -> String:
    var tmp = getenv("TEST_TMPDIR", "")
    assert_true(tmp.byte_length() > 0, "TEST_TMPDIR is unset; run under the test runner")
    var dir = String(tmp, "/", name)
    makedirs(dir, exist_ok=True)
    return dir^


def _error_of_open(store: EntryStore, key: String, size: UInt64) raises -> String:
    try:
        var entry = store.open(_pack(key), size)
        _ = entry^
    except e:
        return String(e)
    return String("opened")


def _write(path: String, text: String) raises:
    with open(path, "w") as f:
        f.write(text)


def test_a_second_open_of_an_open_pack_is_refused_and_changes_nothing() raises:
    """While an entry is open its data file is locked: a second open of the
    pack is refused as held by another process, and the first entry's cell
    is still on the disk and reads; once the first is dropped, the pack
    opens again, trusting none of its cells."""
    var store = EntryStore(_scratch("store-held"))
    var first = store.open(_pack("p"), UInt64(2 * MIB))
    assert_true(first.claim(1))
    var bytes = List[UInt8](length=MIB, fill=UInt8(0x65))
    first.publish(1, Span(bytes))
    assert_equal(
        _error_of_open(store, "p", UInt64(2 * MIB)),
        "EntryError: pack `p`: not opened: another process holds its entry (its data file is locked); ask again once it lets go",
    )
    var buf = List[UInt8](length=MIB, fill=UInt8(0))
    assert_equal(first.read_cell_into(1, Span(buf)), MIB)
    assert_equal(buf[MIB - 1], UInt8(0x65))
    _ = first^
    var again = store.open(_pack("p"), UInt64(2 * MIB))
    assert_equal(String(again.state(1)), "absent")
    _ = again^


def test_a_pack_of_more_cells_than_a_u32_counts_is_refused_before_any_file() raises:
    """A pack of 2^32 cells is refused, and the entries' directory holds no
    file after it."""
    var store = EntryStore(_scratch("store-too-large"))
    var size = UInt64(4294967296) * UInt64(MIB)
    assert_equal(
        _error_of_open(store, "huge", size),
        "EntryError: pack `huge`: a pack of 4503599627370496 bytes is too large",
    )
    assert_equal(len(list_dir(store.dir)), 0)


def test_a_cache_directory_that_is_a_file_is_refused() raises:
    """The store cannot make `packs-v2` in a file, and says which directory
    it was making."""
    var file = String(_scratch("store-cache-file"), "/cache")
    _write(file, "")
    var refusal = String()
    try:
        _ = EntryStore(file)
    except e:
        refusal = String(e)
    assert_true(refusal.startswith(String("EntryError: making ", file, "/packs-v2: ")))


def test_each_failed_step_of_an_open_is_named() raises:
    """A file where the entry's `aa` directory goes fails the making of the
    entry's directory, and a directory where its data file goes fails the
    open of the data file; neither leaves an entry."""
    var store = EntryStore(_scratch("store-open-steps"))
    var paths = store.paths_of(_pack("p"))
    var aa = String(store.dir, "/", paths.hash[byte=0:2])
    _write(aa, "")
    assert_true(
        _error_of_open(store, "p", UInt64(MIB)).startswith("EntryError: pack `p`: make entry directory: ")
    )
    remove(aa)
    makedirs(paths.data(), exist_ok=True)
    assert_true(_error_of_open(store, "p", UInt64(MIB)).startswith("EntryError: pack `p`: open data file: "))


def test_holds_are_counted_per_holder() raises:
    """Each hold is counted for its holder; a release takes one, a holder
    with none left is no longer counted, and a holder that holds nothing
    has nothing to release."""
    var store = EntryStore(_scratch("store-holds"))
    var entry = store.open(_pack("p"), UInt64(MIB))
    entry.hold(HolderId(7))
    entry.hold(HolderId(7))
    entry.hold(HolderId(3))
    assert_equal(entry.holders(), 2)
    assert_true(entry.release(HolderId(7)))
    assert_equal(entry.holders(), 2)
    assert_true(entry.release(HolderId(7)))
    assert_equal(entry.holders(), 1)
    assert_false(entry.release(HolderId(7)))
    assert_false(entry.release(HolderId(9)))
    assert_true(entry.release(HolderId(3)))
    assert_equal(entry.holders(), 0)
    _ = entry^


def test_a_held_entry_is_not_removed_and_an_unheld_one_is() raises:
    """A held entry keeps its files; once no holder holds it, its data file,
    journal, snapshot and snapshot being written are unlinked, its cells are
    `absent`, and the next open of the pack makes a new data file."""
    var store = EntryStore(_scratch("store-remove"))
    var entry = store.open(_pack("p"), UInt64(MIB))
    assert_true(entry.claim(0))
    var bytes = List[UInt8](length=MIB, fill=UInt8(0x66))
    entry.publish(0, Span(bytes))
    _write(entry.paths.journal(), "journal")
    _write(entry.paths.snapshot(), "snapshot")
    entry.hold(HolderId(4))
    assert_false(entry.remove())
    assert_true(Bool(lstat(entry.paths.data())))
    assert_equal(String(entry.state(0)), "present")
    assert_true(entry.release(HolderId(4)))
    assert_true(entry.remove())
    assert_false(Bool(lstat(entry.paths.data())))
    assert_false(Bool(lstat(entry.paths.journal())))
    assert_false(Bool(lstat(entry.paths.snapshot())))
    assert_equal(String(entry.state(0)), "absent")
    var made = store.open(_pack("p"), UInt64(MIB))
    assert_equal(lstat(made.paths.data()).value().size, MIB)
    _ = made^
    _ = entry^


def test_a_remove_that_cannot_unlink_a_file_is_named() raises:
    """A journal path that is a directory with a file in it cannot be
    unlinked: the remove is refused, naming the step, not answered true."""
    var store = EntryStore(_scratch("store-remove-refused"))
    var entry = store.open(_pack("p"), UInt64(MIB))
    makedirs(entry.paths.journal(), exist_ok=True)
    _write(String(entry.paths.journal(), "/inside"), "inside")
    var refusal = String("")
    try:
        _ = entry.remove()
    except e:
        refusal = String(e)
    assert_true(
        refusal.startswith("EntryError: pack `p`: unlink entry file: "),
        String("unexpected: ", refusal),
    )
    _ = entry^


def main() raises:
    test_a_second_open_of_an_open_pack_is_refused_and_changes_nothing()
    test_a_pack_of_more_cells_than_a_u32_counts_is_refused_before_any_file()
    test_a_cache_directory_that_is_a_file_is_refused()
    test_each_failed_step_of_an_open_is_named()
    test_holds_are_counted_per_holder()
    test_a_held_entry_is_not_removed_and_an_unheld_one_is()
    test_a_remove_that_cannot_unlink_a_file_is_named()
    print("test_entry_store: PASS")
