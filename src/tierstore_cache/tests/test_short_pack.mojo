# =============================================================================
# test_short_pack.mojo: a short `.pack` is refused.
#
# A data file can end before its pack does: another program cut it, or a
# power loss lost a size that was never synced. A read of a cell past that
# end must be refused, never answered with fewer bytes or with zeros as the
# cell's (the Rust release's `read_exact_at` fails the same read). An open
# finds such a file and sets it to the pack's size again, trusting no cell.
# =============================================================================

from std.os import getenv, makedirs, remove
from std.testing import assert_equal, assert_true

from libc.path_calls import lstat
from libc.posix_io import RawWriteFd

from tierstore_cache import EntryStore, PackEntry, PackId, PackRoot

comptime MIB = 1 << 20


def _pack(key: String) raises -> PackId:
    return PackId(String(key), PackRoot.digest(List[UInt8](length=32, fill=UInt8(2))))


def _store(name: String) raises -> EntryStore:
    var tmp = getenv("TEST_TMPDIR", "")
    assert_true(tmp.byte_length() > 0, "TEST_TMPDIR is unset; run under the test runner")
    var dir = String(tmp, "/", name)
    makedirs(dir, exist_ok=True)
    return EntryStore(dir)


def _fill(mut entry: PackEntry, cell: UInt32, byte: UInt8) raises:
    """Claims `cell` and publishes it as the cell's length of `byte`."""
    assert_true(entry.claim(cell))
    var bytes = List[UInt8](length=Int(entry.cell_len(cell)), fill=byte)
    entry.publish(cell, Span(bytes))


def _cut(path: String, length: Int) raises:
    """Sets the file at `path` to `length` bytes, as another program would."""
    var file = RawWriteFd.open_existing_append(path)
    file.ftruncate_size(length)
    file.close()


def _read_error(entry: PackEntry, cell: UInt32) raises -> String:
    var buf = List[UInt8](length=MIB, fill=UInt8(0))
    try:
        _ = entry.read_cell_into(cell, Span(buf))
    except e:
        return String(e)
    return String("read")


def test_a_cell_the_data_file_cuts_short_is_refused() raises:
    """A data file cut half a MiB into cell 1 refuses cell 1, naming the
    bytes of the cell it holds, and still serves cell 0, which it holds
    whole."""
    var store = _store("short-cut")
    var entry = store.open(_pack("p"), UInt64(2 * MIB))
    _fill(entry, 0, UInt8(0x61))
    _fill(entry, 1, UInt8(0x62))
    _cut(entry.paths.data(), MIB + MIB // 2)
    assert_equal(
        _read_error(entry, 1),
        "EntryError: pack `p`: cell 1: the data file ends 524288 bytes into the cell's 1048576; the .pack is shorter than the pack",
    )
    var buf = List[UInt8](length=MIB, fill=UInt8(0))
    assert_equal(entry.read_cell_into(0, Span(buf)), MIB)
    assert_equal(buf[0], UInt8(0x61))
    assert_equal(buf[MIB - 1], UInt8(0x61))
    _ = entry^


def test_an_empty_data_file_refuses_every_present_cell() raises:
    """A data file cut to nothing refuses its first cell at its first byte."""
    var store = _store("short-empty")
    var entry = store.open(_pack("p"), UInt64(MIB))
    _fill(entry, 0, UInt8(0x61))
    _cut(entry.paths.data(), 0)
    assert_equal(
        _read_error(entry, 0),
        "EntryError: pack `p`: cell 0: the data file ends 0 bytes into the cell's 1048576; the .pack is shorter than the pack",
    )
    _ = entry^


def test_a_data_file_that_is_gone_is_refused_naming_the_read() raises:
    """A data file removed from under the entry refuses the read of a present
    cell, naming the step that failed."""
    var store = _store("short-gone")
    var entry = store.open(_pack("p"), UInt64(MIB))
    _fill(entry, 0, UInt8(0x61))
    remove(entry.paths.data())
    assert_true(_read_error(entry, 0).startswith("EntryError: pack `p`: read data file: "))
    _ = entry^


def test_the_short_last_cell_is_read_whole() raises:
    """The last cell of a pack that is not a whole number of MiB is shorter,
    and a data file of the pack's size holds it all: it is read whole, not
    refused."""
    var store = _store("short-last-cell")
    var entry = store.open(_pack("p"), UInt64(MIB + 7))
    assert_equal(entry.cells(), UInt32(2))
    assert_equal(entry.cell_len(1), UInt64(7))
    _fill(entry, 1, UInt8(0x63))
    var buf = List[UInt8](length=MIB, fill=UInt8(0))
    assert_equal(entry.read_cell_into(1, Span(buf)), 7)
    assert_equal(buf[6], UInt8(0x63))
    assert_equal(buf[7], UInt8(0))
    _ = entry^


def test_a_data_file_of_another_size_is_opened_at_the_packs_size_trusting_no_cell() raises:
    """A `.pack` left shorter than its pack, and one left longer, are each
    set to the pack's size when the entry is opened, and every cell is
    `absent`: nothing an earlier file held is served."""
    var store = _store("short-reopen")
    var paths = store.paths_of(_pack("p"))
    makedirs(paths.dir, exist_ok=True)
    with open(paths.data(), "w") as f:
        f.write("left by an earlier process")
    var entry = store.open(_pack("p"), UInt64(3 * MIB))
    assert_equal(lstat(paths.data()).value().size, 3 * MIB)
    for cell in range(3):
        assert_equal(String(entry.state(UInt32(cell))), "absent")
    assert_equal(_read_error(entry, 0), "EntryError: pack `p`: cell 0 is absent, not present")
    _ = entry^
    _cut(paths.data(), 5 * MIB)
    var again = store.open(_pack("p"), UInt64(3 * MIB))
    assert_equal(lstat(paths.data()).value().size, 3 * MIB)
    _ = again^


def main() raises:
    test_a_cell_the_data_file_cuts_short_is_refused()
    test_an_empty_data_file_refuses_every_present_cell()
    test_a_data_file_that_is_gone_is_refused_naming_the_read()
    test_the_short_last_cell_is_read_whole()
    test_a_data_file_of_another_size_is_opened_at_the_packs_size_trusting_no_cell()
    print("test_short_pack: PASS")
