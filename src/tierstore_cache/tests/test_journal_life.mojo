# =============================================================================
# test_journal_life.mojo: the journal's life.
#
# Ports crates/tierstore-journal/tests/journal.rs (its open, fold, byte count,
# torn tail, stale journal, missing header, discard and fold-every-64 tests,
# with the helpers of tests/support/mod.rs). An entry is opened (new, clean,
# replayed, discarded), folded, and made to fail at each write of a fold, on
# the crash-modelling file system. The entry of every test is a pack of four
# cells, the last one short.
#
# Catches: a torn journal tail that later appends would follow (and a replay
# then stop before them); a stale journal tail replayed after a fold; a
# snapshot of another pack, a corrupt one, one behind its journal, a record of
# an unknown kind or out of the pack, trusted instead of discarded; a discard
# that leaves the data file's blocks allocated or reuses an epoch; a fold that
# is not every 64 records; a failed I/O that a later call ignores; an open that
# cannot read its files reported as anything but the error.
# =============================================================================

from std.testing import assert_equal, assert_true, assert_false

from tierstore_cache import (
    BootId,
    CellRun,
    CellState,
    Crash,
    DiscardReason,
    EntryFile,
    EntryJournal,
    FsEntry,
    HEADER_LEN,
    JournalHeader,
    Keep,
    MemFs,
    Op,
    PackId,
    PackRoot,
    RECORD_LEN,
    Record,
    RecordKind,
    Settle,
    Snapshot,
    Transition,
    Trust,
    FOLD_EVERY,
)

comptime MIB = 1 << 20
comptime CELLS = 4
comptime KEY = "packs/0123/abcd.pack"


# ---------------------------------------------------------------------------
# Helpers (the support module of the Rust tests).
# ---------------------------------------------------------------------------


def _size() -> UInt64:
    """The pack's size: three whole cells and a last one of 1000 bytes."""
    return UInt64(3 * MIB + 1000)


def _boot_a() -> BootId:
    return BootId.filled(UInt8(0xA1))


def _boot_b() -> BootId:
    return BootId.filled(UInt8(0xB2))


def _some(boot: BootId) -> Optional[BootId]:
    return Optional[BootId](boot)


def _pack() raises -> PackId:
    return PackId(String(KEY), PackRoot.digest(List[UInt8](length=32, fill=UInt8(7))))


def _cell_len(cell: Int) -> Int:
    var start = cell * MIB
    var end = start + MIB
    if end > Int(_size()):
        end = Int(_size())
    return end - start


def _cell_bytes(cell: Int, residency: Int) -> List[UInt8]:
    """Bytes different for every cell and residency, never all zeros."""
    var out = List[UInt8](length=_cell_len(cell), fill=UInt8(0))
    for i in range(len(out)):
        out[i] = UInt8((cell * 31 + residency * 7 + i % 251 + 1) & 0xFF)
    return out^


def _open(fs: MemFs, boot: Optional[BootId]) raises -> FsEntry:
    return FsEntry.open(fs, _pack(), _size(), boot)


def _publish(mut e: FsEntry, cells: List[UInt32], residency: Int) raises:
    """Claims and publishes residency `residency` of each of `cells`."""
    for i in range(len(cells)):
        var c = cells[i]
        var claimed = e.claim(CellRun(c, UInt32(1)))
        for j in range(len(claimed)):
            e.publish(claimed[j], _cell_bytes(Int(c), residency))


def _evict(mut e: FsEntry, runs: List[CellRun]) raises:
    """Evicts `runs`: present to evicting, the journaled punch, evicting to absent."""
    for i in range(len(runs)):
        for k in range(Int(runs[i].count)):
            var c = runs[i].first + UInt32(k)
            assert_true(e.evict_cell_cas(c, Transition.BEGIN_EVICT), String("begin evict ", c))
    _ = e.punch(runs.copy())
    for i in range(len(runs)):
        for k in range(Int(runs[i].count)):
            var c = runs[i].first + UInt32(k)
            assert_true(e.evict_cell_cas(c, Transition.FINISH_EVICT), String("finish evict ", c))


def _cells(*values: Int) -> List[UInt32]:
    var out = List[UInt32]()
    for i in range(len(values)):
        out.append(UInt32(values[i]))
    return out^


def _run(first: Int, count: Int) -> CellRun:
    return CellRun(UInt32(first), UInt32(count))


def _assert_states(got: List[CellState], want: List[CellState], what: String) raises:
    """Compares the first `len(want)` states of `got` with `want`."""
    assert_true(len(got) >= len(want), String(what, ": too few states, ", len(got)))
    for i in range(len(want)):
        assert_equal(String(got[i]), String(want[i]), String(what, ": cell ", i))


def _assert_bytes(got: List[UInt8], want: List[UInt8], what: String) raises:
    assert_equal(len(got), len(want), String(what, ": length"))
    for i in range(len(want)):
        assert_equal(got[i], want[i], String(what, ": byte ", i))


def _assert_cells(got: List[UInt32], want: List[UInt32], what: String) raises:
    assert_equal(len(got), len(want), String(what, ": length"))
    for i in range(len(want)):
        assert_equal(got[i], want[i], String(what, ": cell ", i))


def _has(bytes: Optional[List[UInt8]]) -> Bool:
    if bytes:
        return True
    return False


def _boot_is(got: Optional[BootId], want: BootId) -> Bool:
    if got:
        return got.value() == want
    return False


def _file(fs: MemFs, file: EntryFile) raises -> List[UInt8]:
    """The current bytes of `file`, which must exist."""
    var bytes = fs.current(file)
    assert_true(_has(bytes), String("the ", file, " file is missing"))
    return bytes.value().copy()


def _snapshot_of(fs: MemFs) raises -> Snapshot:
    var bytes = _file(fs, EntryFile.SNAPSHOT)
    return Snapshot.decode(Span(bytes))


def _journal_len(fs: MemFs) raises -> Int:
    return len(_file(fs, EntryFile.JOURNAL))


def _le(value: UInt64, width: Int) -> List[UInt8]:
    var out = List[UInt8]()
    for i in range(width):
        out.append(UInt8((value >> UInt64(8 * i)) & UInt64(0xFF)))
    return out^


def _crc32c(data: List[UInt8]) -> UInt32:
    """The Castagnoli crc of `data`."""
    var crc = UInt32(0xFFFFFFFF)
    for i in range(len(data)):
        crc ^= UInt32(data[i])
        for _ in range(8):
            if (crc & UInt32(1)) != UInt32(0):
                crc = (crc >> UInt32(1)) ^ UInt32(0x82F63B78)
            else:
                crc = crc >> UInt32(1)
    return crc ^ UInt32(0xFFFFFFFF)


def _prefix(bytes: List[UInt8], n: Int) -> List[UInt8]:
    var out = List[UInt8]()
    for i in range(n):
        out.append(bytes[i])
    return out^


def _concat(a: List[UInt8], b: List[UInt8]) -> List[UInt8]:
    var out = a.copy()
    for i in range(len(b)):
        out.append(b[i])
    return out^


def _header_bytes(epoch: UInt64, boot: BootId) -> List[UInt8]:
    return JournalHeader(epoch, _some(boot)).encode()


def _op_prefix(op: String) raises -> String:
    return String("EntryError: pack `", KEY, "`: ", op, ": ")


def _failed_text() -> String:
    return String(
        "EntryError: pack `", KEY, "`: journal: an earlier I/O error left the journal unusable; reopen the entry"
    )


def _no_file() -> Optional[EntryFile]:
    return Optional[EntryFile](None)


def _of(file: EntryFile) -> Optional[EntryFile]:
    return Optional[EntryFile](file)


def _close_error(mut e: FsEntry) -> String:
    """The text of the error `close` raises, or an empty string."""
    try:
        e.close()
    except err:
        return String(err)
    return String("")


def _commit_error(mut e: FsEntry) -> String:
    """The text of the error `commit_batch` raises, or an empty string."""
    try:
        _ = e.commit_batch()
    except err:
        return String(err)
    return String("")


def _open_error(fs: MemFs, boot: Optional[BootId]) -> String:
    """The text of the error `open` raises, or an empty string."""
    try:
        var e = _open(fs, boot)
        _ = e^
    except err:
        return String(err)
    return String("")


def _closed() raises -> MemFs:
    """An entry with cells 0 and 1 committed in boot A, closed (folded), on its file system."""
    var fs = MemFs()
    var e = _open(fs, _some(_boot_a()))
    _publish(e, _cells(0, 1), 1)
    _ = e.commit_batch()
    e.close()
    return fs.crash(Crash.PROCESS)


def _discarded(fs: MemFs, pack: PackId, size: UInt64) raises -> DiscardReason:
    """Opens `fs` and returns why it discarded the entry, after checking the discard's effects."""
    var before = List[UInt64]()
    var snap_bytes = fs.current(EntryFile.SNAPSHOT)
    if snap_bytes:
        var b = snap_bytes.value().copy()
        try:
            before.append(Snapshot.decode(Span(b)).epoch)
        except:
            pass
    var jnl_bytes = fs.current(EntryFile.JOURNAL)
    if jnl_bytes:
        var b = jnl_bytes.value().copy()
        try:
            before.append(JournalHeader.decode(Span(b)).epoch)
        except:
            pass
    var e = FsEntry.open(fs, pack, size, _some(_boot_a()))
    assert_false(e.opened.fresh, "a discarded entry is not fresh")
    assert_equal(e.opened.count(CellState.ABSENT), UInt32(CELLS), "a discarded entry starts empty")
    assert_equal(
        fs.count(Op.PUNCH_DATA, _of(EntryFile.DATA)),
        UInt64(1),
        "the data file is punched whole",
    )
    var data = _file(fs, EntryFile.DATA)
    for i in range(len(data)):
        if data[i] != UInt8(0):
            assert_true(False, String("data byte ", i, " is not punched"))
    var new_epoch = e.journal.epoch()
    for i in range(len(before)):
        assert_true(
            new_epoch > before[i],
            String("epoch ", new_epoch, " reuses ", before[i]),
        )
    assert_true(Bool(e.opened.discarded), "the open did not discard")
    return e.opened.discarded.value().copy()


def _assert_reason(got: DiscardReason, want: DiscardReason, what: String) raises:
    assert_true(got == want, String(what, ": got `", got, "`, want `", want, "`"))


# ---------------------------------------------------------------------------
# Open.
# ---------------------------------------------------------------------------


def test_a_new_entry_starts_empty_with_a_snapshot_and_a_journal_of_epoch_zero() raises:
    """A new entry is fresh and folded, discards nothing, has every cell
    absent, and leaves a durable snapshot and journal of epoch 0 for this boot,
    with no snapshot temp and no punch."""
    var fs = MemFs()
    var e = _open(fs, _some(_boot_a()))
    assert_true(e.opened.fresh, "fresh")
    assert_true(e.opened.folded, "folded")
    assert_false(Bool(e.opened.discarded), "a new entry discards nothing")
    assert_equal(e.opened.count(CellState.ABSENT), UInt32(CELLS), "absent cells")
    assert_equal(e.journal.epoch(), UInt64(0), "journal epoch")
    var snap = _snapshot_of(fs)
    assert_equal(snap.epoch, UInt64(0), "snapshot epoch")
    assert_true(_boot_is(snap.boot, _boot_a()), "snapshot boot")
    assert_equal(snap.size, _size(), "snapshot size")
    assert_true(snap.pack == _pack(), "snapshot pack")
    var jnl = fs.durable(EntryFile.JOURNAL)
    assert_true(_has(jnl), "the journal is durable")
    var jbytes = jnl.value().copy()
    var header = JournalHeader.decode(Span(jbytes))
    assert_equal(header.epoch, UInt64(0), "journal header epoch")
    assert_true(_boot_is(header.boot, _boot_a()), "journal header boot")
    # The journal's and the snapshot's names are durable (the directory was synced after both).
    assert_true(_has(fs.durable(EntryFile.SNAPSHOT)), "the snapshot is durable")
    assert_false(_has(fs.durable(EntryFile.SNAPSHOT_TEMP)), "no snapshot temp is durable")
    assert_equal(
        fs.count(Op.PUNCH_DATA, _of(EntryFile.DATA)),
        UInt64(0),
        "a new entry punches nothing",
    )


def test_a_reopen_after_records_folds_them_into_the_next_epoch() raises:
    """A reopen after a commit replays the commit's two records (runs 0..2 and
    3), folds them into epoch 1, and the snapshot holds cells 0, 1, 3 present
    and nothing to recheck."""
    var fs = MemFs()
    var e = _open(fs, _some(_boot_a()))
    _publish(e, _cells(0, 1, 3), 1)
    _ = e.commit_batch()
    var e2 = _open(fs.crash(Crash.PROCESS), _some(_boot_a()))
    assert_equal(e2.opened.records, UInt32(2), "runs 0..2 and 3")
    assert_true(e2.opened.folded, "folded")
    assert_equal(e2.journal.epoch(), UInt64(1), "epoch after the fold")
    var snap = _snapshot_of(e2.fs())
    _assert_cells(snap.present.members(), _cells(0, 1, 3), "snapshot present")
    assert_true(snap.recheck.is_empty(), "nothing to recheck")


def test_the_journal_bytes_are_the_header_and_each_record_since_the_last_fold() raises:
    """The journal's byte count is the header alone after an open, grows by one
    record per run a commit appends, equals the file's length, and is the
    header alone again after a fold. Catches a length that misses the header,
    counts cells rather than records, or is not reset by the fold."""
    var fs = MemFs()
    var e = _open(fs, _some(_boot_a()))
    var header = UInt64(HEADER_LEN)
    assert_equal(e.journal.bytes(), header, "after the open")
    _publish(e, _cells(0, 1, 3), 1)
    _ = e.commit_batch()
    assert_equal(e.journal.bytes(), header + UInt64(2 * RECORD_LEN), "runs 0..2 and 3")
    assert_equal(
        e.journal.bytes(),
        UInt64(_journal_len(e.fs())),
        "the count is the file's length",
    )
    e.close()
    assert_equal(e.journal.bytes(), header, "after the fold")


# ---------------------------------------------------------------------------
# Torn tail, stale journal, missing header.
# ---------------------------------------------------------------------------


def test_a_torn_journal_tail_is_dropped_before_any_new_record() raises:
    """Half a record left by a torn append is counted as tail bytes and dropped
    by a fold to a bare header, so a record appended after the open is read by
    the next replay."""
    var fs = _closed()
    var jnl = _file(fs, EntryFile.JOURNAL)
    # Half a record: an append the crash tore.
    var torn = Record(RecordKind.ADD, _run(2, 1)).encode(UInt64(1))
    jnl = _concat(jnl, _prefix(torn, 7))
    fs.write_at(EntryFile.JOURNAL, UInt64(0), jnl)
    var e = _open(fs, _some(_boot_a()))
    assert_equal(e.opened.tail_bytes, UInt64(7), "tail bytes")
    assert_true(e.opened.folded, "folded")
    # The new journal is a bare header of the next epoch, so a record appended now is read.
    assert_equal(_journal_len(e.fs()), Int(HEADER_LEN), "the journal is a bare header")
    _publish(e, _cells(2), 1)
    _ = e.commit_batch()
    var again = _open(e.fs().crash(Crash.PROCESS), _some(_boot_a()))
    assert_equal(again.opened.records, UInt32(1), "the appended record is replayed")
    _assert_states(
        again.opened.states(),
        List[CellState](CellState.PRESENT, CellState.PRESENT, CellState.PRESENT),
        "after the torn tail",
    )


def test_a_journal_left_from_an_earlier_epoch_is_not_replayed() raises:
    """A journal of epoch 0 with a punch of cell 0, put back after the fold to
    epoch 1 reached the disk, replays no record: cells 0 and 1 stay present."""
    var fs = _closed()
    var epoch = _snapshot_of(fs).epoch
    assert_equal(epoch, UInt64(1), "the open folded to 0, the close to 1")
    var stale = _concat(
        _header_bytes(epoch - 1, _boot_a()),
        Record(RecordKind.PUNCH, _run(0, 1)).encode(epoch - 1),
    )
    fs.set_len(EntryFile.JOURNAL, UInt64(0))
    fs.write_at(EntryFile.JOURNAL, UInt64(0), stale)
    var e = _open(fs, _some(_boot_a()))
    assert_equal(e.opened.records, UInt32(0), "no record replayed")
    _assert_states(
        e.opened.states(),
        List[CellState](CellState.PRESENT, CellState.PRESENT),
        "after the stale journal",
    )


def test_records_of_an_earlier_epoch_after_a_new_header_end_the_replay() raises:
    """A new header followed by an earlier epoch's record (a truncate that did
    not reach the disk) replays nothing, counts the record as tail bytes, and
    leaves cells 2 and 3 absent."""
    var fs = _closed()
    var epoch = _snapshot_of(fs).epoch
    var bytes = _concat(
        _header_bytes(epoch, _boot_a()),
        Record(RecordKind.ADD, _run(2, 2)).encode(epoch - 1),
    )
    fs.write_at(EntryFile.JOURNAL, UInt64(0), bytes)
    var e = _open(fs, _some(_boot_a()))
    assert_equal(e.opened.records, UInt32(0), "no record replayed")
    assert_equal(e.opened.tail_bytes, UInt64(RECORD_LEN), "tail bytes")
    var states = e.opened.states()
    assert_equal(String(states[2]), String(CellState.ABSENT), "cell 2")
    assert_equal(String(states[3]), String(CellState.ABSENT), "cell 3")


def test_a_missing_or_unreadable_journal_header_replays_nothing_and_trusts_the_snapshot() raises:
    """A journal cut to nothing, or holding garbage, replays nothing; the open
    is folded and the snapshot's present cells stay present, same boot."""
    for variant in range(2):
        var what = String("empty journal") if variant == 0 else String("garbage journal")
        var fs = _closed()
        if variant == 0:
            fs.set_len(EntryFile.JOURNAL, UInt64(0))
        else:
            var garbage = List[UInt8]()
            var text = String("garbage")
            var raw = text.as_bytes()
            for i in range(len(raw)):
                garbage.append(raw[i])
            fs.write_at(EntryFile.JOURNAL, UInt64(0), garbage)
        var e = _open(fs, _some(_boot_a()))
        assert_true(e.opened.trust == Trust.SAME_BOOT, String(what, ": trust"))
        assert_true(e.opened.folded, String(what, ": folded"))
        _assert_states(
            e.opened.states(),
            List[CellState](CellState.PRESENT, CellState.PRESENT),
            what,
        )


# ---------------------------------------------------------------------------
# Discards.
# ---------------------------------------------------------------------------


def test_a_corrupt_snapshot_is_discarded() raises:
    """A snapshot with a flipped bit is discarded for a crc mismatch."""
    var fs = _closed()
    var snap = _file(fs, EntryFile.SNAPSHOT)
    snap[50] = snap[50] ^ UInt8(1)
    fs.write_at(EntryFile.SNAPSHOT, UInt64(0), snap)
    _assert_reason(
        _discarded(fs, _pack(), _size()),
        DiscardReason.snapshot(String("snapshot: crc mismatch")),
        "corrupt snapshot",
    )


def test_a_snapshot_of_another_pack_or_size_is_discarded() raises:
    """A snapshot of another pack key, or of another size, is discarded as an
    identity mismatch."""
    var other = PackId(String("packs/other"), PackRoot.digest(List[UInt8](length=32, fill=UInt8(7))))
    _assert_reason(
        _discarded(_closed(), other, _size()),
        DiscardReason.identity(),
        "another pack key",
    )
    _assert_reason(
        _discarded(_closed(), _pack(), _size() + UInt64(1)),
        DiscardReason.identity(),
        "another size",
    )


def test_a_journal_ahead_of_its_snapshot_is_discarded() raises:
    """A journal header one epoch past its snapshot's is discarded, naming
    both epochs."""
    var fs = _closed()
    var epoch = _snapshot_of(fs).epoch
    fs.write_at(EntryFile.JOURNAL, UInt64(0), _header_bytes(epoch + 1, _boot_a()))
    _assert_reason(
        _discarded(fs, _pack(), _size()),
        DiscardReason.journal_ahead(epoch + 1, epoch),
        "journal ahead",
    )


def test_a_record_of_an_unknown_kind_or_outside_the_pack_is_discarded() raises:
    """A record whose crc holds but whose kind is 9, and a record of a run past
    the pack's last cell, are each discarded with their own reason."""
    var epoch = _snapshot_of(_closed()).epoch
    var header = _header_bytes(epoch, _boot_a())
    var unknown = Record(RecordKind.ADD, _run(0, 1)).encode(epoch)
    unknown[0] = UInt8(9)
    var body = _concat(_le(epoch, 8), _prefix(unknown, 12))
    var crc = _le(UInt64(_crc32c(body)), 4)
    for i in range(4):
        unknown[12 + i] = crc[i]
    var outside = Record(RecordKind.ADD, _run(3, 2)).encode(epoch)
    for variant in range(2):
        var fs = _closed()
        var record = unknown.copy() if variant == 0 else outside.copy()
        fs.write_at(EntryFile.JOURNAL, UInt64(0), _concat(header, record))
        if variant == 0:
            _assert_reason(
                _discarded(fs, _pack(), _size()),
                DiscardReason.unknown_record(UInt8(9)),
                "unknown kind",
            )
        else:
            _assert_reason(
                _discarded(fs, _pack(), _size()),
                DiscardReason.run_outside_pack(_run(3, 2)),
                "run outside the pack",
            )


# ---------------------------------------------------------------------------
# Folds.
# ---------------------------------------------------------------------------


def test_the_journal_is_folded_every_sixty_four_records() raises:
    """The 64th record since a fold, whether the last of a run of single
    appends or one commit of 64 runs, folds the journal to a bare header of
    the next epoch; the 63rd does not."""
    var fs = MemFs()
    var e = _open(fs, _some(_boot_a()))
    # Each commit of one cell, punched in between, appends one record: ADD, PUNCH, ADD, ...
    var cell = List[CellRun]()
    cell.append(_run(0, 1))
    var appended = 0
    var residency = 1
    while appended < Int(FOLD_EVERY) - 2:
        _publish(e, _cells(0), residency)
        _ = e.commit_batch()
        _evict(e, cell)
        appended += 2
        residency += 1
    assert_equal(e.journal.epoch(), UInt64(0), "no fold before the 63rd record")
    _publish(e, _cells(0), residency)
    _ = e.commit_batch()
    assert_equal(e.journal.epoch(), UInt64(0), "63 records")
    _evict(e, cell)
    assert_equal(e.journal.epoch(), UInt64(1), "the 64th record folds")
    assert_equal(_journal_len(e.fs()), Int(HEADER_LEN), "the fold leaves a bare header")
    # A commit of 64 runs at once folds after it.
    var big = FsEntry.open(MemFs(), _pack(), UInt64(128 * MIB), _some(_boot_a()))
    for k in range(64):
        var c = UInt32(2 * k)
        var claimed = big.claim(CellRun(c, UInt32(1)))
        assert_equal(len(claimed), 1, String("claim of cell ", c))
        big.publish(claimed[0], List[UInt8](length=MIB, fill=UInt8(1)))
    var report = big.commit_batch()
    assert_equal(report.records, FOLD_EVERY, "records of the 64-run commit")
    assert_equal(big.journal.epoch(), UInt64(1), "the 64-run commit folds")


# ---------------------------------------------------------------------------
# Failures of a fold and of an open.
# ---------------------------------------------------------------------------


@fieldwise_init
struct _Step(Copyable, Movable):
    var op: Op
    var file: Optional[EntryFile]
    var name: String


def test_a_failure_at_any_write_of_a_fold_fails_the_journal_until_it_is_reopened() raises:
    """An injected failure at each of the eight writes of a close's fold
    (snapshot temp truncate, write, sync, rename, directory sync, journal
    truncate, header write, sync) fails the close naming that step, fails the
    journal so every later call raises the failed-journal error, and leaves
    the committed cell restorable (as recheck after a power loss, in another
    boot)."""
    var steps = List[_Step]()
    steps.append(_Step(Op.SET_LEN, _of(EntryFile.SNAPSHOT_TEMP), String("truncate the snapshot temp")))
    steps.append(_Step(Op.WRITE_AT, _of(EntryFile.SNAPSHOT_TEMP), String("write the snapshot temp")))
    steps.append(_Step(Op.SYNC_DATA, _of(EntryFile.SNAPSHOT_TEMP), String("fdatasync the snapshot temp")))
    steps.append(_Step(Op.REPLACE_SNAPSHOT, _no_file(), String("rename the snapshot")))
    steps.append(_Step(Op.SYNC_DIR, _no_file(), String("fsync the entry directory")))
    steps.append(_Step(Op.SET_LEN, _of(EntryFile.JOURNAL), String("truncate the journal")))
    steps.append(_Step(Op.WRITE_AT, _of(EntryFile.JOURNAL), String("write the journal header")))
    steps.append(_Step(Op.SYNC_DATA, _of(EntryFile.JOURNAL), String("fdatasync the journal")))
    for i in range(len(steps)):
        var name = steps[i].name.copy()
        var fs = MemFs()
        var e = _open(fs, _some(_boot_a()))
        _publish(e, _cells(0), 1)
        _ = e.commit_batch()
        fs.fail(steps[i].op, steps[i].file, UInt64(0), String("other"))
        var text = _close_error(e)
        assert_true(len(text) > 0, String(name, ": the close did not fail"))
        assert_true(text.startswith(_op_prefix(name)), String(name, ": ", text))
        assert_true(e.journal.failed(), String(name, ": the journal is not failed"))
        assert_equal(_commit_error(e), _failed_text(), String(name, ": commit after the failure"))
        assert_equal(_close_error(e), _failed_text(), String(name, ": close after the failure"))
        # What reached the disk still restores the committed cell.
        var again = _open(fs.crash(Crash.power(Keep.NOTHING)), _some(_boot_b()))
        _assert_states(again.opened.states(), List[CellState](CellState.RECHECK), name)


def test_the_first_fold_names_the_journal_durably_and_a_failure_there_fails_the_open() raises:
    """A new entry's open syncs the directory three times (the entry's, the
    fold's, the journal's new name) and leaves the journal durable; a failure of
    the third sync fails the open naming the directory sync."""
    var fs = MemFs()
    fs.fail(Op.SYNC_DIR, _no_file(), UInt64(2), String("other"))
    var text = _open_error(fs, _some(_boot_a()))
    assert_true(len(text) > 0, "the open did not fail")
    assert_true(text.startswith(_op_prefix("fsync the entry directory")), text)
    var ok = MemFs()
    var e = _open(ok, _some(_boot_a()))
    assert_equal(ok.count(Op.SYNC_DIR, _no_file()), UInt64(3), "directory syncs of a new open")
    assert_true(_has(ok.durable(EntryFile.JOURNAL)), "the journal is durable")
    _ = e^


def test_an_open_that_cannot_read_its_files_or_punch_a_discard_fails() raises:
    """An open whose snapshot read or journal read fails raises that step's
    error, and a discard whose data-file punch fails raises the punch's."""
    for variant in range(2):
        var file = EntryFile.SNAPSHOT if variant == 0 else EntryFile.JOURNAL
        var name = String("read the snapshot") if variant == 0 else String("read the journal")
        var fs = _closed()
        fs.fail(Op.READ, _of(file), UInt64(0), String("permission denied"))
        var text = _open_error(fs, _some(_boot_a()))
        assert_true(len(text) > 0, String(name, ": the open did not fail"))
        assert_true(text.startswith(_op_prefix(name)), String(name, ": ", text))
    var fs = _closed()
    fs.corrupt(EntryFile.SNAPSHOT, UInt64(0), UInt8(0xFF))
    fs.fail(Op.PUNCH_DATA, _no_file(), UInt64(0), String("other"))
    var text = _open_error(fs, _some(_boot_a()))
    assert_true(len(text) > 0, "the open did not fail")
    assert_true(text.startswith(_op_prefix("punch the discarded data file")), text)


def test_an_open_of_a_pack_too_large_for_u32_cells_is_refused() raises:
    """A pack of 2^32 cells is refused as too large, naming its size."""
    var size = (UInt64(0xFFFFFFFF) + UInt64(1)) << UInt64(20)
    var text = String("")
    try:
        var j = EntryJournal[MemFs].open(MemFs(), _pack(), size, _some(_boot_a()))
        _ = j^
    except err:
        text = String(err)
    assert_equal(
        text,
        String("EntryError: pack `", KEY, "`: a pack of ", size, " bytes is too large"),
        "too large",
    )


def test_a_failed_journal_append_of_a_commit_fails_the_journal() raises:
    """A failed journal append or journal sync during a commit raises, fails
    the journal, and a restart after a power loss does not trust the cell
    whose record never reached the disk."""
    for variant in range(2):
        var op = Op.WRITE_AT if variant == 0 else Op.SYNC_DATA
        var fs = MemFs()
        var e = _open(fs, _some(_boot_a()))
        _publish(e, _cells(0), 1)
        fs.fail(op, _of(EntryFile.JOURNAL), UInt64(0), String("other"))
        assert_true(len(_commit_error(e)) > 0, String(op, ": the commit did not fail"))
        assert_true(e.journal.failed(), String(op, ": the journal is not failed"))
        # The durable bit was set (the data was synced) but no restart trusts the cell
        # unless the record reached the disk.
        var again = _open(fs.crash(Crash.power(Keep.NOTHING)), _some(_boot_b()))
        _assert_states(again.opened.states(), List[CellState](CellState.ABSENT), String(op))


def test_a_fold_drops_the_cells_whose_recheck_failed_and_keeps_pending_ones_pending() raises:
    """After a power loss and a reopen in another boot, a cell whose recheck
    failed is dropped by a fold, the other recheck cell stays pending and in
    the snapshot's recheck set, the new publish is still pending, and the
    fold's last use is recorded."""
    var lost = _closed().crash(Crash.power(Keep.NOTHING))
    var e = _open(lost, _some(_boot_b()))
    assert_true(e.settle(UInt32(0), Settle.RECHECK_FAILED), "settle cell 0")
    _publish(e, _cells(2), 1)
    e.journal.fold(UInt64(77))
    assert_equal(e.journal.pending(), 1, "pending after the fold")
    var snap = _snapshot_of(e.fs())
    _assert_cells(snap.recheck.members(), _cells(1), "snapshot recheck")
    assert_equal(snap.last_use, UInt64(77), "snapshot last use")
    assert_true(snap.present.is_empty(), "snapshot present")


def test_a_journal_header_of_another_boot_than_its_snapshot_is_folded_into_this_boot() raises:
    """A journal header written in boot B over a snapshot of boot A, opened in
    boot A, replays nothing of the other boot, keeps cells 0 and 1 present, and
    folds to a header of the next epoch in boot A."""
    var fs = _closed()
    var epoch = _snapshot_of(fs).epoch
    fs.write_at(EntryFile.JOURNAL, UInt64(0), _header_bytes(epoch, _boot_b()))
    var e = _open(fs, _some(_boot_a()))
    assert_true(e.opened.folded, "folded")
    assert_true(e.opened.trust == Trust.SAME_BOOT, "no record of the other boot was replayed")
    _assert_states(
        e.opened.states(),
        List[CellState](CellState.PRESENT, CellState.PRESENT),
        "after the other boot's header",
    )
    var jbytes = _file(e.fs(), EntryFile.JOURNAL)
    var header = JournalHeader.decode(Span(jbytes))
    assert_equal(header.epoch, epoch + 1, "header epoch")
    assert_true(_boot_is(header.boot, _boot_a()), "header boot")


def test_a_cell_already_durable_is_not_committed_again() raises:
    """A second notice for a committed residency commits nothing: the report
    is empty and the data file was synced once."""
    var fs = MemFs()
    var e = _open(fs, _some(_boot_a()))
    _publish(e, _cells(0), 1)
    _ = e.commit_batch()
    e.journal.published(UInt32(0))
    var report = e.commit_batch()
    assert_equal(report.data_syncs, UInt32(0), "data syncs")
    assert_equal(report.cells_durable, UInt32(0), "cells durable")
    assert_equal(report.records, UInt32(0), "records")
    assert_equal(fs.count(Op.SYNC_DATA, _of(EntryFile.DATA)), UInt64(1), "data syncs of the file")


def _one_record_before_a_fold(fs: MemFs) raises -> FsEntry:
    """An entry whose journal has 63 records since its last fold (cell 0
    committed and punched in turn), with cell 0 committed."""
    var e = _open(fs, _some(_boot_a()))
    var cell = List[CellRun]()
    cell.append(_run(0, 1))
    var residency = 1
    for _ in range((Int(FOLD_EVERY) - 1) // 2):
        _publish(e, _cells(0), residency)
        _ = e.commit_batch()
        _evict(e, cell)
        residency += 1
    _publish(e, _cells(0), residency)
    _ = e.commit_batch()
    assert_equal(e.journal.epoch(), UInt64(0), "no fold yet")
    return e^


def test_a_fold_that_fails_after_a_punch_or_a_commit_is_done_fails_the_journal_not_the_call() raises:
    """A fold that fails right after the 64th record, whether a punch's or a
    commit's, leaves that call's result in place (the punch's report, the
    commit's report), fails the journal for the next call, and the record is
    durable (the punched cell is not restored, the committed cell is)."""
    var fs = MemFs()
    var e = _one_record_before_a_fold(fs)
    assert_true(e.evict_cell_cas(UInt32(0), Transition.BEGIN_EVICT), "begin evict")
    fs.fail(Op.SET_LEN, _of(EntryFile.SNAPSHOT_TEMP), UInt64(0), String("other"))
    var runs = List[CellRun]()
    runs.append(_run(0, 1))
    var report = e.punch(runs)
    assert_equal(report.records, UInt32(1), "punch records")
    assert_true(e.journal.failed(), "the next call reports the fold's failure")
    assert_true(len(_commit_error(e)) > 0, "a commit after the failed fold raises")
    # The punch is durable: the cell is not restored.
    var again = _open(fs.crash(Crash.PROCESS), _some(_boot_a()))
    _assert_states(again.opened.states(), List[CellState](CellState.ABSENT), "after the punch")

    # The 64th record comes from a commit instead.
    var fs2 = MemFs()
    var e2 = _one_record_before_a_fold(fs2)
    _publish(e2, _cells(2), 1)
    fs2.fail(Op.SET_LEN, _of(EntryFile.SNAPSHOT_TEMP), UInt64(0), String("other"))
    var commit = e2.commit_batch()
    assert_equal(commit.cells_durable, UInt32(1), "cells durable")
    assert_equal(commit.records, UInt32(1), "commit records")
    assert_true(e2.journal.failed(), "the journal is failed after the commit's fold")
    assert_true(len(_close_error(e2)) > 0, "a close after the failed fold raises")
    var again2 = _open(fs2.crash(Crash.PROCESS), _some(_boot_a()))
    var states = again2.opened.states()
    assert_equal(String(states[2]), String(CellState.PRESENT), "the commit is durable")


def test_a_journal_left_by_a_kill_before_its_name_was_synced_is_named_before_records_follow() raises:
    """An open killed before its journal's new name was synced leaves a clean
    journal; the restart in the same boot does not fold but syncs the directory
    before a record goes in, so a power loss keeps the journal and its record."""
    # A new entry's open: data set_len and directory sync, then the fold's 8 steps and the
    # directory sync of the journal's new name. Kill before that last sync.
    var fs = MemFs()
    fs.die_after(UInt64(10))
    assert_true(len(_open_error(fs, _some(_boot_a()))) > 0, "the killed open must fail")
    # The same boot: the journal is visible and clean, so the open does not fold, but it syncs
    # the directory before a record goes into the journal.
    var restarted = fs.crash(Crash.PROCESS)
    var e = _open(restarted, _some(_boot_a()))
    assert_false(e.opened.folded, "the restart does not fold")
    _publish(e, _cells(1), 1)
    _ = e.commit_batch()
    # A power loss now keeps the journal's name and its record.
    var again = _open(restarted.crash(Crash.power(Keep.NOTHING)), _some(_boot_b()))
    var states = again.opened.states()
    assert_equal(String(states[1]), String(CellState.RECHECK), "cell 1 after the power loss")


def test_a_clean_open_that_cannot_sync_its_directory_fails() raises:
    """An open of a clean entry whose directory sync fails raises that step's
    error."""
    var fs = _closed()
    fs.fail(Op.SYNC_DIR, _no_file(), UInt64(0), String("other"))
    var text = _open_error(fs, _some(_boot_a()))
    assert_true(len(text) > 0, "the open did not fail")
    assert_true(text.startswith(_op_prefix("fsync the entry directory")), text)


def main() raises:
    test_a_new_entry_starts_empty_with_a_snapshot_and_a_journal_of_epoch_zero()
    test_a_reopen_after_records_folds_them_into_the_next_epoch()
    test_the_journal_bytes_are_the_header_and_each_record_since_the_last_fold()
    test_a_torn_journal_tail_is_dropped_before_any_new_record()
    test_a_journal_left_from_an_earlier_epoch_is_not_replayed()
    test_records_of_an_earlier_epoch_after_a_new_header_end_the_replay()
    test_a_missing_or_unreadable_journal_header_replays_nothing_and_trusts_the_snapshot()
    test_a_corrupt_snapshot_is_discarded()
    test_a_snapshot_of_another_pack_or_size_is_discarded()
    test_a_journal_ahead_of_its_snapshot_is_discarded()
    test_a_record_of_an_unknown_kind_or_outside_the_pack_is_discarded()
    test_the_journal_is_folded_every_sixty_four_records()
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
    print("test_journal_life: PASS")
