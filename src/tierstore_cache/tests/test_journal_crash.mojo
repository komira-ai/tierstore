# =============================================================================
# test_journal_crash.mojo: crash ordering of an entry's journal.
#
# Ports crates/tierstore-journal/tests/crash_ordering.rs (and the helpers of
# tests/support/mod.rs).
#
# A scripted workload (publish, commit, publish, evict with a batched punch,
# commit, publish again into a punched cell, commit, close) runs on a MemFs
# and is killed at every mutating file operation in turn. The file system each
# kill leaves is restarted after a process crash (same boot) and after a power
# loss (another boot) that keeps none, all, or a seeded choice of the writes
# not yet synced, torn writes included. After every restart:
#
# - no zeros or stale bytes are ever servable: every cell restored `present`
#   holds the bytes of its last residency, and they are durable;
# - no journal record without its data: every cell the journal restores
#   (present or recheck) whose commit was acknowledged reads its committed
#   bytes;
# - a power loss restores nothing servable: every restored cell is `recheck`;
# - acknowledged commits survive: a cell whose commit returned, and whose
#   eviction never started, is restored (`present` in the same boot,
#   `recheck` in another);
# - acknowledged punches stay punched: a cell whose punch returned is not
#   restored until it is published again;
# - no `durable` bit was set before the bytes were synced, and a second
#   restart restores the same cells as the first.
#
# Catches: a record appended before the data's fdatasync; a `durable` bit set
# before it; a punch done before its PUNCH record is synced; a replay that
# ignores PUNCH or applies records out of order; a fold that resets the
# journal before its snapshot's rename is durable; a stale journal tail
# replayed under a new epoch; a power-loss restart that trusts a cell.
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
comptime RESTARTS = 11


def _pack() raises -> PackId:
    return PackId("packs/0123/abcd.pack", PackRoot.digest(List[UInt8](length=32, fill=UInt8(7))))


def _boot_a() -> Optional[BootId]:
    return Optional[BootId](BootId.filled(UInt8(0xA1)))


def _boot_b() -> Optional[BootId]:
    return Optional[BootId](BootId.filled(UInt8(0xB2)))


def _boot_c() -> Optional[BootId]:
    return Optional[BootId](BootId.filled(UInt8(0xC3)))


def _cell_len(cell: Int) -> Int:
    if cell < 3:
        return MIB
    return 1000


def _cell_bytes(cell: Int, residency: Int) -> List[UInt8]:
    """The bytes of one residency of a cell: different for every cell and
    residency, never all zeros (a punched cell reads as zeros)."""
    var n = _cell_len(cell)
    var out = List[UInt8](length=n, fill=UInt8(0))
    for i in range(n):
        out[i] = UInt8((cell * 31 + residency * 7 + i % 251 + 1) & 0xFF)
    return out^


def _expected() -> List[List[UInt8]]:
    """The bytes of every (cell, residency) the workload writes, made once,
    indexed by `cell * 2 + residency - 1`."""
    var out = List[List[UInt8]]()
    for c in range(CELLS):
        for r in range(1, 3):
            out.append(_cell_bytes(c, r))
    return out^


def _restart_how(i: Int) -> Crash:
    """Restart 0 is a process crash; 1 and 2 are power losses keeping nothing
    and everything; 3 to 10 are power losses of seeds 0 to 7."""
    if i == 0:
        return Crash.PROCESS
    if i == 1:
        return Crash.power(Keep.NOTHING)
    if i == 2:
        return Crash.power(Keep.EVERYTHING)
    return Crash.power(Keep.seeded(UInt64(i - 3)))


def _restart_boot(i: Int) -> Optional[BootId]:
    if i == 0:
        return _boot_a()
    return _boot_b()


struct Acked(Movable):
    """What the workload knows was acknowledged when it was killed; each list
    is indexed by cell, -1 for none."""

    var committed: List[Int]
    """The residency committed, removed when an eviction of the cell starts."""
    var punched: List[Bool]
    """Cells whose punch returned and that were not published again since."""
    var published: List[Int]
    """The last residency published into each cell."""

    def __init__(out self):
        self.committed = List[Int](length=CELLS, fill=-1)
        self.punched = List[Bool](length=CELLS, fill=False)
        self.published = List[Int](length=CELLS, fill=-1)


def _state(entry: FsEntry, cell: Int) raises -> CellState:
    var s = entry.state(UInt32(cell))
    if not s:
        raise Error(String("cell ", cell, " has no state"))
    return s.value()


def _file(fs: MemFs, file: EntryFile) raises -> List[UInt8]:
    """The bytes a read of `file` sees; the file must exist."""
    var found = fs.current(file)
    if not found:
        raise Error(String("the ", file, " file does not exist"))
    return found.value().copy()


def _open(what: String, fs: MemFs, boot: Optional[BootId], step: String) raises -> FsEntry:
    """Opens the tests' entry on `fs` in `boot`; an error names `what` and
    `step`."""
    try:
        return FsEntry.open(fs, _pack(), SIZE, boot)
    except e:
        raise Error(String(what, ": ", step, ": ", String(e)))


def _publish(
    mut entry: FsEntry, cells: List[Int], residency: Int, expected: List[List[UInt8]]
) raises:
    """Claims and publishes one residency of each of `cells`, as a fill does
    after the bytes verified."""
    for c in cells:
        var claimed = entry.claim(CellRun(UInt32(c), UInt32(1)))
        for token in claimed:
            entry.publish(token, expected[c * 2 + residency - 1].copy())


def _evict(mut entry: FsEntry, run: CellRun) raises:
    """Evicts `run` as the evictor does once the readers are clear: present to
    evicting on every cell, the journaled punch, then evicting to absent."""
    var runs = List[CellRun]()
    runs.append(run)
    for c in range(Int(run.first), Int(run.end())):
        assert_true(entry.evict_cell_cas(UInt32(c), Transition.BEGIN_EVICT), String("begin evict ", c))
    _ = entry.punch(runs)
    for c in range(Int(run.first), Int(run.end())):
        assert_true(entry.evict_cell_cas(UInt32(c), Transition.FINISH_EVICT), String("finish evict ", c))


def _step_publish(
    mut entry: FsEntry,
    mut acked: Acked,
    cells: List[Int],
    residency: Int,
    expected: List[List[UInt8]],
) raises:
    for c in cells:
        acked.published[c] = residency
        acked.punched[c] = False
    _publish(entry, cells, residency, expected)


def _step_commit(mut entry: FsEntry, mut acked: Acked) raises:
    var pending = List[Int]()
    for c in range(CELLS):
        if _state(entry, c) == CellState.PRESENT:
            pending.append(c)
    _ = entry.commit_batch()
    for c in pending:
        acked.committed[c] = acked.published[c]


def _workload(fs: MemFs, mut acked: Acked, expected: List[List[UInt8]]) raises:
    var entry = FsEntry.open(fs, _pack(), SIZE, _boot_a())
    var first = List[Int]()
    first.append(0)
    first.append(1)
    first.append(2)
    _step_publish(entry, acked, first, 1, expected)
    _step_commit(entry, acked)
    var second = List[Int]()
    second.append(3)
    _step_publish(entry, acked, second, 1, expected)
    var run12 = CellRun(UInt32(1), UInt32(2))
    acked.committed[1] = -1
    acked.committed[2] = -1
    _evict(entry, run12)
    acked.punched[1] = True
    acked.punched[2] = True
    _step_commit(entry, acked)
    var third = List[Int]()
    third.append(1)
    _step_publish(entry, acked, third, 2, expected)
    _step_commit(entry, acked)
    entry.close()


def _ended_ok(fs: MemFs, mut acked: Acked, expected: List[List[UInt8]]) -> Bool:
    """Runs the workload; True when it ran to its end."""
    try:
        _workload(fs, acked, expected)
    except:
        return False
    return True


def _assert_range(data: List[UInt8], start: Int, want: List[UInt8], what: String) raises:
    assert_true(start + len(want) <= len(data), String(what, ": the data file is too short"))
    for i in range(len(want)):
        if data[start + i] != want[i]:
            assert_true(False, String(what, ": byte ", i, " is ", data[start + i], ", want ", want[i]))


def _assert_bytes(got: List[UInt8], want: List[UInt8], what: String) raises:
    assert_equal(len(got), len(want), String(what, ": length"))
    _assert_range(got, 0, want, what)


def _assert_states(got: List[CellState], want: List[CellState], what: String) raises:
    assert_equal(len(got), len(want), String(what, ": number of states"))
    for i in range(len(want)):
        assert_true(got[i] == want[i], String(what, ": cell ", i, " is ", String(got[i]), ", want ", String(want[i])))


def _check(
    what: String,
    trusted: Bool,
    crashed: MemFs,
    boot: Optional[BootId],
    acked: Acked,
    expected: List[List[UInt8]],
) raises:
    """Restarts `crashed` in `boot` and checks the invariants; `trusted` says
    the restart is in the boot that wrote the committed cells."""
    var entry = _open(what, crashed, boot, "open")
    var data = _file(crashed, EntryFile.DATA)
    for c in range(CELLS):
        var s = _state(entry, c)
        var start = c * MIB
        var len_c = _cell_len(c)
        if s == CellState.PRESENT:
            var r = acked.published[c]
            assert_true(r >= 1, String(what, ": cell ", c, " present but never published"))
            _assert_range(
                data, start, expected[c * 2 + r - 1], String(what, ": cell ", c, " present with wrong bytes")
            )
            assert_true(
                crashed.is_durable(EntryFile.DATA, UInt64(start), UInt64(len_c)),
                String(what, ": cell ", c, " present but its bytes are not durable"),
            )
        if acked.committed[c] >= 0:
            var want = CellState.PRESENT if trusted else CellState.RECHECK
            assert_true(
                s == want,
                String(what, ": acknowledged commit of cell ", c, " lost: is ", String(s), ", want ", String(want)),
            )
            _assert_range(
                data,
                start,
                expected[c * 2 + acked.committed[c] - 1],
                String(what, ": record of cell ", c, " without its data"),
            )
        if acked.punched[c]:
            assert_true(s == CellState.ABSENT, String(what, ": punched cell ", c, " restored as ", String(s)))
    if not trusted:
        assert_equal(
            entry.opened.count(CellState.PRESENT),
            UInt32(0),
            String(what, ": a power loss restored a servable cell"),
        )
    assert_equal(entry.early_durable(), UInt32(0), String(what, ": a durable bit before its bytes"))
    # A second restart, same boot, restores what the first did.
    var again = entry.fs().crash(Crash.PROCESS)
    var entry2 = _open(what, again, boot, "second open")
    _assert_states(entry2.opened.states(), entry.opened.states(), String(what, ": second restart differs"))


def test_a_kill_at_every_file_operation_never_restores_unsynced_or_punched_bytes() raises:
    """The workload killed after every one of its mutating file operations,
    and restarted by a process crash and by ten power losses, restores no
    unsynced bytes, loses no acknowledged commit and brings no punched cell
    back."""
    var expected = _expected()
    var full = MemFs()
    var full_acked = Acked()
    _workload(full, full_acked, expected)
    var total = full.mutations()
    assert_true(total > 30, String("the workload does ", total, " mutations"))
    assert_equal(
        full.count(Op.PUNCH_DATA, Optional[EntryFile](EntryFile.DATA)),
        UInt64(1),
        "the workload punches the data file once",
    )
    for kill in range(Int(total) + 1):
        var fs = MemFs()
        fs.die_after(UInt64(kill))
        var acked = Acked()
        var ok = _ended_ok(fs, acked, expected)
        assert_true(ok == (UInt64(kill) >= total), String("kill ", kill, ": the run ends early only when killed"))
        for i in range(RESTARTS):
            var how = _restart_how(i)
            var crashed = fs.crash(how)
            var what = String("killed after ", kill, " mutations, restarted after ", String(how))
            _check(what, i == 0, crashed, _restart_boot(i), acked, expected)


def test_a_kill_during_the_restart_after_a_power_loss_loses_no_acknowledged_commit() raises:
    """The restart in another boot folds (a new snapshot and journal). Killed at
    every one of its own mutations and crashed again, by a process crash
    (same boot) and by two power losses (a third boot), it still restores the
    committed cells, and only as `recheck`."""
    var expected = _expected()
    var full = MemFs()
    var full_acked = Acked()
    _workload(full, full_acked, expected)
    var total = Int(full.mutations())
    for kill in range(0, total + 1, 3):
        var fs = MemFs()
        fs.die_after(UInt64(kill))
        var acked = Acked()
        _ = _ended_ok(fs, acked, expected)
        var lost = fs.crash(Crash.power(Keep.NOTHING))
        var measured = lost.crash(Crash.PROCESS)
        _ = FsEntry.open(measured, _pack(), SIZE, _boot_b())
        for k in range(Int(measured.mutations())):
            var again = lost.crash(Crash.PROCESS)
            again.die_after(UInt64(k))
            var failed = False
            try:
                _ = FsEntry.open(again, _pack(), SIZE, _boot_b())
            except:
                failed = True
            assert_true(failed, String("kill ", kill, ", restart killed at ", k, ": the restart survived"))
            for j in range(3):
                var how = Crash.PROCESS
                var boot = _boot_b()
                if j == 1:
                    how = Crash.power(Keep.NOTHING)
                    boot = _boot_c()
                elif j == 2:
                    how = Crash.power(Keep.EVERYTHING)
                    boot = _boot_c()
                var what = String(
                    "killed after ", kill, ", restart killed after ", k, ", then ", String(how)
                )
                _check(what, False, again.crash(how), boot, acked, expected)


def test_a_crash_between_pwrite_and_the_journal_append_leaves_the_cell_absent() raises:
    """A cell whose bytes were written and published but whose commit never
    ran is absent after every kind of restart, with no journal record."""
    var expected = _expected()
    var fs = MemFs()
    var entry = FsEntry.open(fs, _pack(), SIZE, _boot_a())
    var cells = List[Int]()
    cells.append(0)
    _publish(entry, cells, 1, expected)
    assert_true(_state(entry, 0) == CellState.PRESENT, "cell 0 is present after its publish")
    for i in range(RESTARTS):
        var how = _restart_how(i)
        var crashed = fs.crash(how)
        var after = FsEntry.open(crashed, _pack(), SIZE, _restart_boot(i))
        assert_true(_state(after, 0) == CellState.ABSENT, String("cell 0 after ", String(how), " is not absent"))
        assert_equal(after.opened.records, UInt32(0), String("records after ", String(how)))


def test_no_add_record_is_written_before_the_data_file_is_synced() raises:
    """A failed fdatasync of the data file leaves the journal byte for byte as
    it was and sets no durable bit, and a restart finds both cells absent."""
    var expected = _expected()
    var fs = MemFs()
    var entry = FsEntry.open(fs, _pack(), SIZE, _boot_a())
    var cells = List[Int]()
    cells.append(0)
    cells.append(1)
    _publish(entry, cells, 1, expected)
    var journal_before = _file(fs, EntryFile.JOURNAL)
    fs.fail(Op.SYNC_DATA, Optional[EntryFile](EntryFile.DATA), UInt64(0), "other")
    var failed = False
    try:
        _ = entry.commit_batch()
    except:
        failed = True
    assert_true(failed, "the commit survived a failed data fdatasync")
    _assert_bytes(_file(fs, EntryFile.JOURNAL), journal_before, "journal after the failed commit")
    for c in range(2):
        var byte = entry.load(UInt32(c))
        assert_true(Bool(byte), String("cell ", c, " has no byte"))
        assert_false(byte.value().durable(), String("cell ", c, " is durable before its bytes were synced"))
    var after = FsEntry.open(fs.crash(Crash.PROCESS), _pack(), SIZE, _boot_a())
    assert_true(_state(after, 0) == CellState.ABSENT, "cell 0 absent after the failed commit")
    assert_true(_state(after, 1) == CellState.ABSENT, "cell 1 absent after the failed commit")


def main() raises:
    test_a_kill_at_every_file_operation_never_restores_unsynced_or_punched_bytes()
    test_a_kill_during_the_restart_after_a_power_loss_loses_no_acknowledged_commit()
    test_a_crash_between_pwrite_and_the_journal_append_leaves_the_cell_absent()
    test_no_add_record_is_written_before_the_data_file_is_synced()
    print("test_journal_crash: PASS")
