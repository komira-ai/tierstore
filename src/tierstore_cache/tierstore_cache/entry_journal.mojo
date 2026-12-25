# =============================================================================
# entry_journal.mojo: `EntryJournal`, the journal and snapshot of one entry
# and the order in which its writes reach the disk (the Rust release's
# `EntryJournal`, crates/tierstore-journal/src/journal.rs; the design of
# docs/design/fetch-cache-serve.md, section 8).
#
#   - A cell's durability (`commit_batch`): the entry verified, wrote and
#     published the cell; then, for a batch: one `fdatasync` of the data
#     file, the `durable` bit on each cell, one `ADD` record per contiguous
#     run, one `fdatasync` of the journal. A record never precedes durable
#     data.
#   - Punches (`punch`): one `PUNCH` record per run and one journal
#     `fdatasync` for the whole batch, and only then the punches. Replay
#     applies `ADD` and `PUNCH` in order, so a punched cell is never
#     restored.
#   - Snapshot (`fold`): the committed cells, the root, the size, the last
#     use and the boot id in `.meta`, by write-temp, `fdatasync`, rename and
#     directory `fsync`, then a fresh journal of the next epoch; at close,
#     after an eviction batch, and every `FOLD_EVERY` records.
#   - Restart (`open`): load the snapshot, replay the journal. Cells committed
#     in this boot come back `present` and durable; in another boot, or with
#     no boot id on either side, every restored cell is `recheck`.
#
# Failure. An error of the data file's sync, of the journal's append or
# sync, or of a fold fails the call and leaves the journal failed: every
# later commit, punch and fold fails too (after a failed `fsync` the kernel
# may have dropped the dirty pages, so a retry would claim a durability the
# disk does not have); the entry is reopened, and its open replays what
# reached the disk. A failed punch of the data file fails that call only:
# the `PUNCH` records are durable, so the cells are not restored.
#
# Retired. The store retires the journal of an entry it removes, before it
# unlinks the entry's files (`retire`): their paths may then name the files
# of the pack's next entry, so a retired journal commits, punches and folds
# nothing, and says it did nothing.
#
# Each method takes the journal whole (`mut self`), so one call runs at a
# time, as the entries of step T6 do. The set of cells published and not yet
# committed is a bitmap of the pack's cells, fixed at the open.
#
# Every error raised here starts with `EntryError: pack `<key>`: `.
# =============================================================================

from .boot_id import BootId
from .cell_set import CellRun, CellSet, runs_of
from .cells import CELL_SHIFT, CellByte, CellState
from .entry_files import EntryFile, EntryFiles
from .journal_format import HEADER_LEN, JournalHeader, JournalImage, Record, RecordKind, Snapshot, journal_cells
from .journal_replay import (
    CellStates,
    CommitReport,
    DiscardReason,
    PunchReport,
    Recovery,
    Settle,
    _Replayed,
    _replay,
)
from .pack_id import PackId

# The journal is folded into a new snapshot once this many records were
# appended since the last fold: it bounds the replay of one entry.
comptime FOLD_EVERY = UInt32(64)

comptime _FORMAT_PREFIX = "FormatError: "


def _named(pack: PackId) -> String:
    return String("EntryError: pack `", pack.key, "`: ")


def _io_error(pack: PackId, op: String, source: Error) -> Error:
    return Error(String(_named(pack), op, ": ", String(source)))


def _byte_range(run: CellRun, size: UInt64) -> Tuple[UInt64, UInt64]:
    """The offset and length of `run` in a pack of `size` bytes (the last
    cell may be short)."""
    var start = min(UInt64(run.first) << UInt64(CELL_SHIFT), size)
    var end = min(run.end() << UInt64(CELL_SHIFT), size)
    return (start, end - start)


struct EntryJournal[F: EntryFiles](Movable):
    """The journal and snapshot of one entry, over its files `F`."""

    # The pack and its size: read them, never set them.
    var pack: PackId
    var size: UInt64
    # What the open restored.
    var opened: Recovery
    var _files: Self.F
    var _cells: UInt32
    var _boot: Optional[BootId]
    # The epoch of the snapshot on disk and of the journal after it.
    var _epoch: UInt64
    # The journal's length: where the next record goes.
    var _len: UInt64
    # Whether the journal's name is known to be in the directory durably.
    var _journal_named: Bool
    # Records appended since the last fold.
    var _since_fold: UInt32
    # Cells committed in this boot (what replay would restore `present`).
    var _trusted: CellSet
    # Cells whose bytes are on disk but must be re-hashed (what replay would
    # restore `recheck`).
    var _untrusted: CellSet
    # An I/O error left the journal's state on disk unknown.
    var _failed: Bool
    # The entry was removed from its store.
    var _retired: Bool
    # Cells published (or re-hashed `present`) since the last commit.
    var _added: CellSet
    # Cells whose re-hash failed: no longer to be rechecked after a restart.
    var _dropped: CellSet

    def __init__(
        out self,
        *,
        var files: Self.F,
        var pack: PackId,
        size: UInt64,
        cells: UInt32,
        boot: Optional[BootId],
        var opened: Recovery,
    ):
        """Private (`open` is the way in)."""
        self.pack = pack^
        self.size = size
        self.opened = opened^
        self._files = files^
        self._cells = cells
        self._boot = boot
        self._epoch = 0
        self._len = 0
        # A journal file that exists does not prove its name is durable (a
        # process killed between its making and the fold's directory sync
        # leaves it visible): the first fold, or a clean open, syncs the
        # directory once.
        self._journal_named = False
        self._since_fold = 0
        self._trusted = CellSet(cells)
        self._untrusted = CellSet(cells)
        self._failed = False
        self._retired = False
        self._added = CellSet(cells)
        self._dropped = CellSet(cells)

    @staticmethod
    def open(var files: Self.F, pack: PackId, size: UInt64, boot: Optional[BootId]) raises -> Self:
        """Opens the journal of the entry of `pack` (`size` bytes) in boot
        `boot` (none when the boot id could not be read): loads the snapshot,
        replays the journal, and keeps in `opened` the byte of every cell to
        start the entry with. The entry's data file exists at the pack's
        size.

        A new entry (no snapshot) starts empty. Files that cannot be trusted
        (`DiscardReason`) start it empty too, with the data file punched
        whole. Unless the entry was closed cleanly in this boot, the state is
        then folded into a new snapshot and journal of the next epoch, written
        in this boot: a torn tail is dropped, and cells another boot wrote
        stay `recheck`."""
        var counted = journal_cells(size)
        if not counted:
            raise Error(String(_named(pack), "a pack of ", size, " bytes is too large"))
        var cells = counted.value()
        var snapshot_bytes: Optional[List[UInt8]] = None
        try:
            snapshot_bytes = files.read(EntryFile.SNAPSHOT)
        except e:
            raise _io_error(pack, "read the snapshot", e)
        var journal_bytes = List[UInt8]()
        try:
            var read = files.read(EntryFile.JOURNAL)
            if read:
                journal_bytes = read.take()
        except e:
            raise _io_error(pack, "read the journal", e)
        var image = JournalImage.decode(Span(journal_bytes))
        var fresh = not snapshot_bytes
        var replayed: Optional[_Replayed] = None
        var discard: Optional[DiscardReason] = None
        # The snapshot's epoch when the snapshot was read but discarded.
        var discard_epoch: Optional[UInt64] = None
        if snapshot_bytes:
            var snapshot: Optional[Snapshot] = None
            var why = String()
            try:
                snapshot = Snapshot.decode(Span(snapshot_bytes.value()))
            except e:
                # The format error's own text, as the Rust release keeps it
                # (`DiscardReason::Snapshot(FormatError)`), without the prefix
                # that names the error's type.
                why = String(e)
                if why.startswith(_FORMAT_PREFIX):
                    var rest = String(why[byte = _FORMAT_PREFIX.byte_length() : why.byte_length()])
                    why = rest^
            if not snapshot:
                discard = DiscardReason.snapshot(why)
            elif snapshot.value().pack != pack or snapshot.value().size != size:
                discard = DiscardReason.identity()
                discard_epoch = snapshot.value().epoch
            else:
                var outcome = _replay(snapshot.value(), image, boot)
                if outcome.discard:
                    discard = outcome.discard.take()
                    discard_epoch = snapshot.value().epoch
                else:
                    replayed = outcome.replayed.take()
        var journal = Self(
            files=files^,
            pack=pack.copy(),
            size=size,
            cells=cells,
            boot=boot,
            opened=Recovery(fresh=fresh, tail_bytes=image.tail_len),
        )
        if replayed:
            var r = replayed.take()
            journal._trusted = r.trusted.copy()
            journal._untrusted = r.untrusted.copy()
            journal._epoch = r.epoch
            journal.opened.last_use = r.last_use
            journal.opened.trust = r.trust
            journal.opened.records = r.records
            journal.opened.tail_bytes = r.tail_bytes
            if r.clean:
                journal._len = UInt64(HEADER_LEN)
                journal.opened.folded = False
                try:
                    journal._files.sync_dir()
                except e:
                    raise _io_error(pack, "fsync the entry directory", e)
                journal._journal_named = True
            else:
                journal._fold(r.epoch + 1, r.last_use)
        else:
            # A new epoch above every one on disk, so no record of an older
            # journal can carry a CRC seeded with it.
            var known: Optional[UInt64] = discard_epoch
            if image.header:
                var header_epoch = image.header.value().epoch
                if not known or known.value() < header_epoch:
                    known = header_epoch
            var epoch = UInt64(0)
            if known:
                epoch = known.value() + 1
            if discard:
                try:
                    journal._files.punch_data(0, size)
                except e:
                    raise _io_error(pack, "punch the discarded data file", e)
                journal.opened.discarded = discard.take()
            journal._fold(epoch, 0)
        for c in range(Int(cells)):
            var cell = UInt32(c)
            if journal._trusted.contains(cell):
                journal.opened.cells.append(CellByte.of(CellState.PRESENT, True))
            elif journal._untrusted.contains(cell):
                journal.opened.cells.append(CellByte.of(CellState.RECHECK, False))
            else:
                journal.opened.cells.append(CellByte.of(CellState.ABSENT, False))
        return journal^

    # -- What the entry tells the journal (no I/O) ----------------------------

    def published(mut self, cell: UInt32):
        """`cell` went `claimed -> present` (its bytes are written), or an
        eviction of a cell that was not durable was aborted back to `present`:
        the next commit makes it durable. A cell outside the pack is not
        kept (the Rust release keeps it pending until a commit drops it)."""
        self._added.insert(cell)

    def settled(mut self, cell: UInt32, how: Settle):
        """A `recheck` (or `bad`) cell settled: `RECHECK_OK`, the next commit
        journals the cell as committed in this boot; `RECHECK_FAILED`, the
        cell is not rechecked after a restart; `EXPIRE_BAD` changes nothing
        the journal holds."""
        if how == Settle.RECHECK_OK:
            self._added.insert(cell)
        elif how == Settle.RECHECK_FAILED:
            self._dropped.insert(cell)

    # -- The writes ----------------------------------------------------------

    def commit_batch[C: CellStates](mut self, mut cells: C) raises -> CommitReport:
        """Makes the cells published since the last commit durable: for the
        cells still `present` and not durable, one `fdatasync` of the data
        file, then the `durable` bit on each, then one `ADD` record per
        contiguous run, then one `fdatasync` of the journal. A cell that is
        still `present` or `evicting` but was not marked durable (an evictor
        won it, and may abort back to `present`) stays pending for the next
        commit; any other cell is dropped (it was punched or failed). Nothing
        to commit is a report of zeros, with no sync. Folds when due; a
        failed fold leaves the journal failed but does not fail this commit,
        whose records are durable."""
        if self._retired:
            return CommitReport(0, 0, 0)
        self._check_ok()
        var taken = self._added.members()
        self._added.clear()
        self._apply_dropped()
        var candidates = List[UInt32]()
        var requeue = List[UInt32]()
        for i in range(len(taken)):
            var byte = cells.load(taken[i])
            if not byte or byte.value().durable():
                continue
            var state = byte.value().state()
            if state and state.value() == CellState.PRESENT:
                candidates.append(taken[i])
            elif state and state.value() == CellState.EVICTING:
                requeue.append(taken[i])
        var report = CommitReport(0, 0, 0)
        var durable = List[UInt32]()
        if len(candidates) > 0:
            try:
                self._files.sync_data(EntryFile.DATA)
            except e:
                self._failed = True
                raise _io_error(self.pack, "fdatasync the data file", e)
            report.data_syncs = 1
            for i in range(len(candidates)):
                var c = candidates[i]
                if cells.mark_durable(c):
                    durable.append(c)
                    continue
                var byte = cells.load(c)
                if byte and not byte.value().durable():
                    var state = byte.value().state()
                    if state and (state.value() == CellState.PRESENT or state.value() == CellState.EVICTING):
                        requeue.append(c)
        for i in range(len(requeue)):
            self._added.insert(requeue[i])
        if len(durable) == 0:
            return report
        var runs = runs_of(durable)
        self._append(RecordKind.ADD, runs)
        for i in range(len(durable)):
            self._trusted.insert(durable[i])
            self._untrusted.remove(durable[i])
        report.cells_durable = UInt32(len(durable))
        report.records = UInt32(len(runs))
        self._fold_if_due(cells.last_use())
        return report

    def punch[C: CellStates](mut self, mut cells: C, runs: List[CellRun]) raises -> PunchReport:
        """Releases the bytes of `runs`, every cell of which is `evicting`:
        one `PUNCH` record per non-empty run and one `fdatasync` of the
        journal for the whole call, then `fallocate(PUNCH_HOLE | KEEP_SIZE)`
        of each run. The cells' state is not changed (the caller then moves
        each `evicting -> absent`). A cell outside the pack, or not
        `evicting`, fails the call before any effect.

        Any other error may come after the `PUNCH` records reached the
        journal or after some runs were released, so the caller then
        finishes the cells and never aborts them back to `present`. A failed
        punch of the data file leaves the journal usable. Folds when due; a
        failed fold leaves the journal failed but does not fail this punch,
        whose work is done."""
        if self._retired:
            return PunchReport(0, 0, 0)
        self._check_ok()
        for i in range(len(runs)):
            for c in range(Int(runs[i].first), Int(runs[i].end())):
                var cell = UInt32(c)
                var byte = cells.load(cell)
                if not byte:
                    raise Error(String(_named(self.pack), "cell ", cell, " outside a pack of ", self._cells, " cells"))
                var state = byte.value().state()
                if not state or state.value() != CellState.EVICTING:
                    raise Error(String(_named(self.pack), "cell ", cell, " is not evicting"))
        var live = List[CellRun]()
        for i in range(len(runs)):
            if runs[i].count > 0:
                live.append(runs[i])
        if len(live) == 0:
            return PunchReport(0, 0, 0)
        self._append(RecordKind.PUNCH, live)
        for i in range(len(live)):
            for c in range(Int(live[i].first), Int(live[i].end())):
                self._trusted.remove(UInt32(c))
                self._untrusted.remove(UInt32(c))
        var report = PunchReport(1, UInt32(len(live)), 0)
        for i in range(len(live)):
            var span = _byte_range(live[i], self.size)
            try:
                self._files.punch_data(span[0], span[1])
            except e:
                raise _io_error(self.pack, "punch the data file", e)
            report.bytes_punched += span[1]
        self._fold_if_due(cells.last_use())
        return report

    def fold(mut self, last_use: UInt64) raises:
        """Folds the journal into a new snapshot with `last_use` (at entry
        close and after an eviction batch; `commit_batch` and `punch` fold by
        themselves every `FOLD_EVERY` records). Cells published but not
        committed are not in it: they stay pending for the next commit."""
        if self._retired:
            return
        self._check_ok()
        self._apply_dropped()
        self._fold(self._epoch + 1, last_use)

    def retire(mut self):
        """Retires the journal of an entry its store removes, before the
        store unlinks its files: from now on `commit_batch`, `punch` and
        `fold` write nothing and report nothing done."""
        self._retired = True

    def distrust(mut self, cells: List[UInt32]) -> List[UInt32]:
        """Of `cells`, those committed in this boot (`present` at the open)
        whose bytes the entry found are not on the disk: from now on they are
        cells to recheck, as a cell of another boot is, and the next fold
        writes them so. Each of `cells` that was trusted, in order. Called
        once, after the open and before the entry is used."""
        var moved = List[UInt32]()
        for i in range(len(cells)):
            var c = cells[i]
            if self._trusted.contains(c):
                self._trusted.remove(c)
                self._untrusted.insert(c)
                moved.append(c)
        return moved^

    # -- What is on disk -----------------------------------------------------

    def committed(self) -> CellSet:
        """The cells a replay of what is on disk would restore `present` in
        this boot."""
        return self._trusted.copy()

    def to_recheck(self) -> CellSet:
        """The cells a replay of what is on disk would restore `recheck`."""
        return self._untrusted.copy()

    def epoch(self) -> UInt64:
        """The epoch of the snapshot on disk."""
        return self._epoch

    def bytes(self) -> UInt64:
        """The bytes of the journal on disk: its header and the records
        appended since the last fold."""
        return self._len

    def pending(self) -> Int:
        """The cells published and not yet committed."""
        return Int(self._added.count())

    def failed(self) -> Bool:
        """Whether an I/O error left the journal unusable."""
        return self._failed

    # -- Private -------------------------------------------------------------

    def _check_ok(self) raises:
        if self._failed:
            raise Error(
                String(
                    _named(self.pack),
                    "journal: an earlier I/O error left the journal unusable; reopen the entry",
                )
            )

    def _apply_dropped(mut self):
        var dropped = self._dropped.members()
        self._dropped.clear()
        for i in range(len(dropped)):
            self._untrusted.remove(dropped[i])

    def _append(mut self, kind: RecordKind, runs: List[CellRun]) raises:
        """Appends one record per run and syncs the journal once."""
        var bytes = List[UInt8]()
        for i in range(len(runs)):
            var record = Record(kind, runs[i]).encode(self._epoch)
            bytes.extend(Span(record))
        try:
            self._files.write_at(EntryFile.JOURNAL, self._len, bytes)
        except e:
            self._failed = True
            raise _io_error(self.pack, "append to the journal", e)
        try:
            self._files.sync_data(EntryFile.JOURNAL)
        except e:
            self._failed = True
            raise _io_error(self.pack, "fdatasync the journal", e)
        self._len += UInt64(len(bytes))
        # A batch holds at most one run per cell of the pack.
        var appended = UInt64(self._since_fold) + UInt64(len(runs))
        self._since_fold = UInt32(min(appended, UInt64(4294967295)))

    def _fold(mut self, epoch: UInt64, last_use: UInt64) raises:
        """Writes the snapshot of `epoch` and starts its journal: the
        snapshot by write-temp, `fdatasync`, rename and directory `fsync` (so
        the rename is durable before the journal is reset: a reset journal
        never follows an older snapshot), then the journal's reset to its
        header and its `fdatasync`, and a directory `fsync` again when the
        journal's name is new."""
        var snapshot = Snapshot(
            epoch=epoch,
            boot=self._boot,
            pack=self.pack.copy(),
            size=self.size,
            last_use=last_use,
            present=self._trusted.copy(),
            recheck=self._untrusted.copy(),
        )
        var image = snapshot.encode()
        var header = JournalHeader(epoch, self._boot).encode()
        var op = String("truncate the snapshot temp")
        try:
            self._files.set_len(EntryFile.SNAPSHOT_TEMP, 0)
            op = "write the snapshot temp"
            self._files.write_at(EntryFile.SNAPSHOT_TEMP, 0, image)
            op = "fdatasync the snapshot temp"
            self._files.sync_data(EntryFile.SNAPSHOT_TEMP)
            op = "rename the snapshot"
            self._files.replace_snapshot()
            op = "fsync the entry directory"
            self._files.sync_dir()
            op = "truncate the journal"
            self._files.set_len(EntryFile.JOURNAL, 0)
            op = "write the journal header"
            self._files.write_at(EntryFile.JOURNAL, 0, header)
            op = "fdatasync the journal"
            self._files.sync_data(EntryFile.JOURNAL)
            if not self._journal_named:
                op = "fsync the entry directory"
                self._files.sync_dir()
        except e:
            self._failed = True
            raise _io_error(self.pack, op, e)
        self._journal_named = True
        self._epoch = epoch
        self._len = UInt64(HEADER_LEN)
        self._since_fold = 0

    def _fold_if_due(mut self, last_use: UInt64):
        """Folds when `FOLD_EVERY` records were appended since the last fold.
        It runs after the call's own work is durable, so its failure does not
        fail that call: it leaves the journal failed, and the next call
        reports it."""
        if self._since_fold < FOLD_EVERY:
            return
        try:
            self._fold(self._epoch + 1, last_use)
        except:
            # Kept as the failed state; this call's work is already durable.
            pass
