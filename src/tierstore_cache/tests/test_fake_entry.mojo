# =============================================================================
# test_fake_entry.mojo: an entry over the crash-modelling file system.
#
# `FsEntry` follows the entry contract (the CAS rules of the cell states, the
# last use, `read_cell`), so the evictor's tests can run on it with a file
# system that loses what a crash would lose. This file proves the entry's own
# behaviour: a claim is won once, a publish writes only the cell it owns and
# returns it to `absent` when it fails, the evictor's steps win only from their
# state and keep the durable bit, a cell that is not on disk is not read, the
# last use survives a close, and an open that cannot size its data file or sync
# its directory fails.
#
# It ports crates/tierstore-journal/tests/fs_entry.rs.
#
# Catches: a durable bit set before its bytes are synced and not counted; a publish that writes bytes for a cell it does not own, or leaves a
# cell `claimed` after a failed write; a claim that wins a cell twice; evictor
# steps that win from the wrong state; a touch that lowers the last use; a read
# of a cell that is not on disk; an open that hides a failed resize or a failed
# directory sync.
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true

from tierstore_cache import (
    BootId,
    CellByte,
    CellRun,
    CellState,
    Crash,
    EntryFile,
    FsEntry,
    MemFs,
    Op,
    PackId,
    PackRoot,
    Transition,
)

comptime MIB = 1 << 20
comptime SIZE = UInt64(3 * MIB + 1000)
comptime CELLS = 4
comptime KEY = "packs/0123/abcd.pack"


def _pack() raises -> PackId:
    return PackId(String(KEY), PackRoot.digest(List[UInt8](length=32, fill=UInt8(7))))


def _boot_a() -> Optional[BootId]:
    return Optional[BootId](BootId.filled(UInt8(0xA1)))


def _prefix() -> String:
    return String("EntryError: pack `", KEY, "`: ")


def _cell_len(cell: Int) -> Int:
    var start = cell * MIB
    var end = start + MIB
    if end > Int(SIZE):
        end = Int(SIZE)
    return end - start


def _cell_bytes(cell: Int, residency: Int) -> List[UInt8]:
    var out = List[UInt8](length=_cell_len(cell), fill=UInt8(0))
    for i in range(len(out)):
        out[i] = UInt8((cell * 31 + residency * 7 + i % 251 + 1) % 256)
    return out^


def _assert_bytes(got: List[UInt8], want: List[UInt8], what: String) raises:
    assert_equal(len(got), len(want), String(what, ": length"))
    for i in range(len(got)):
        if got[i] != want[i]:
            assert_true(False, String(what, ": byte ", i, " is ", got[i], ", wanted ", want[i]))


def _assert_u32s(got: List[UInt32], want: List[UInt32], what: String) raises:
    assert_equal(len(got), len(want), String(what, ": length"))
    for i in range(len(got)):
        assert_equal(got[i], want[i], String(what, ": item ", i))


def _open(fs: MemFs) raises -> FsEntry:
    return FsEntry.open(fs, _pack(), SIZE, _boot_a())


def _open_error(fs: MemFs) raises -> String:
    try:
        _ = FsEntry.open(fs, _pack(), SIZE, _boot_a())
    except e:
        return String(e)
    return String("opened")


def _state(entry: FsEntry, cell: Int) -> String:
    var s = entry.state(UInt32(cell))
    if s:
        return String(s.value())
    return String("none")


def _byte(entry: FsEntry, cell: Int) -> Int:
    var b = entry.load(UInt32(cell))
    if b:
        return Int(b.value().value)
    return -1


def _publish_error(mut entry: FsEntry, cell: Int, bytes: List[UInt8]) raises -> String:
    try:
        entry.publish(UInt32(cell), bytes)
    except e:
        return String(e)
    return String("published")


def _read_error(mut entry: FsEntry, cell: Int) raises -> String:
    try:
        _ = entry.read_cell(UInt32(cell))
    except e:
        return String(e)
    return String("read")


def _publish_all(mut entry: FsEntry, cells: List[Int], residency: Int) raises:
    for c in cells:
        var won = entry.claim(CellRun(UInt32(c), UInt32(1)))
        for w in won:
            entry.publish(w, _cell_bytes(c, residency))


def test_claims_publish_once_and_a_failed_publish_returns_the_cell_to_absent() raises:
    """A claim wins each absent cell once; a publish of the wrong length or
    over a failed write returns its cell to `absent`; an abandon does too; a
    publish of a cell that is not claimed is refused; a published cell reads
    back and is the one pending journal record."""
    var fs = MemFs()
    var e = _open(fs)
    assert_true(e.pack == _pack(), "the entry names the pack it was opened on")
    assert_equal(e.size, SIZE, "the entry's size")
    assert_equal(e.cell_count(), UInt32(CELLS), "the entry's cell count")

    var won = e.claim(CellRun(UInt32(0), UInt32(3)))
    _assert_u32s(won, [UInt32(0), UInt32(1), UInt32(2)], "cells won by the first claim")
    assert_equal(len(e.claim(CellRun(UInt32(0), UInt32(3)))), 0, "claimed cells are skipped")

    # Wrong length: back to absent.
    assert_equal(
        _publish_error(e, 0, List[UInt8](length=3, fill=UInt8(1))),
        String(_prefix(), "cell 0 needs ", _cell_len(0), " bytes, 3 given"),
        "publish of 3 bytes into cell 0",
    )
    assert_equal(_state(e, 0), "absent", "cell 0 after a publish of the wrong length")

    # A failed write: back to absent.
    fs.fail(Op.WRITE_AT, Optional[EntryFile](EntryFile.DATA), UInt64(0), String("storage full"))
    assert_equal(
        _publish_error(e, 1, _cell_bytes(1, 1)),
        String(_prefix(), "pwrite the cell: MemFs: injected write_at failure: storage full"),
        "publish of cell 1 over a failed write",
    )
    assert_equal(_state(e, 1), "absent", "cell 1 after a failed write")

    # Abandon.
    assert_true(e.abandon(UInt32(2)), "abandon of claimed cell 2")
    assert_equal(_state(e, 2), "absent", "cell 2 after an abandon")

    # A cell that left `claimed` is refused a publish.
    var t = e.claim(CellRun(UInt32(3), UInt32(1)))
    _assert_u32s(t, [UInt32(3)], "claim of cell 3")
    var t2 = e.claim(CellRun(UInt32(2), UInt32(1)))
    _assert_u32s(t2, [UInt32(2)], "claim of cell 2 again")
    assert_true(e.abandon(UInt32(2)), "abandon of cell 2 again")
    assert_equal(
        _publish_error(e, 2, _cell_bytes(2, 1)),
        String(_prefix(), "cell 2 is not claimed"),
        "publish of cell 2 after it left claimed",
    )
    assert_equal(_state(e, 2), "absent", "cell 2 after the refused publish")
    e.publish(UInt32(3), _cell_bytes(3, 1))
    assert_equal(_state(e, 3), "present", "cell 3 after its publish")
    _assert_bytes(e.read_cell(UInt32(3)), _cell_bytes(3, 1), "cell 3 read back")
    assert_equal(e.journal.pending(), 1, "pending journal records after one publish")


def test_evictor_steps_win_only_from_their_state_and_keep_the_durable_bit() raises:
    """`begin evict` wins from `present` and `abort evict` from `evicting`,
    each keeping the durable bit; a step from another state, or on a cell
    outside the pack, loses; a bad cell and a cell outside the pack are not
    read."""
    var fs = MemFs()
    var e = _open(fs)
    _publish_all(e, [0], 1)
    _ = e.commit_batch()
    assert_false(e.evict_cell_cas(UInt32(0), Transition.ABORT_EVICT), "abort of a present cell")
    assert_true(e.evict_cell_cas(UInt32(0), Transition.BEGIN_EVICT), "begin of a present cell")
    assert_equal(_byte(e, 0), 0x84, "cell 0 evicting and durable")
    assert_false(e.evict_cell_cas(UInt32(0), Transition.BEGIN_EVICT), "begin of an evicting cell")
    assert_true(e.evict_cell_cas(UInt32(0), Transition.ABORT_EVICT), "abort of an evicting cell")
    assert_equal(_byte(e, 0), 0x82, "cell 0 present and durable again")
    assert_false(
        e.evict_cell_cas(UInt32(9), Transition.BEGIN_EVICT), "begin outside the pack"
    )

    var t = e.claim(CellRun(UInt32(1), UInt32(1)))
    _assert_u32s(t, [UInt32(1)], "claim of cell 1")
    assert_true(e.mark_bad(UInt32(1)), "mark_bad of claimed cell 1")

    # Two absent, one present, one bad.
    assert_equal(_state(e, 0), "present", "state of cell 0")
    assert_equal(_state(e, 1), "bad", "state of cell 1")
    assert_equal(_state(e, 2), "absent", "state of cell 2")
    assert_equal(_state(e, 3), "absent", "state of cell 3")

    assert_equal(
        _read_error(e, 1),
        String(_prefix(), "cell 1 is bad, not readable"),
        "read of a bad cell",
    )
    assert_equal(
        _read_error(e, 4),
        String(_prefix(), "cell 4 outside a pack of 4 cells"),
        "read of a cell outside the pack",
    )


def test_a_failed_read_of_a_cell_is_an_io_error() raises:
    """A read of a present cell whose data file read fails is an error naming
    the read, not bytes."""
    var fs = MemFs()
    var e = _open(fs)
    _publish_all(e, [0], 1)
    fs.fail(Op.READ, Optional[EntryFile](EntryFile.DATA), UInt64(0), String("other"))
    assert_equal(
        _read_error(e, 0),
        String(_prefix(), "pread the cell: MemFs: injected read failure: other"),
        "read of cell 0 over a failed data read",
    )


def test_touches_keep_the_greatest_last_use() raises:
    """The last use starts at zero and a touch only raises it, so an older
    touch after a newer one leaves the newer; nothing is early durable on a
    fresh entry."""
    var fs = MemFs()
    var e = _open(fs)
    assert_equal(e.last_use(), UInt64(0), "last use of a fresh entry")
    e.touch(UInt64(5500))
    e.touch(UInt64(2000))
    assert_equal(e.last_use(), UInt64(5500), "last use after an older touch")
    e.touch(UInt64(9000))
    assert_equal(e.last_use(), UInt64(9000), "last use after a newer touch")
    assert_equal(e.early_durable(), UInt32(0), "early durable of a fresh entry")


def test_the_last_use_is_kept_by_a_close_and_restored() raises:
    """A close folds the last use into the snapshot, so the entry reopened
    after the process ends has it, in the recovery and on the entry."""
    var fs = MemFs()
    var e = _open(fs)
    e.touch(UInt64(42000))
    e.close()
    var restarted = fs.crash(Crash.PROCESS)
    var after = _open(restarted)
    assert_equal(after.opened.last_use, UInt64(42000), "last use in the recovery")
    assert_equal(after.last_use(), UInt64(42000), "last use of the reopened entry")


def test_an_open_that_cannot_set_the_data_file_or_sync_its_directory_fails() raises:
    """An open whose data file cannot be sized fails naming that, and an open
    whose directory cannot be synced fails naming that."""
    var fs = MemFs()
    fs.fail(Op.SET_LEN, Optional[EntryFile](EntryFile.DATA), UInt64(0), String("storage full"))
    assert_equal(
        _open_error(fs),
        String(_prefix(), "set the data file's length: MemFs: injected set_len failure: storage full"),
        "open over a failed resize",
    )
    var other = MemFs()
    other.fail(Op.SYNC_DIR, None, UInt64(0), String("other"))
    assert_equal(
        _open_error(other),
        String(_prefix(), "fsync the entry directory: MemFs: injected sync_dir failure: other"),
        "open over a failed directory sync",
    )


def test_the_order_check_counts_nothing_when_bytes_are_synced_before_the_durable_bit() raises:
    """The count the crash tests rely on stays zero through a publish and a
    commit: a durable bit is set only on a cell whose bytes were synced."""
    var fs = MemFs()
    var e = _open(fs)
    _publish_all(e, [2], 1)
    assert_equal(e.early_durable(), UInt32(0), "early durable after a publish")
    _publish_all(e, [1], 1)
    var report = e.commit_batch()
    assert_equal(report.cells_durable, UInt32(2), "cells made durable by the commit")
    assert_equal(e.early_durable(), UInt32(0), "early durable after the commit")
    assert_true(e.load(UInt32(2)).value() == CellByte.of(CellState.PRESENT, True), "cell 2 present and durable")


def test_the_order_check_counts_a_durable_bit_set_before_the_bytes_are_synced() raises:
    """The check the crash tests rely on (`early_durable` stays 0) sees the
    defect it is for: a `durable` bit set on a cell whose bytes were written
    but not synced. After the sync a commit counts nothing more."""
    var fs = MemFs()
    var e = _open(fs)
    _publish_all(e, [2], 1)
    assert_equal(e.early_durable(), UInt32(0), "early durable after a publish")
    assert_true(e.mark_durable(UInt32(2)), "durable bit set on cell 2 before its sync")
    assert_equal(e.early_durable(), UInt32(1), "early durable after the early bit")
    assert_true(e.load(UInt32(2)).value() == CellByte.of(CellState.PRESENT, True), "cell 2 present and durable")
    # After the sync it counts nothing.
    _publish_all(e, [1], 1)
    var report = e.commit_batch()
    assert_equal(report.cells_durable, UInt32(1), "cells made durable by the commit")
    assert_equal(e.early_durable(), UInt32(1), "early durable after the commit")
    assert_true(e.load(UInt32(1)).value() == CellByte.of(CellState.PRESENT, True), "cell 1 present and durable")


def main() raises:
    test_claims_publish_once_and_a_failed_publish_returns_the_cell_to_absent()
    test_evictor_steps_win_only_from_their_state_and_keep_the_durable_bit()
    test_a_failed_read_of_a_cell_is_an_io_error()
    test_touches_keep_the_greatest_last_use()
    test_the_last_use_is_kept_by_a_close_and_restored()
    test_an_open_that_cannot_set_the_data_file_or_sync_its_directory_fails()
    test_the_order_check_counts_nothing_when_bytes_are_synced_before_the_durable_bit()
    test_the_order_check_counts_a_durable_bit_set_before_the_bytes_are_synced()
    print("test_fake_entry: PASS")
