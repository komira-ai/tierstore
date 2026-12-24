# =============================================================================
# test_journal_failures.mojo: I/O failures of the entry journal.
#
# Ports the second half of crates/tierstore-journal/tests/journal.rs. A write,
# sync, rename or truncate of a fold that fails, an open that cannot read or
# sync, a commit whose journal append fails: each fails the call that met it
# with the step named, and a failed journal refuses every later call until the
# entry is opened again. What reached the disk before the failure still
# restores exactly what it should: a committed cell is rechecked, a cell whose
# record never reached the disk is absent, a punched cell stays absent. A fold
# that fails after a commit or a punch is done fails the journal, not the call
# that finished its own work.
#
# Catches: a failed I/O that a later call ignores; a failure reported as
# another step; a journal that goes on appending after a failed fold; a cell
# trusted whose journal record never reached the disk; a punched cell restored
# after a failed fold; a commit or punch reported failed when its own work was
# durable; a first fold that does not name the journal durably; a journal left
# by a kill before its name was synced that takes records without a directory
# sync; an open that cannot read its files, punch a discarded data file or sync
# its directory reported as anything but the error; a pack too large for its
# cell count opened; a journal header of another boot trusted for its records;
# a cell already durable committed (and synced) twice; a recheck failure that
# stays in the snapshot's present set.
# =============================================================================

from std.testing import assert_equal, assert_true, assert_false

from tierstore_cache import (
    BootId,
    CellRun,
    CellState,
    Crash,
    EntryFile,
    EntryJournal,
    FOLD_EVERY,
    FsEntry,
    JournalHeader,
    Keep,
    MemFs,
    Op,
    PackId,
    PackRoot,
    Settle,
    Snapshot,
    Transition,
    Trust,
)

comptime MIB = 1 << 20
comptime SIZE = UInt64(3 * MIB + 1000)
comptime CELLS = 4
comptime KEY = "packs/0123/abcd.pack"
comptime FAILED_JOURNAL = "EntryError: pack `packs/0123/abcd.pack`: journal: an earlier I/O error left the journal unusable; reopen the entry"


def _pack() raises -> PackId:
    return PackId(String(KEY), PackRoot.digest(List[UInt8](length=32, fill=UInt8(7))))


def _boot_a() -> Optional[BootId]:
    return Optional[BootId](BootId.filled(UInt8(0xA1)))


def _boot_b() -> Optional[BootId]:
    return Optional[BootId](BootId.filled(UInt8(0xB2)))


def _some(file: EntryFile) -> Optional[EntryFile]:
    return Optional[EntryFile](file)


def _any_file() -> Optional[EntryFile]:
    return Optional[EntryFile]()


def _open(fs: MemFs, boot: Optional[BootId]) raises -> FsEntry:
    return FsEntry.open(fs, _pack(), SIZE, boot)


def _open_error(fs: MemFs, boot: Optional[BootId]) raises -> String:
    """The text of the error an open of the tests' entry on `fs` ends in,
    empty when it opens."""
    try:
        var e = FsEntry.open(fs, _pack(), SIZE, boot)
        _ = e^
    except err:
        return String(err)
    return String("")


def _cell_len(cell: UInt32) -> Int:
    var start = Int(cell) * MIB
    return min(start + MIB, Int(SIZE)) - start


def _cell_bytes(cell: UInt32, residency: UInt32) -> List[UInt8]:
    """The bytes of residency `residency` of `cell`: different for every cell
    and residency, never all zeros."""
    var out = List[UInt8](length=_cell_len(cell), fill=UInt8(0))
    for i in range(len(out)):
        out[i] = UInt8((Int(cell) * 31 + Int(residency) * 7 + i % 251 + 1) & 0xFF)
    return out^


def _publish(mut entry: FsEntry, cells: List[UInt32], residency: UInt32) raises:
    """Claims and publishes residency `residency` of each of `cells`."""
    for c in cells:
        var won = entry.claim(CellRun(c, UInt32(1)))
        for cell in won:
            entry.publish(cell, _cell_bytes(c, residency))


def _publish_one(mut entry: FsEntry, cell: UInt32, residency: UInt32) raises:
    var cells = List[UInt32]()
    cells.append(cell)
    _publish(entry, cells, residency)


def _evict_cell(mut entry: FsEntry, cell: UInt32) raises:
    """Evicts one cell: begin, the journaled punch, finish."""
    assert_true(entry.evict_cell_cas(cell, Transition.BEGIN_EVICT), String("begin evict ", cell))
    var runs = List[CellRun]()
    runs.append(CellRun(cell, UInt32(1)))
    _ = entry.punch(runs)
    assert_true(entry.evict_cell_cas(cell, Transition.FINISH_EVICT), String("finish evict ", cell))


def _closed() raises -> MemFs:
    """An entry with cells 0 and 1 committed in boot A, closed (folded), as
    its file system after a process restart."""
    var fs = MemFs()
    var e = _open(fs, _boot_a())
    _publish_one(e, UInt32(0), UInt32(1))
    _publish_one(e, UInt32(1), UInt32(1))
    _ = e.commit_batch()
    e.close()
    return fs.crash(Crash.PROCESS)


def _snapshot_of(fs: MemFs) raises -> Snapshot:
    var cur = fs.current(EntryFile.SNAPSHOT)
    assert_true(Bool(cur), "the snapshot file exists")
    var bytes = cur.value().copy()
    return Snapshot.decode(Span(bytes))


def _io_error(step: String, op: Op, kind: String) -> String:
    """The text of a journal error of `step` whose source is the injected
    failure of `op`."""
    return String("EntryError: pack `", KEY, "`: ", step, ": MemFs: injected ", String(op), " failure: ", kind)


def _commit_error(mut e: FsEntry) raises -> String:
    """The text of the error a commit ends in, empty when it succeeds."""
    try:
        _ = e.commit_batch()
    except err:
        return String(err)
    return String("")


def _close_error(mut e: FsEntry) raises -> String:
    """The text of the error a close ends in, empty when it succeeds."""
    try:
        e.close()
    except err:
        return String(err)
    return String("")


def _assert_state(got: List[CellState], cell: Int, want: CellState, what: String) raises:
    assert_true(len(got) > cell, String(what, ": ", len(got), " cells restored, no cell ", cell))
    assert_true(
        got[cell] == want,
        String(what, ": cell ", cell, " is ", String(got[cell]), ", want ", String(want)),
    )


def _assert_members(got: List[UInt32], want: List[UInt32], what: String) raises:
    assert_equal(len(got), len(want), String(what, ": member count"))
    for i in range(len(want)):
        assert_equal(got[i], want[i], String(what, ": member ", i))


def _fold_failure(op: Op, file: Optional[EntryFile], step: String) raises:
    """A close whose fold fails at `op` on `file` fails with `step`, fails the
    journal, and leaves the committed cell to be rechecked after a power loss."""
    var fs = MemFs()
    var e = _open(fs, _boot_a())
    _publish_one(e, UInt32(0), UInt32(1))
    _ = e.commit_batch()
    fs.fail(op, file, UInt64(0), String("Other"))
    assert_equal(_close_error(e), _io_error(step, op, String("Other")), String(step, ": the close's error"))
    assert_true(e.journal.failed(), String(step, ": the journal is failed"))
    assert_equal(_commit_error(e), String(FAILED_JOURNAL), String(step, ": a commit after the failure"))
    assert_equal(_close_error(e), String(FAILED_JOURNAL), String(step, ": a close after the failure"))
    # What reached the disk still restores the committed cell.
    var lost = fs.crash(Crash.power(Keep.NOTHING))
    var again = _open(lost, _boot_b())
    _assert_state(again.opened.states(), 0, CellState.RECHECK, step)


def test_a_failure_at_any_write_of_a_fold_fails_the_journal_until_it_is_reopened() raises:
    """The fold of a close is eight steps: snapshot temp truncate, write, sync,
    rename, directory sync, journal truncate, header write, sync. A failure at
    each fails the close naming that step, fails the journal for every later
    call, and a power loss then restores the committed cell as rechecked."""
    _fold_failure(Op.SET_LEN, _some(EntryFile.SNAPSHOT_TEMP), String("truncate the snapshot temp"))
    _fold_failure(Op.WRITE_AT, _some(EntryFile.SNAPSHOT_TEMP), String("write the snapshot temp"))
    _fold_failure(Op.SYNC_DATA, _some(EntryFile.SNAPSHOT_TEMP), String("fdatasync the snapshot temp"))
    _fold_failure(Op.REPLACE_SNAPSHOT, _any_file(), String("rename the snapshot"))
    _fold_failure(Op.SYNC_DIR, _any_file(), String("fsync the entry directory"))
    _fold_failure(Op.SET_LEN, _some(EntryFile.JOURNAL), String("truncate the journal"))
    _fold_failure(Op.WRITE_AT, _some(EntryFile.JOURNAL), String("write the journal header"))
    _fold_failure(Op.SYNC_DATA, _some(EntryFile.JOURNAL), String("fdatasync the journal"))


def test_the_first_fold_names_the_journal_durably_and_a_failure_there_fails_the_open() raises:
    """A new entry's open makes the data file's length and syncs the directory,
    then folds (eight steps) and syncs the directory again for the journal's new
    name. A failure of that last sync fails the open naming the directory sync,
    and a successful open syncs the directory three times and holds a durable
    journal."""
    var failing = MemFs()
    failing.fail(Op.SYNC_DIR, _any_file(), UInt64(2), String("Other"))
    assert_equal(
        _open_error(failing, _boot_a()),
        _io_error(String("fsync the entry directory"), Op.SYNC_DIR, String("Other")),
        "the third directory sync",
    )
    var fs = MemFs()
    var e = _open(fs, _boot_a())
    assert_equal(fs.count(Op.SYNC_DIR, _any_file()), UInt64(3), "directory syncs of a new entry")
    assert_true(Bool(fs.durable(EntryFile.JOURNAL)), "the journal is durable after the open")
    _ = e^


def test_an_open_that_cannot_read_its_files_or_punch_a_discard_fails() raises:
    """An open whose read of the snapshot or of the journal fails, or whose
    punch of the data file of a discarded snapshot fails, ends in the error
    naming that step."""
    var snapshot_fs = _closed()
    snapshot_fs.fail(Op.READ, _some(EntryFile.SNAPSHOT), UInt64(0), String("PermissionDenied"))
    assert_equal(
        _open_error(snapshot_fs, _boot_a()),
        _io_error(String("read the snapshot"), Op.READ, String("PermissionDenied")),
        "the snapshot read",
    )
    var journal_fs = _closed()
    journal_fs.fail(Op.READ, _some(EntryFile.JOURNAL), UInt64(0), String("PermissionDenied"))
    assert_equal(
        _open_error(journal_fs, _boot_a()),
        _io_error(String("read the journal"), Op.READ, String("PermissionDenied")),
        "the journal read",
    )
    var punch_fs = _closed()
    punch_fs.corrupt(EntryFile.SNAPSHOT, UInt64(0), UInt8(0xFF))
    punch_fs.fail(Op.PUNCH_DATA, _any_file(), UInt64(0), String("Other"))
    assert_equal(
        _open_error(punch_fs, _boot_a()),
        _io_error(String("punch the discarded data file"), Op.PUNCH_DATA, String("Other")),
        "the discard's punch",
    )


def test_an_open_of_a_pack_too_large_for_u32_cells_is_refused() raises:
    """A pack of more than u32::MAX cells is refused with an error naming its
    size, whatever the file system."""
    var size = (UInt64(0xFFFFFFFF) + 1) << 20
    var text = String("")
    try:
        var j = EntryJournal[MemFs].open(MemFs(), _pack(), size, _boot_a())
        _ = j^
    except err:
        text = String(err)
    assert_equal(
        text,
        String("EntryError: pack `", KEY, "`: a pack of ", size, " bytes is too large"),
        "the open of a pack of 2^32 cells",
    )


def _append_failure(op: Op) raises:
    """A commit whose append to the journal fails at `op` fails, fails the
    journal, and its cell is absent after a power loss."""
    var fs = MemFs()
    var e = _open(fs, _boot_a())
    _publish_one(e, UInt32(0), UInt32(1))
    fs.fail(op, _some(EntryFile.JOURNAL), UInt64(0), String("Other"))
    var text = _commit_error(e)
    assert_true(text.startswith(String("EntryError: pack `", KEY, "`: ")), String(String(op), ": the commit's error: ", text))
    assert_true(len(text) > 0, String(String(op), ": the commit failed"))
    assert_true(e.journal.failed(), String(String(op), ": the journal is failed"))
    # The durable bit was set (the data was synced) but no restart trusts the
    # cell unless the record reached the disk.
    var again = _open(fs.crash(Crash.power(Keep.NOTHING)), _boot_b())
    _assert_state(again.opened.states(), 0, CellState.ABSENT, String(op))


def test_a_failed_journal_append_of_a_commit_fails_the_journal() raises:
    """A failed write, and a failed sync, of the journal during a commit each
    fail the commit and the journal, and no cell whose record did not reach the
    disk is trusted by the next boot."""
    _append_failure(Op.WRITE_AT)
    _append_failure(Op.SYNC_DATA)


def test_a_fold_drops_the_cells_whose_recheck_failed_and_keeps_pending_ones_pending() raises:
    """After a power loss that keeps nothing, a cell whose recheck failed is
    left out of the folded snapshot, one still to recheck stays in its recheck
    set, a cell published since stays pending (in no set), and the fold's last
    use is recorded."""
    var fs = _closed()
    var lost = fs.crash(Crash.power(Keep.NOTHING))
    var e = _open(lost, _boot_b())
    assert_true(e.settle(UInt32(0), Settle.RECHECK_FAILED), "settling cell 0 as failed")
    _publish_one(e, UInt32(2), UInt32(1))
    e.journal.fold(UInt64(77))
    assert_equal(e.journal.pending(), 1, "pending records after the fold")
    var snap = _snapshot_of(e.fs())
    _assert_members(snap.recheck.members(), List[UInt32](UInt32(1)), "the recheck set")
    assert_equal(snap.last_use, UInt64(77), "the snapshot's last use")
    assert_true(snap.present.is_empty(), "the present set is empty")


def test_a_journal_header_of_another_boot_than_its_snapshot_is_folded_into_this_boot() raises:
    """A journal whose header names another boot than its snapshot's has no
    record replayed as of this boot: the open folds, trusts the cells of the
    snapshot as of the same boot, and writes a header of the next epoch in this
    boot."""
    var fs = _closed()
    var epoch = _snapshot_of(fs).epoch
    fs.write_at(EntryFile.JOURNAL, UInt64(0), JournalHeader(epoch, _boot_b()).encode())
    var e = _open(fs, _boot_a())
    assert_true(e.opened.folded, "the open folded")
    assert_true(e.opened.trust == Trust.SAME_BOOT, "no record of the other boot was replayed")
    var states = e.opened.states()
    _assert_state(states, 0, CellState.PRESENT, "after the fold")
    _assert_state(states, 1, CellState.PRESENT, "after the fold")
    var cur = e.fs().current(EntryFile.JOURNAL)
    assert_true(Bool(cur), "the journal file exists")
    var bytes = cur.value().copy()
    var header = JournalHeader.decode(Span(bytes))
    assert_true(header == JournalHeader(epoch + 1, _boot_a()), "the journal's header is the next epoch in this boot")


def test_a_cell_already_durable_is_not_committed_again() raises:
    """A second notice of the same residency to the journal commits nothing:
    the report is empty and the data file was synced once."""
    var fs = MemFs()
    var e = _open(fs, _boot_a())
    _publish_one(e, UInt32(0), UInt32(1))
    _ = e.commit_batch()
    e.journal.published(UInt32(0))
    var report = e.commit_batch()
    assert_equal(report.data_syncs, UInt32(0), "data syncs of the second commit")
    assert_equal(report.cells_durable, UInt32(0), "cells made durable by the second commit")
    assert_equal(report.records, UInt32(0), "records of the second commit")
    assert_equal(fs.count(Op.SYNC_DATA, _some(EntryFile.DATA)), UInt64(1), "syncs of the data file")


def _one_record_before_a_fold(fs: MemFs) raises -> FsEntry:
    """An entry on `fs` whose journal has 63 records since its last fold (cell
    0 committed and punched in turn), with cell 0 committed."""
    var e = _open(fs, _boot_a())
    var residency = UInt32(1)
    for _ in range((Int(FOLD_EVERY) - 1) // 2):
        _publish_one(e, UInt32(0), residency)
        _ = e.commit_batch()
        _evict_cell(e, UInt32(0))
        residency += 1
    _publish_one(e, UInt32(0), residency)
    _ = e.commit_batch()
    assert_equal(e.journal.epoch(), UInt64(0), "no fold before the 64th record")
    return e^


def test_a_fold_that_fails_after_a_punch_or_a_commit_is_done_fails_the_journal_not_the_call() raises:
    """A punch (or a commit) that is the 64th record of its journal and whose
    fold then fails reports its own durable work, fails the journal for the
    next call, and a restart keeps the effect: the punched cell is absent, the
    committed cell is present."""
    var fs = MemFs()
    var e = _one_record_before_a_fold(fs)
    assert_true(e.evict_cell_cas(UInt32(0), Transition.BEGIN_EVICT), "begin evict of cell 0")
    fs.fail(Op.SET_LEN, _some(EntryFile.SNAPSHOT_TEMP), UInt64(0), String("Other"))
    var runs = List[CellRun]()
    runs.append(CellRun(UInt32(0), UInt32(1)))
    var report = e.punch(runs)
    assert_equal(report.records, UInt32(1), "records of the punch")
    assert_true(e.journal.failed(), "the next call reports the fold's failure")
    assert_equal(_commit_error(e), String(FAILED_JOURNAL), "a commit after the failed fold")
    # The punch is durable: the cell is not restored.
    var again = _open(fs.crash(Crash.PROCESS), _boot_a())
    _assert_state(again.opened.states(), 0, CellState.ABSENT, "after the punch's failed fold")

    # The 64th record comes from a commit instead.
    var fs2 = MemFs()
    var e2 = _one_record_before_a_fold(fs2)
    _publish_one(e2, UInt32(2), UInt32(1))
    fs2.fail(Op.SET_LEN, _some(EntryFile.SNAPSHOT_TEMP), UInt64(0), String("Other"))
    var report2 = e2.commit_batch()
    assert_equal(report2.cells_durable, UInt32(1), "cells made durable by the commit")
    assert_equal(report2.records, UInt32(1), "records of the commit")
    assert_true(e2.journal.failed(), "the journal is failed after the commit's fold")
    assert_equal(_close_error(e2), String(FAILED_JOURNAL), "a close after the failed fold")
    var again2 = _open(fs2.crash(Crash.PROCESS), _boot_a())
    _assert_state(again2.opened.states(), 2, CellState.PRESENT, "the commit is durable")


def test_a_journal_left_by_a_kill_before_its_name_was_synced_is_named_before_records_follow() raises:
    """A new entry's open is the data file's length, a directory sync, the
    fold's eight steps and the directory sync of the journal's new name. A
    process killed before that last sync leaves a journal that a restart in the
    same boot finds clean (no fold) but still syncs the directory for, before a
    record goes into it: a power loss afterwards keeps the name and the record."""
    var fs = MemFs()
    fs.die_after(UInt64(10))
    assert_true(len(_open_error(fs, _boot_a())) > 0, "the open of the killed process fails")
    var restarted = fs.crash(Crash.PROCESS)
    var e = _open(restarted, _boot_a())
    assert_false(e.opened.folded, "a clean journal of the same boot is not folded")
    _publish_one(e, UInt32(1), UInt32(1))
    _ = e.commit_batch()
    var again = _open(restarted.crash(Crash.power(Keep.NOTHING)), _boot_b())
    _assert_state(again.opened.states(), 1, CellState.RECHECK, "after a power loss")


def test_a_clean_open_that_cannot_sync_its_directory_fails() raises:
    """An open of a clean entry (nothing to fold) whose directory sync fails
    ends in the error naming the directory sync."""
    var fs = _closed()
    fs.fail(Op.SYNC_DIR, _any_file(), UInt64(0), String("Other"))
    assert_equal(
        _open_error(fs, _boot_a()),
        _io_error(String("fsync the entry directory"), Op.SYNC_DIR, String("Other")),
        "the clean open's directory sync",
    )


def main() raises:
    test_a_failure_at_any_write_of_a_fold_fails_the_journal_until_it_is_reopened()
    test_the_first_fold_names_the_journal_durably_and_a_failure_there_fails_the_open()
    test_an_open_that_cannot_read_its_files_or_punch_a_discard_fails()
    test_an_open_of_a_pack_too_large_for_u32_cells_is_refused()
    test_a_failed_journal_append_of_a_commit_fails_the_journal()
    test_a_fold_drops_the_cells_whose_recheck_failed_and_keeps_pending_ones_pending()
    test_a_journal_header_of_another_boot_than_its_snapshot_is_folded_into_this_boot()
    test_a_cell_already_durable_is_not_committed_again()
    test_a_fold_that_fails_after_a_punch_or_a_commit_is_done_fails_the_journal_not_the_call()
    test_a_journal_left_by_a_kill_before_its_name_was_synced_is_named_before_records_follow()
    test_a_clean_open_that_cannot_sync_its_directory_fails()
    print("test_journal_failures: PASS")
