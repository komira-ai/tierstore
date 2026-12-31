# =============================================================================
# test_batched_punch.mojo: a batch of PUNCHes is journaled with one fsync.
#
# Ports crates/tierstore-journal/tests/batched_punch.rs.
#
# A punch call journals one PUNCH record per run, syncs the journal once for
# the whole batch, and only then punches the data file. So a crash at any
# point of the call never restores a punched cell as `present`: before the
# sync the cells are still whole, after it the records say they are gone.
# A cell that is not `evicting`, or lies outside the pack, is refused with no
# effect. A failed punch of the data file leaves the records durable and the
# journal usable. A cell punched and published again comes back only with its
# new commit.
#
# Catches: one journal sync per run (or per cell) instead of one per call; a
# punch issued before the batch's records are synced; a crash after the sync
# and before the punch restoring the cells; a punch of a cell that is not
# `evicting`, or out of the pack, that has any effect; a failed punch of the
# data file that forgets the records are durable; a last short cell punched
# past the pack's end.
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true

from tierstore_cache import (
    BootId,
    CellRun,
    CellState,
    Crash,
    EntryFile,
    FsEntry,
    Keep,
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


def _boot_a() -> BootId:
    return BootId.filled(UInt8(0xA1))


def _boot_b() -> BootId:
    return BootId.filled(UInt8(0xB2))


def _pack() raises -> PackId:
    return PackId(String(KEY), PackRoot.digest(List[UInt8](length=32, fill=UInt8(7))))


def _open(fs: MemFs, boot: BootId) raises -> FsEntry:
    return FsEntry.open(fs, _pack(), SIZE, Optional[BootId](boot))


def _prefix() -> String:
    return String("EntryError: pack `", KEY, "`: ")


def _cell_len(cell: Int) -> Int:
    var start = cell * MIB
    var end = start + MIB
    if end > Int(SIZE):
        end = Int(SIZE)
    return end - start


def _cell_bytes(cell: Int, residency: Int) -> List[UInt8]:
    """The bytes of a residency of a cell: different for every cell and
    residency, never all zeros, so a resurrected punched cell is caught."""
    var out = List[UInt8](length=_cell_len(cell), fill=UInt8(0))
    for i in range(len(out)):
        out[i] = UInt8((cell * 31 + residency * 7 + i % 251 + 1) & 0xFF)
    return out^


def _assert_bytes(got: List[UInt8], want: List[UInt8], what: String) raises:
    assert_equal(len(got), len(want), String(what, ": length"))
    for i in range(len(got)):
        if got[i] != want[i]:
            assert_true(False, String(what, ": byte ", i, " is ", got[i], ", wanted ", want[i]))


def _assert_zero(data: List[UInt8], start: Int, end: Int, what: String) raises:
    for i in range(start, end):
        if data[i] != UInt8(0):
            assert_true(False, String(what, ": byte ", i, " is not zero"))


def _assert_states(got: List[CellState], want: List[CellState], what: String) raises:
    assert_equal(len(got), len(want), String(what, ": cells"))
    for i in range(len(got)):
        assert_true(got[i] == want[i], String(what, ": cell ", i, " is ", got[i], ", wanted ", want[i]))


def _state(entry: FsEntry, cell: Int) raises -> CellState:
    var s = entry.state(UInt32(cell))
    assert_true(Bool(s), String("cell ", cell, " has no state"))
    return s.value()


def _states(entry: FsEntry) raises -> List[CellState]:
    var out = List[CellState]()
    for c in range(CELLS):
        out.append(_state(entry, c))
    return out^


def _journal_file() -> Optional[EntryFile]:
    return Optional[EntryFile](EntryFile.JOURNAL)


def _data_file() -> Optional[EntryFile]:
    return Optional[EntryFile](EntryFile.DATA)


def _any_file() -> Optional[EntryFile]:
    return None


def _journal_syncs(fs: MemFs) -> UInt64:
    return fs.count(Op.SYNC_DATA, _journal_file())


def _punches(fs: MemFs) -> UInt64:
    return fs.count(Op.PUNCH_DATA, _data_file())


def _current(fs: MemFs, file: EntryFile, what: String) raises -> List[UInt8]:
    var bytes = fs.current(file)
    assert_true(Bool(bytes), String(what, ": the file is missing"))
    return bytes.value().copy()


def _publish(mut entry: FsEntry, cells: List[Int], residency: Int) raises:
    """Claims and publishes a residency of each cell, as a fill does."""
    for c in cells:
        var claimed = entry.claim(CellRun(UInt32(c), UInt32(1)))
        assert_equal(len(claimed), 1, String("claim of cell ", c))
        for token in claimed:
            entry.publish(token, _cell_bytes(c, residency))


def _begin(mut entry: FsEntry, cells: List[Int]) raises:
    for c in cells:
        assert_true(entry.evict_cell_cas(UInt32(c), Transition.BEGIN_EVICT), String("begin evict ", c))


def _finish(mut entry: FsEntry, cell: Int) raises:
    assert_true(entry.evict_cell_cas(UInt32(cell), Transition.FINISH_EVICT), String("finish evict ", cell))


def _committed(fs: MemFs) raises -> FsEntry:
    """An entry with every cell committed in boot A."""
    var entry = _open(fs, _boot_a())
    _publish(entry, [0, 1, 2, 3], 1)
    _ = entry.commit_batch()
    return entry^


def _runs_0_and_2() -> List[CellRun]:
    return [CellRun(UInt32(0), UInt32(1)), CellRun(UInt32(2), UInt32(2))]


def _one_run(first: Int, count: Int) -> List[CellRun]:
    return [CellRun(UInt32(first), UInt32(count))]


def _punch_error(mut entry: FsEntry, runs: List[CellRun]) raises -> String:
    try:
        _ = entry.punch(runs)
    except e:
        return String(e)
    return String("punched")


def _after_restart(fs: MemFs) raises -> List[CellState]:
    """The states a restart of the same boot sees after the process dies."""
    var after = _open(fs.crash(Crash.PROCESS), _boot_a())
    return _states(after)


def _crash_of(index: Int) -> Crash:
    if index == 0:
        return Crash.PROCESS
    if index == 1:
        return Crash.power(Keep.NOTHING)
    if index == 2:
        return Crash.power(Keep.EVERYTHING)
    return Crash.power(Keep.seeded(UInt64(3)))


def _boot_after(index: Int) -> BootId:
    if index == 0:
        return _boot_a()
    return _boot_b()


def test_a_batch_of_runs_is_journaled_with_one_fsync_before_any_punch() raises:
    """Two runs of three cells make two records, one journal sync and two
    punches; the last short cell is punched to the pack's end and no further,
    the cell states stay `evicting`, and the data file keeps its size and its
    kept cell."""
    var fs = MemFs()
    var entry = _committed(fs)
    var syncs = _journal_syncs(fs)
    _begin(entry, [0, 2, 3])
    var report = entry.punch(_runs_0_and_2())
    assert_equal(report.journal_syncs, UInt32(1), "journal syncs of the call")
    assert_equal(report.records, UInt32(2), "records of the call")
    # Cells 0 and 2 whole, cell 3 is 1000 bytes: the punch stops at the pack's end.
    assert_equal(report.bytes_punched, UInt64(2 * MIB + 1000), "bytes punched")
    assert_equal(_journal_syncs(fs), syncs + 1, "journal syncs the fs saw")
    assert_equal(_punches(fs), UInt64(2), "punches of the data file")
    # `punch` does not change the state; the caller finishes each cell.
    _assert_states(
        _states(entry),
        [CellState.EVICTING, CellState.PRESENT, CellState.EVICTING, CellState.EVICTING],
        "states after the punch",
    )
    var data = _current(fs, EntryFile.DATA, "data file")
    assert_equal(len(data), Int(SIZE), "the punch keeps the size")
    _assert_zero(data, 0, MIB, "cell 0")
    var kept = List[UInt8]()
    kept.extend(data[MIB : 2 * MIB])
    _assert_bytes(kept, _cell_bytes(1, 1), "cell 1 kept")
    _assert_zero(data, 2 * MIB, len(data), "cells 2 and 3")


def test_a_crash_after_the_punch_fsync_and_before_or_after_the_punch_never_restores_the_cells() raises:
    """A call killed after its records are synced (before the first punch,
    after the first, after both) is restored by a process crash and by three
    power losses with cells 0, 2 and 3 absent, cell 1 kept and three records
    replayed."""
    for punches_done in range(3):
        var fs = MemFs()
        var entry = _committed(fs)
        _begin(entry, [0, 2, 3])
        # The call's mutations: the record append, the journal sync, then each punch.
        fs.die_after(UInt64(2 + punches_done))
        var result = _punch_error(entry, _runs_0_and_2())
        assert_equal(result == "punched", punches_done == 2, String("the call after ", punches_done, " punches: ", result))
        for how in range(4):
            var crash = _crash_of(how)
            var what = String(punches_done, " punches, ", crash)
            var after = _open(fs.crash(crash), _boot_after(how))
            assert_true(_state(after, 0) == CellState.ABSENT, String(what, ": cell 0 is absent"))
            assert_true(_state(after, 2) == CellState.ABSENT, String(what, ": cell 2 is absent"))
            assert_true(_state(after, 3) == CellState.ABSENT, String(what, ": cell 3 is absent"))
            assert_true(_state(after, 1) != CellState.ABSENT, String(what, ": cell 1 was kept"))
            assert_equal(after.opened.records, UInt32(3), String("one ADD, two PUNCH: ", what))


def test_a_crash_before_the_punch_fsync_leaves_every_cell_present_with_its_bytes() raises:
    """A call killed after its record is written and before the sync punches
    nothing; after a power loss that keeps nothing unsynced every cell is
    rechecked and cell 1 still reads its bytes."""
    var fs = MemFs()
    var entry = _committed(fs)
    _begin(entry, [1])
    fs.die_after(UInt64(1))  # The record is written, its sync never runs.
    assert_true(_punch_error(entry, _one_run(1, 1)) != "punched", "the killed call fails")
    assert_equal(_punches(fs), UInt64(0), "no punch before the sync")
    # Power loss with nothing unsynced kept: the record is gone and the bytes are not punched.
    var after = _open(fs.crash(Crash.power(Keep.NOTHING)), _boot_b())
    _assert_states(_states(after), [CellState.RECHECK, CellState.RECHECK, CellState.RECHECK, CellState.RECHECK], "states after power loss")
    _assert_bytes(after.read_cell(UInt32(1)), _cell_bytes(1, 1), "cell 1 after power loss")


def test_a_punch_refused_for_a_cell_not_evicting_or_out_of_the_pack_has_no_effect() raises:
    """A run holding a cell that is not `evicting`, and a run reaching past
    the pack, are refused naming the cell; the journal bytes, the punches and
    the restored state of cell 0 are untouched."""
    var fs = MemFs()
    var entry = _committed(fs)
    _begin(entry, [0, 3])
    var journal = _current(fs, EntryFile.JOURNAL, "journal")
    assert_equal(_punch_error(entry, _one_run(0, 2)), String(_prefix(), "cell 1 is not evicting"))
    assert_equal(_punch_error(entry, _one_run(3, 2)), String(_prefix(), "cell 4 outside a pack of 4 cells"))
    _assert_bytes(_current(fs, EntryFile.JOURNAL, "journal after"), journal, "journal after the refusals")
    assert_equal(_punches(fs), UInt64(0), "punches after the refusals")
    assert_true(_after_restart(fs)[0] == CellState.PRESENT, "cell 0 after a restart")


def test_no_runs_or_only_empty_runs_are_a_report_of_zeros_with_no_sync() raises:
    """No runs, and a run of no cells, report zero syncs, records and bytes
    and sync nothing."""
    var fs = MemFs()
    var entry = _committed(fs)
    var syncs = _journal_syncs(fs)
    var no_runs = entry.punch(List[CellRun]())
    assert_equal(no_runs.journal_syncs, UInt32(0), "syncs of no runs")
    assert_equal(no_runs.records, UInt32(0), "records of no runs")
    assert_equal(no_runs.bytes_punched, UInt64(0), "bytes of no runs")
    var empty = entry.punch(_one_run(2, 0))
    assert_equal(empty.journal_syncs, UInt32(0), "syncs of an empty run")
    assert_equal(empty.records, UInt32(0), "records of an empty run")
    assert_equal(empty.bytes_punched, UInt64(0), "bytes of an empty run")
    assert_equal(_journal_syncs(fs), syncs, "journal syncs the fs saw")


def test_a_failed_fallocate_fails_the_call_but_the_durable_records_keep_the_cells_from_coming_back() raises:
    """A failed punch of the data file fails the call naming the step and the
    cause, leaves the journal usable, and the durable record keeps the cell
    absent after a restart until it is published and committed again."""
    var fs = MemFs()
    var entry = _committed(fs)
    _begin(entry, [1])
    fs.fail(Op.PUNCH_DATA, _any_file(), UInt64(0), "unsupported")
    assert_equal(
        _punch_error(entry, _one_run(1, 1)),
        String(_prefix(), "punch the data file: MemFs: injected punch_data failure: unsupported"),
    )
    # The journal is still usable: a failed punch leaves its state on disk known.
    assert_false(entry.journal.failed(), "the journal is usable")
    _finish(entry, 1)
    assert_true(_after_restart(fs)[1] == CellState.ABSENT, "cell 1 after the failed punch")
    _publish(entry, [1], 2)
    assert_equal(entry.commit_batch().cells_durable, UInt32(1), "cells made durable")
    assert_true(_after_restart(fs)[1] == CellState.PRESENT, "cell 1 after its new commit")


def test_a_failed_journal_append_or_sync_fails_the_punch_and_the_journal_and_punches_nothing() raises:
    """A failed append or a failed sync of the journal fails the call, punches
    nothing, marks the journal failed, and a second call is refused with the
    text that asks for a reopen."""
    for which in range(2):
        var op = Op.WRITE_AT
        if which == 1:
            op = Op.SYNC_DATA
        var fs = MemFs()
        var entry = _committed(fs)
        _begin(entry, [1])
        fs.fail(op, _journal_file(), UInt64(0), "other")
        assert_true(_punch_error(entry, _one_run(1, 1)) != "punched", String(op, ": the call fails"))
        assert_equal(_punches(fs), UInt64(0), String(op, ": punches"))
        assert_true(entry.journal.failed(), String(op, ": the journal is failed"))
        var err = _punch_error(entry, _one_run(1, 1))
        assert_true(err.find("reopen the entry").or_else(-1) >= 0, String(op, ": ", err))


def test_a_cell_punched_and_published_again_is_restored_only_after_its_new_commit() raises:
    """An evicted cell published again is still absent after a restart, and
    present with its new bytes once the batch commits."""
    var fs = MemFs()
    var entry = _committed(fs)
    _begin(entry, [2])
    _ = entry.punch(_one_run(2, 1))
    _finish(entry, 2)
    _publish(entry, [2], 2)
    assert_true(_after_restart(fs)[2] == CellState.ABSENT, "published, not committed")
    _ = entry.commit_batch()
    var after = _open(fs.crash(Crash.PROCESS), _boot_a())
    assert_true(_state(after, 2) == CellState.PRESENT, "cell 2 after its commit")
    _assert_bytes(after.read_cell(UInt32(2)), _cell_bytes(2, 2), "cell 2 bytes")


def main() raises:
    test_a_batch_of_runs_is_journaled_with_one_fsync_before_any_punch()
    test_a_crash_after_the_punch_fsync_and_before_or_after_the_punch_never_restores_the_cells()
    test_a_crash_before_the_punch_fsync_leaves_every_cell_present_with_its_bytes()
    test_a_punch_refused_for_a_cell_not_evicting_or_out_of_the_pack_has_no_effect()
    test_no_runs_or_only_empty_runs_are_a_report_of_zeros_with_no_sync()
    test_a_failed_fallocate_fails_the_call_but_the_durable_records_keep_the_cells_from_coming_back()
    test_a_failed_journal_append_or_sync_fails_the_punch_and_the_journal_and_punches_nothing()
    test_a_cell_punched_and_published_again_is_restored_only_after_its_new_commit()
    print("test_batched_punch: PASS")
