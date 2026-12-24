# =============================================================================
# test_entry_cells.mojo: the states of an entry's cells and the reads of them.
#
# A cell moves only from the state each transition names (the Rust release's
# `Transition` table, crates/tierstore-fetch-api/src/cell.rs), so a fill that
# lost its claim cannot publish over another, and only a `present` cell is
# read: a reader is never given bytes that are being written, that failed
# their check, or that are not there.
# =============================================================================

from std.os import getenv, makedirs
from std.testing import assert_equal, assert_false, assert_true

from byte_buffer.buffer_pool import BufferPool

from tierstore_cache import (
    CELL_BYTES,
    CellState,
    EntryStore,
    PackEntry,
    PackId,
    PackRoot,
    cell_count,
)

comptime MIB = 1 << 20


def _open(name: String, size: UInt64) raises -> PackEntry:
    var tmp = getenv("TEST_TMPDIR", "")
    assert_true(tmp.byte_length() > 0, "TEST_TMPDIR is unset; run under the test runner")
    var dir = String(tmp, "/", name)
    makedirs(dir, exist_ok=True)
    var store = EntryStore(dir)
    return store.open(PackId("p", PackRoot.digest(List[UInt8](length=32, fill=UInt8(2)))), size)


def _error_of_publish(mut entry: PackEntry, cell: UInt32, length: Int) raises -> String:
    var bytes = List[UInt8](length=length, fill=UInt8(0x61))
    try:
        entry.publish(cell, Span(bytes))
    except e:
        return String(e)
    return String("published")


def _error_of_read(entry: PackEntry, cell: UInt32, length: Int = MIB) raises -> String:
    var buf = List[UInt8](length=length, fill=UInt8(0))
    try:
        _ = entry.read_cell_into(cell, Span(buf))
    except e:
        return String(e)
    return String("read")


def _state(entry: PackEntry, cell: UInt32) raises -> String:
    return String(entry.state(cell))


def test_the_states_have_the_rust_releases_numbers() raises:
    """Each state is the Rust release's number, so a log or a metric of
    either release names the same state."""
    assert_equal(CellState.ABSENT.bits(), UInt8(0))
    assert_equal(CellState.CLAIMED.bits(), UInt8(1))
    assert_equal(CellState.PRESENT.bits(), UInt8(2))
    assert_equal(CellState.BAD.bits(), UInt8(5))
    assert_true(CellState.ABSENT != CellState.BAD)


def test_a_pack_is_cut_into_cells_of_a_mib() raises:
    """The cells of a pack are its size in MiB rounded up: none for an empty
    pack, one for a byte or a whole MiB, two for a MiB and a byte."""
    assert_equal(CELL_BYTES, UInt64(MIB))
    assert_equal(cell_count(0), UInt64(0))
    assert_equal(cell_count(1), UInt64(1))
    assert_equal(cell_count(UInt64(MIB)), UInt64(1))
    assert_equal(cell_count(UInt64(MIB) + 1), UInt64(2))


def test_a_claim_is_won_once_and_publish_makes_the_cell_readable() raises:
    """`absent -> claimed` is won by the first claim only; the publish of the
    claimed cell writes its bytes and makes it `present`, and it reads back."""
    var entry = _open("cells-publish", UInt64(3 * MIB))
    assert_equal(_state(entry, 1), "absent")
    assert_true(entry.claim(1))
    assert_false(entry.claim(1))
    assert_equal(_state(entry, 1), "claimed")
    assert_equal(_error_of_read(entry, 1), "EntryError: pack `p`: cell 1 is claimed, not present")
    var bytes = List[UInt8](length=MIB, fill=UInt8(0x62))
    entry.publish(1, Span(bytes))
    assert_equal(_state(entry, 1), "present")
    assert_false(entry.claim(1))
    var buf = List[UInt8](length=MIB, fill=UInt8(0))
    assert_equal(entry.read_cell_into(1, Span(buf)), MIB)
    assert_equal(buf[0], UInt8(0x62))
    assert_equal(buf[MIB - 1], UInt8(0x62))
    _ = entry^


def test_a_publish_of_a_cell_not_claimed_is_refused_with_nothing_written() raises:
    """A cell nobody claimed, or one already published, is refused and keeps
    its state."""
    var entry = _open("cells-not-claimed", UInt64(2 * MIB))
    assert_equal(_error_of_publish(entry, 0, MIB), "EntryError: pack `p`: cell 0 is not claimed")
    assert_equal(_state(entry, 0), "absent")
    assert_true(entry.claim(0))
    assert_equal(_error_of_publish(entry, 0, MIB), "published")
    assert_equal(_error_of_publish(entry, 0, MIB), "EntryError: pack `p`: cell 0 is not claimed")
    assert_equal(_state(entry, 0), "present")
    _ = entry^


def test_bytes_of_another_length_are_refused_and_the_cell_is_absent_again() raises:
    """A publish of a byte fewer than the short last cell's 7, or of a byte
    more, is refused naming both lengths, and the cell goes back to
    `absent`, so another fill can claim it."""
    var entry = _open("cells-length", UInt64(MIB + 7))
    assert_true(entry.claim(1))
    assert_equal(_error_of_publish(entry, 1, 6), "EntryError: pack `p`: cell 1 needs 7 bytes, 6 given")
    assert_equal(_state(entry, 1), "absent")
    assert_true(entry.claim(1))
    assert_equal(_error_of_publish(entry, 1, 8), "EntryError: pack `p`: cell 1 needs 7 bytes, 8 given")
    assert_equal(_state(entry, 1), "absent")
    _ = entry^


def test_abandon_and_mark_bad_leave_a_claimed_cell_only() raises:
    """`claimed -> absent` and `claimed -> bad` move a claimed cell and no
    other; a bad cell is neither claimed again nor read."""
    var entry = _open("cells-abandon-bad", UInt64(2 * MIB))
    assert_false(entry.abandon(0))
    assert_false(entry.mark_bad(0))
    assert_true(entry.claim(0))
    assert_true(entry.abandon(0))
    assert_equal(_state(entry, 0), "absent")
    assert_true(entry.claim(1))
    assert_true(entry.mark_bad(1))
    assert_equal(_state(entry, 1), "bad")
    assert_false(entry.claim(1))
    assert_false(entry.abandon(1))
    assert_equal(_error_of_read(entry, 1), "EntryError: pack `p`: cell 1 is bad, not present")
    _ = entry^


def test_a_cell_outside_the_pack_is_refused() raises:
    """Every call names a cell of the pack; the one past the last is refused,
    naming the pack's cells."""
    var entry = _open("cells-outside", UInt64(3 * MIB))
    var refusal = String("EntryError: pack `p`: cell 3 outside a pack of 3 cells")
    var claim = String()
    try:
        _ = entry.claim(3)
    except e:
        claim = String(e)
    assert_equal(claim, refusal)
    assert_equal(_error_of_publish(entry, 3, MIB), refusal)
    assert_equal(_error_of_read(entry, 3), refusal)
    _ = entry^


def test_a_buffer_shorter_than_the_cell_is_refused_with_nothing_read() raises:
    """A read into a buffer a byte shorter than the cell is refused, and the
    buffer keeps what it held."""
    var entry = _open("cells-short-buffer", UInt64(MIB))
    assert_true(entry.claim(0))
    var bytes = List[UInt8](length=MIB, fill=UInt8(0x63))
    entry.publish(0, Span(bytes))
    var buf = List[UInt8](length=MIB - 1, fill=UInt8(0))
    var refusal = String()
    try:
        _ = entry.read_cell_into(0, Span(buf))
    except e:
        refusal = String(e)
    assert_equal(refusal, "EntryError: pack `p`: the buffer of 1048575 bytes is shorter than cell 0's 1048576")
    assert_equal(buf[0], UInt8(0))
    _ = entry^


def test_a_cell_reads_into_a_buffer_of_a_pool() raises:
    """A cell is read into a leased buffer of a fixed pool, the buffer a read
    holds, with nothing allocated for the read."""
    var entry = _open("cells-pool", UInt64(MIB + 5))
    assert_true(entry.claim(1))
    var bytes = List[UInt8](length=5, fill=UInt8(0x64))
    entry.publish(1, Span(bytes))
    var pool = BufferPool(buffer_size=MIB, count=1)
    var lease = pool.lease()
    assert_true(Bool(lease))
    var buffer = lease.take()
    assert_equal(entry.read_cell_into(1, buffer.into_span_capacity()), 5)
    assert_equal(buffer.read_u8_at(4), UInt8(0x64))
    _ = buffer^
    _ = pool^
    _ = entry^


def main() raises:
    test_the_states_have_the_rust_releases_numbers()
    test_a_pack_is_cut_into_cells_of_a_mib()
    test_a_claim_is_won_once_and_publish_makes_the_cell_readable()
    test_a_publish_of_a_cell_not_claimed_is_refused_with_nothing_written()
    test_bytes_of_another_length_are_refused_and_the_cell_is_absent_again()
    test_abandon_and_mark_bad_leave_a_claimed_cell_only()
    test_a_cell_outside_the_pack_is_refused()
    test_a_buffer_shorter_than_the_cell_is_refused_with_nothing_read()
    test_a_cell_reads_into_a_buffer_of_a_pool()
    print("test_entry_cells: PASS")
