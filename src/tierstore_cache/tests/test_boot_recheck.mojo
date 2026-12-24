# =============================================================================
# test_boot_recheck.mojo: boot ids, `recheck`, distrust and retirement.
#
# Ports crates/tierstore-journal/tests/boot_recheck.rs, distrust.rs and
# retired.rs.
#
# A process crash in the same boot restores committed cells `present` and
# durable, with no recheck. A restart in another boot, or with no boot id on
# either side, restores every committed cell `recheck`: not served, not
# claimable, its bytes on disk until a re-hash settles it. A cell whose bytes
# match becomes `present`; one whose bytes differ becomes `absent` and is
# fetched again. A fold in the new boot keeps unverified cells `recheck`, a
# failed recheck is not rechecked again after a restart, and the next commit
# forgets it. Cells the entry distrusts (committed in this boot, found not on
# the disk) come back `recheck` after a fold. A retired journal commits,
# punches and folds nothing, and what it committed before is replayed as it
# was. A recheck here compares the bytes read from the cell with the bytes
# expected.
#
# Catches: a same-boot restart that re-hashes (or a restored cell without its
# durable bit); a restart in another boot, or with no boot id on either side,
# that trusts a cell; a `recheck` cell that is served or claimed; a corrupted
# cell served after its re-hash, or not fetchable again; a fold in the new
# boot that turns unverified cells into trusted ones; a re-hashed cell that is
# rechecked again at every restart; a distrusted cell that a fold writes
# `present` again, or a cell that was not trusted reported as distrusted; a
# commit, a punch or a fold of a removed entry that writes its records or its
# snapshot into the files of the pack's next entry.
# =============================================================================

from std.testing import assert_equal, assert_true, assert_false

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
    Settle,
    Transition,
    Trust,
)

comptime MIB = 1 << 20
comptime SIZE = UInt64(3 * MIB + 1000)
comptime CELLS = 4


def _boot_a() -> Optional[BootId]:
    return Optional[BootId](BootId.filled(UInt8(0xA1)))


def _boot_b() -> Optional[BootId]:
    return Optional[BootId](BootId.filled(UInt8(0xB2)))


def _no_boot() -> Optional[BootId]:
    return Optional[BootId](None)


def _pack() raises -> PackId:
    return PackId(
        String("packs/0123/abcd.pack"),
        PackRoot.digest(List[UInt8](length=32, fill=UInt8(7))),
    )


def _cell_len(cell: Int) -> Int:
    var start = cell * MIB
    var end = start + MIB
    if end > Int(SIZE):
        end = Int(SIZE)
    return end - start


def _cell_bytes(cell: Int, residency: Int) -> List[UInt8]:
    """The bytes of residency `residency` of `cell`: different for every cell
    and residency, never all zeros."""
    var out = List[UInt8](length=_cell_len(cell), fill=UInt8(0))
    for i in range(len(out)):
        out[i] = UInt8((cell * 31 + residency * 7 + i % 251 + 1) & 0xFF)
    return out^


def _same_bytes(got: List[UInt8], want: List[UInt8]) -> Bool:
    if len(got) != len(want):
        return False
    for i in range(len(got)):
        if got[i] != want[i]:
            return False
    return True


def _assert_bytes(got: List[UInt8], want: List[UInt8], what: String) raises:
    assert_equal(len(got), len(want), String(what, ": length"))
    for i in range(len(got)):
        assert_true(got[i] == want[i], String(what, ": byte ", i))


def _assert_opt_bytes(
    got: Optional[List[UInt8]], want: Optional[List[UInt8]], what: String
) raises:
    assert_equal(Bool(got), Bool(want), String(what, ": presence"))
    if got:
        _assert_bytes(got.value(), want.value(), what)


def _assert_states(
    got: List[CellState], want: List[CellState], what: String
) raises:
    assert_equal(len(got), len(want), String(what, ": number of cells"))
    for i in range(len(got)):
        assert_true(
            got[i] == want[i],
            String(what, ": cell ", i, " is ", got[i], ", want ", want[i]),
        )


def _assert_cell(
    entry: FsEntry, cell: Int, want: CellState, what: String
) raises:
    var got = entry.state(UInt32(cell))
    assert_true(Bool(got), String(what, ": cell ", cell, " has no state"))
    assert_true(
        got.value() == want,
        String(what, ": cell ", cell, " is ", got.value(), ", want ", want),
    )


def _open(fs: MemFs, boot: Optional[BootId]) raises -> FsEntry:
    return FsEntry.open(fs, _pack(), SIZE, boot)


def _publish(mut entry: FsEntry, cells: List[Int], residency: Int) raises:
    """Claims and publishes residency `residency` of each of `cells`."""
    for c in cells:
        var claimed = entry.claim(CellRun(UInt32(c), UInt32(1)))
        assert_equal(len(claimed), 1, String("claim of cell ", c))
        for token in claimed:
            entry.publish(token, _cell_bytes(c, residency))


def _evict(mut entry: FsEntry, runs: List[CellRun]) raises:
    """Evicts `runs`: present to evicting on each cell, the journaled punch,
    then evicting to absent."""
    for run in runs:
        for k in range(Int(run.count)):
            var c = run.first + UInt32(k)
            assert_true(
                entry.evict_cell_cas(c, Transition.BEGIN_EVICT),
                String("begin evict ", c),
            )
    _ = entry.punch(runs)
    for run in runs:
        for k in range(Int(run.count)):
            var c = run.first + UInt32(k)
            assert_true(
                entry.evict_cell_cas(c, Transition.FINISH_EVICT),
                String("finish evict ", c),
            )


def _written(fs: MemFs, boot: Optional[BootId]) raises -> FsEntry:
    """An entry with cells 0..3 committed and cell 3 published but not
    committed."""
    var entry = _open(fs, boot)
    _publish(entry, List[Int](0, 1, 2), 1)
    _ = entry.commit_batch()
    _publish(entry, List[Int](3), 1)
    return entry^


def _recheck(mut entry: FsEntry, cell: Int, residency: Int) raises -> Bool:
    """What the server's recheck does for one cell: read the bytes on disk,
    compare them with the expected bytes, settle. Whether they matched."""
    var bytes = entry.read_cell(UInt32(cell))
    var ok = _same_bytes(bytes, _cell_bytes(cell, residency))
    var how = Settle.RECHECK_OK if ok else Settle.RECHECK_FAILED
    assert_true(entry.settle(UInt32(cell), how), String("settle cell ", cell))
    return ok


def test_a_process_crash_in_the_same_boot_restores_committed_cells_present_and_durable() raises:
    """A process crash in the same boot restores cells 0..2 as present with
    the durable bit, no recheck; the published but never committed cell 3 is
    absent."""
    var fs = MemFs()
    var entry = _written(fs, _boot_a())
    var after = _open(fs.crash(Crash.PROCESS), _boot_a())
    assert_true(after.opened.trust == Trust.SAME_BOOT, "trust is same boot")
    assert_equal(after.opened.count(CellState.RECHECK), UInt32(0))
    for c in range(3):
        var byte = after.load(UInt32(c))
        assert_true(Bool(byte), String("cell ", c, " has a byte"))
        assert_true(byte.value().value == UInt8(0x82), String("cell ", c, " is present+durable"))
        assert_true(byte.value().servable(), String("cell ", c, " is servable"))
    _assert_cell(after, 3, CellState.ABSENT, "published, never committed")
    _ = entry^


def _restart_case(written_in: Optional[BootId], now: Optional[BootId], what: String) raises:
    var fs = MemFs()
    var entry = _written(fs, written_in)
    var after = _open(fs.crash(Crash.PROCESS), now)
    assert_true(after.opened.trust == Trust.RECHECK, String(what, ": trust is recheck"))
    assert_equal(after.opened.count(CellState.RECHECK), UInt32(3), String(what, ": recheck cells"))
    assert_equal(after.opened.count(CellState.PRESENT), UInt32(0), String(what, ": present cells"))
    for c in range(3):
        var byte = after.load(UInt32(c))
        assert_true(Bool(byte), String(what, ": cell ", c, " has a byte"))
        assert_true(byte.value().value == UInt8(0x03), String(what, ": cell ", c, " is recheck"))
        assert_false(
            byte.value().servable(),
            String(what, ": the mount does not serve recheck cell ", c),
        )
        # A recheck cell is not claimable: its bytes are on disk.
        var won = after.claim(CellRun(UInt32(c), UInt32(1)))
        assert_equal(len(won), 0, String(what, ": claim of recheck cell ", c))
    _ = entry^


def test_a_restart_in_another_boot_or_with_no_boot_id_restores_every_cell_recheck_unservable() raises:
    """Another boot, a restart that cannot read its boot id, and files written
    with no boot id each restore all three committed cells recheck: not
    servable, not claimable."""
    _restart_case(_boot_a(), _boot_b(), "another boot")
    _restart_case(_boot_a(), _no_boot(), "no boot id now")
    _restart_case(_no_boot(), _boot_a(), "no boot id written")


def test_a_corrupted_cell_fails_its_recheck_is_fetched_again_and_the_good_ones_become_present() raises:
    """A cell whose bytes the device lost fails its recheck and is absent, is
    claimable and fetched again; the good cell becomes present; the commit
    makes both durable; after a process crash cell 2 is still recheck."""
    var fs = MemFs()
    var entry = _written(fs, _boot_a())
    var lost = fs.crash(Crash.power(Keep.NOTHING))
    # The device lost a write it had acknowledged: one byte of cell 1 is wrong.
    lost.corrupt(EntryFile.DATA, UInt64(MIB + 17), UInt8(0x40))
    var after = _open(lost, _boot_b())
    assert_true(_recheck(after, 0, 1), "cell 0 matches its recheck")
    assert_false(_recheck(after, 1, 1), "cell 1 fails its recheck")
    _assert_cell(after, 0, CellState.PRESENT, "after the recheck")
    _assert_cell(after, 1, CellState.ABSENT, "after the failed recheck")
    # The corrupted cell is claimable and is fetched again.
    _publish(after, List[Int](1), 1)
    var report = after.commit_batch()
    # Cell 0 (rechecked) and cell 1 (refetched) are committed in this boot.
    assert_equal(report.cells_durable, UInt32(2), "cells made durable")
    assert_equal(report.records, UInt32(1), "records appended")
    # Cell 2 was never rechecked: after a process crash in boot B it is still
    # recheck, and cells 0 and 1 are trusted.
    var again = _open(lost.crash(Crash.PROCESS), _boot_b())
    var want = List[CellState](
        CellState.PRESENT, CellState.PRESENT, CellState.RECHECK, CellState.ABSENT
    )
    _assert_states(again.opened.states(), want, "restored after the failed recheck")
    _assert_bytes(again.read_cell(1), _cell_bytes(1, 1), "refetched cell 1")
    _ = entry^


def test_a_fold_in_the_new_boot_keeps_unverified_cells_recheck() raises:
    """The open in another boot folds a snapshot of boot B, yet a restart in
    boot B still finds all three cells recheck and none present."""
    var fs = MemFs()
    var entry = _written(fs, _boot_a())
    var after = _open(fs.crash(Crash.power(Keep.NOTHING)), _boot_b())
    assert_true(
        after.opened.folded,
        "the open in another boot writes a snapshot of boot B",
    )
    after.close()
    # Same boot B again: the snapshot is boot B's, but its cells were never
    # rechecked.
    var again = _open(after.fs().crash(Crash.PROCESS), _boot_b())
    assert_equal(again.opened.count(CellState.RECHECK), UInt32(3), "recheck cells")
    assert_equal(again.opened.count(CellState.PRESENT), UInt32(0), "present cells")
    _ = entry^


def test_a_failed_recheck_is_not_rechecked_again_after_a_restart() raises:
    """A cell that failed its recheck is absent after a restart in the same
    boot; the two cells never rechecked stay recheck."""
    var fs = MemFs()
    var entry = _written(fs, _boot_a())
    var lost = fs.crash(Crash.power(Keep.NOTHING))
    lost.corrupt(EntryFile.DATA, UInt64(5), UInt8(0x01))
    var after = _open(lost, _boot_b())
    assert_false(_recheck(after, 0, 1), "cell 0 fails its recheck")
    after.close()
    var again = _open(lost.crash(Crash.PROCESS), _boot_b())
    var want = List[CellState](
        CellState.ABSENT, CellState.RECHECK, CellState.RECHECK, CellState.ABSENT
    )
    _assert_states(again.opened.states(), want, "restored after the failed recheck")
    _ = entry^


def test_a_failed_recheck_is_dropped_by_the_next_commit_too() raises:
    """A commit with nothing to make durable syncs no data, yet forgets the
    cell that failed its recheck."""
    var fs = MemFs()
    var entry = _written(fs, _boot_a())
    var lost = fs.crash(Crash.power(Keep.NOTHING))
    lost.corrupt(EntryFile.DATA, UInt64(5), UInt8(0x01))
    var after = _open(lost, _boot_b())
    assert_false(_recheck(after, 0, 1), "cell 0 fails its recheck")
    assert_true(after.journal.to_recheck().contains(UInt32(0)), "cell 0 is to recheck")
    # Nothing to make durable, yet the commit forgets the failed cell.
    assert_equal(after.commit_batch().data_syncs, UInt32(0), "data syncs")
    assert_false(after.journal.to_recheck().contains(UInt32(0)), "cell 0 forgotten")
    _ = entry^


def test_expiring_a_bad_cell_changes_nothing_the_journal_holds() raises:
    """Expiring a bad cell appends no pending record and leaves nothing to
    recheck; a settle that does not win tells the journal nothing."""
    var fs = MemFs()
    var entry = _open(fs, _boot_a())
    var claimed = entry.claim(CellRun(UInt32(0), UInt32(1)))
    assert_equal(len(claimed), 1, "cells claimed")
    assert_true(entry.mark_bad(claimed[0]), "mark bad")
    assert_true(entry.settle(UInt32(0), Settle.EXPIRE_BAD), "expire bad")
    assert_equal(entry.journal.pending(), 0, "pending after expire")
    assert_true(entry.journal.to_recheck().is_empty(), "to recheck after expire")
    # A settle that does not win tells the journal nothing.
    assert_false(entry.settle(UInt32(0), Settle.RECHECK_OK), "settle that cannot win")
    assert_equal(entry.journal.pending(), 0, "pending after the losing settle")


def test_a_same_boot_restart_of_an_entry_closed_cleanly_writes_nothing_but_a_directory_sync() raises:
    """A same-boot open of a cleanly closed entry does not fold, mutates the
    file system once with one directory sync, and restores all four cells
    present."""
    var fs = MemFs()
    var entry = _written(fs, _boot_a())
    _ = entry.commit_batch()
    entry.close()
    var crashed = fs.crash(Crash.PROCESS)
    var again = _open(crashed, _boot_a())
    assert_false(again.opened.folded, "no fold")
    # It writes no file; it syncs the directory once, so the journal's name is
    # durable before a record is appended to it.
    assert_equal(crashed.mutations(), UInt64(1), "mutations")
    assert_equal(
        crashed.count(Op.SYNC_DIR, Optional[EntryFile](None)),
        UInt64(1),
        "directory syncs",
    )
    assert_equal(again.opened.count(CellState.PRESENT), UInt32(4), "present cells")


def test_distrusted_cells_come_back_recheck_after_a_fold() raises:
    """Of the cells given, only those committed in this boot are distrusted
    and returned; after a fold and a crash they come back recheck, the cell
    not given present, the cell never committed absent."""
    var fs = MemFs()
    var e = _open(fs, _boot_a())
    _publish(e, List[Int](0, 1, 2), 1)
    _ = e.commit_batch()
    _publish(e, List[Int](3), 1)
    var distrusted = e.journal.distrust(
        List[UInt32](UInt32(1), UInt32(2), UInt32(3), UInt32(CELLS + 1))
    )
    assert_equal(len(distrusted), 2, "number of cells distrusted")
    assert_equal(distrusted[0], UInt32(1), "first cell distrusted")
    assert_equal(distrusted[1], UInt32(2), "second cell distrusted")
    e.close()

    var again = _open(fs.crash(Crash.PROCESS), _boot_a())
    var want = List[CellState](
        CellState.PRESENT, CellState.RECHECK, CellState.RECHECK, CellState.ABSENT
    )
    _assert_states(again.opened.states(), want, "restored after the distrust")


def test_a_retired_journal_writes_nothing_and_keeps_what_it_committed_before() raises:
    """Once retired, a commit of a published cell reports nothing done, a
    punch of a committed cell and a fold write nothing, and the journal and
    snapshot are as they were at the retirement; a replay restores the cell
    committed before it present and the one published after it absent."""
    var fs = MemFs()
    var e = _open(fs, _boot_a())
    _publish(e, List[Int](0, 2), 1)
    _ = e.commit_batch()
    e.journal.retire()
    var journal_then = fs.current(EntryFile.JOURNAL)
    var snapshot_then = fs.current(EntryFile.SNAPSHOT)

    _publish(e, List[Int](1), 1)
    var report = e.commit_batch()
    assert_equal(report.data_syncs, UInt32(0), "retired commit data syncs")
    assert_equal(report.cells_durable, UInt32(0), "retired commit cells durable")
    assert_equal(report.records, UInt32(0), "retired commit records")
    _evict(e, List[CellRun](CellRun(UInt32(2), UInt32(1))))
    e.close()
    _assert_opt_bytes(fs.current(EntryFile.JOURNAL), journal_then, "journal after the retirement")
    _assert_opt_bytes(fs.current(EntryFile.SNAPSHOT), snapshot_then, "snapshot after the retirement")

    var again = _open(fs.crash(Crash.PROCESS), _boot_a())
    _assert_cell(again, 0, CellState.PRESENT, "committed before the retirement")
    _assert_cell(again, 1, CellState.ABSENT, "published after the retirement")
    _assert_cell(again, 2, CellState.PRESENT, "evicted after the retirement")


def test_a_punch_of_a_retired_journal_reports_nothing_done() raises:
    """A retired journal reports a punch as nothing done: no record, no sync,
    no byte released."""
    var fs = MemFs()
    var e = _open(fs, _boot_a())
    _publish(e, List[Int](0), 1)
    _ = e.commit_batch()
    e.journal.retire()
    assert_true(e.evict_cell_cas(UInt32(0), Transition.BEGIN_EVICT), "begin evict 0")
    var report = e.punch(List[CellRun](CellRun(UInt32(0), UInt32(1))))
    assert_equal(report.records, UInt32(0), "punch records")
    assert_equal(report.journal_syncs, UInt32(0), "punch journal syncs")
    assert_equal(report.bytes_punched, UInt64(0), "punch bytes released")


def main() raises:
    test_a_process_crash_in_the_same_boot_restores_committed_cells_present_and_durable()
    test_a_restart_in_another_boot_or_with_no_boot_id_restores_every_cell_recheck_unservable()
    test_a_corrupted_cell_fails_its_recheck_is_fetched_again_and_the_good_ones_become_present()
    test_a_fold_in_the_new_boot_keeps_unverified_cells_recheck()
    test_a_failed_recheck_is_not_rechecked_again_after_a_restart()
    test_a_failed_recheck_is_dropped_by_the_next_commit_too()
    test_expiring_a_bad_cell_changes_nothing_the_journal_holds()
    test_a_same_boot_restart_of_an_entry_closed_cleanly_writes_nothing_but_a_directory_sync()
    test_distrusted_cells_come_back_recheck_after_a_fold()
    test_a_retired_journal_writes_nothing_and_keeps_what_it_committed_before()
    test_a_punch_of_a_retired_journal_reports_nothing_done()
    print("test_boot_recheck: PASS")
