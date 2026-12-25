# =============================================================================
# fake_entry.mojo: `FsEntry`, an entry whose cells are bytes in memory and
# whose data file, journal and snapshot are a `MemFs`, journaled by
# `EntryJournal` (the Rust release's `FsEntry`,
# crates/tierstore-journal/src/fake/entry.rs). `publish` writes the data
# file, `commit_batch` and `punch` go through the journal, and `open` on the
# file system a crash left (`MemFs.crash`) restores it as a restart would.
# The crash tests of the journal run on it, and the evictor's will.
#
# It also checks the order of the journal as it runs: `early_durable` counts
# the cells whose `durable` bit was set while their bytes were not yet synced
# (always 0 for a journal that keeps the order).
#
# Every error raised here starts with `EntryError: pack `<key>`: `.
# =============================================================================

from std.memory import ArcPointer

from .boot_id import BootId
from .cell_set import CellRun
from .cells import CELL_BYTES, CELL_SHIFT, CellByte, CellState, Transition
from .entry_files import EntryFile, EntryFiles
from .entry_journal import EntryJournal
from .fake_fs import MemFs
from .journal_replay import CellStates, CommitReport, PunchReport, Recovery, Settle
from .pack_id import PackId


def _named(pack: PackId) -> String:
    return String("EntryError: pack `", pack.key, "`: ")


@fieldwise_init
struct _CellBytes(Copyable, Movable):
    """The cell bytes of an entry and what it counts."""

    var bytes: List[UInt8]
    var last_use: UInt64
    var early_durable: UInt32


struct _EntryCells(CellStates, Movable):
    """The entry's cell bytes, as the journal reads and marks them. Handles
    made by `share` use the same bytes."""

    var _state: ArcPointer[_CellBytes]
    var _fs: MemFs
    var _size: UInt64

    def __init__(out self, *, var state: ArcPointer[_CellBytes], var fs: MemFs, size: UInt64):
        self._state = state^
        self._fs = fs^
        self._size = size

    def share(self) -> _EntryCells:
        return _EntryCells(state=self._state.copy(), fs=self._fs.share(), size=self._size)

    def range_of(self, cell: UInt32) -> Tuple[UInt64, UInt64]:
        """The offset and length of `cell` (the last cell may be short)."""
        var start = UInt64(cell) << UInt64(CELL_SHIFT)
        var end = min(start + CELL_BYTES, self._size)
        return (start, end - start)

    def cas(mut self, cell: UInt32, t: Transition) -> Bool:
        """Moves `cell` by `t` from the byte it holds; whether it moved."""
        if Int(cell) >= len(self._state[].bytes):
            return False
        var next = t.apply(CellByte(self._state[].bytes[Int(cell)]))
        if not next:
            return False
        self._state[].bytes[Int(cell)] = next.value().value
        return True

    def load(self, cell: UInt32) -> Optional[CellByte]:
        if Int(cell) >= len(self._state[].bytes):
            return None
        return CellByte(self._state[].bytes[Int(cell)])

    def mark_durable(mut self, cell: UInt32) -> Bool:
        var span = self.range_of(cell)
        if not self._fs.is_durable(EntryFile.DATA, span[0], span[1]):
            self._state[].early_durable += 1
        return self.cas(cell, Transition.DURABLE)

    def last_use(self) -> UInt64:
        return self._state[].last_use


struct FsEntry(Movable):
    """An entry over a `MemFs`, journaled."""

    # The pack and its size: read them, never set them.
    var pack: PackId
    var size: UInt64
    # The entry's journal.
    var journal: EntryJournal[MemFs]
    # What the open restored (the journal's `opened`).
    var opened: Recovery
    var _fs: MemFs
    var _cells: _EntryCells

    def __init__(
        out self,
        *,
        var pack: PackId,
        size: UInt64,
        var journal: EntryJournal[MemFs],
        var fs: MemFs,
        var cells: _EntryCells,
    ):
        """Private (`open` is the way in)."""
        self.pack = pack^
        self.size = size
        self.opened = journal.opened.copy()
        self.journal = journal^
        self._fs = fs^
        self._cells = cells^

    @staticmethod
    def open(fs: MemFs, pack: PackId, size: UInt64, boot: Optional[BootId]) raises -> FsEntry:
        """Opens the entry of `pack` (`size` bytes) on `fs` in boot `boot`, as
        the store does at start or when a pack is first opened: sets the data
        file to the pack's size if it is missing or of another length (a power
        loss can lose an `ftruncate` that was never synced), syncing the
        directory when it made the file, then opens the journal and starts the
        cells with what it restored."""
        var files = fs.share()
        var existing = files.current(EntryFile.DATA)
        if not existing or UInt64(len(existing.value())) != size:
            try:
                files.set_len(EntryFile.DATA, size)
            except e:
                raise Error(String(_named(pack), "set the data file's length: ", String(e)))
        if not existing:
            try:
                files.sync_dir()
            except e:
                raise Error(String(_named(pack), "fsync the entry directory: ", String(e)))
        var journal = EntryJournal[MemFs].open(fs.share(), pack, size, boot)
        var bytes = List[UInt8]()
        for i in range(len(journal.opened.cells)):
            bytes.append(journal.opened.cells[i].value)
        var state = ArcPointer[_CellBytes](_CellBytes(bytes^, journal.opened.last_use, 0))
        var cells = _EntryCells(state=state^, fs=fs.share(), size=size)
        return FsEntry(pack=pack.copy(), size=size, journal=journal^, fs=files^, cells=cells^)

    def fs(self) -> MemFs:
        """A handle on the entry's file system."""
        return self._fs.share()

    def close(mut self) raises:
        """Closes the entry: folds the journal with the last use."""
        self.journal.fold(self.last_use())

    def early_durable(self) -> UInt32:
        """The cells whose `durable` bit was set before their bytes were
        synced."""
        return self._cells._state[].early_durable

    def cell_count(self) -> UInt32:
        """The pack's cells."""
        return UInt32(len(self._cells._state[].bytes))

    def load(self, cell: UInt32) -> Optional[CellByte]:
        """The byte of `cell`, or none outside the pack."""
        return self._cells.load(cell)

    def state(self, cell: UInt32) -> Optional[CellState]:
        """The state of `cell`, or none outside the pack."""
        var byte = self._cells.load(cell)
        if not byte:
            return None
        return byte.value().state()

    def mark_durable(mut self, cell: UInt32) -> Bool:
        """`present -> present + durable` on `cell`, as a commit does; counted
        by `early_durable` when the cell's bytes are not yet synced."""
        return self._cells.mark_durable(cell)

    def claim(mut self, run: CellRun) -> List[UInt32]:
        """`absent -> claimed` on each cell of `run`: the cells this call
        won."""
        var won = List[UInt32]()
        for c in range(Int(run.first), Int(run.end())):
            if self._cells.cas(UInt32(c), Transition.CLAIM):
                won.append(UInt32(c))
        return won^

    def abandon(mut self, cell: UInt32) -> Bool:
        """`claimed -> absent`: the fill gave up."""
        return self._cells.cas(cell, Transition.ABANDON)

    def mark_bad(mut self, cell: UInt32) -> Bool:
        """`claimed -> bad`: the bytes failed their check."""
        return self._cells.cas(cell, Transition.MARK_BAD)

    def publish(mut self, cell: UInt32, bytes: List[UInt8]) raises:
        """`claimed -> present`: writes `bytes`, the whole cell, and tells the
        journal. A cell that is not claimed is refused with nothing written;
        bytes of another length, or a write that fails, are refused and the
        cell is `absent` again."""
        var state = self.state(cell)
        if not state or state.value() != CellState.CLAIMED:
            raise Error(String(_named(self.pack), "cell ", cell, " is not claimed"))
        var span = self._cells.range_of(cell)
        if UInt64(len(bytes)) != span[1]:
            _ = self._cells.cas(cell, Transition.ABANDON)
            raise Error(String(_named(self.pack), "cell ", cell, " needs ", span[1], " bytes, ", len(bytes), " given"))
        try:
            self._fs.write_at(EntryFile.DATA, span[0], bytes)
        except e:
            _ = self._cells.cas(cell, Transition.ABANDON)
            raise Error(String(_named(self.pack), "pwrite the cell: ", String(e)))
        _ = self._cells.cas(cell, Transition.PUBLISH)
        self.journal.published(cell)

    def evict_cell_cas(mut self, cell: UInt32, step: Transition) -> Bool:
        """One step of the evictor on `cell` (`BEGIN_EVICT`, `ABORT_EVICT` or
        `FINISH_EVICT`); whether it moved. A cell back to `present` that is
        not durable is committed again: a commit that met it `evicting` may
        have left it out."""
        var won = self._cells.cas(cell, step)
        var byte = self._cells.load(cell)
        if won and step == Transition.ABORT_EVICT and byte and not byte.value().durable():
            self.journal.published(cell)
        return won

    def punch(mut self, runs: List[CellRun]) raises -> PunchReport:
        """The journal's punch of `runs`, every cell of which is
        `evicting`."""
        var view = self._cells.share()
        return self.journal.punch(view, runs)

    def settle(mut self, cell: UInt32, how: Settle) -> Bool:
        """A `recheck` (or `bad`) cell settles `how`; whether it moved."""
        var won = self._cells.cas(cell, how.transition())
        if won:
            self.journal.settled(cell, how)
        return won

    def commit_batch(mut self) raises -> CommitReport:
        """The journal's commit of the cells published since the last
        one."""
        var view = self._cells.share()
        return self.journal.commit_batch(view)

    def last_use(self) -> UInt64:
        """The entry's last use, in milliseconds of the injected clock."""
        return self._cells._state[].last_use

    def touch(mut self, now_ms: UInt64):
        """A use at `now_ms`: the last use is the greatest seen."""
        if now_ms > self._cells._state[].last_use:
            self._cells._state[].last_use = now_ms

    def read_cell(mut self, cell: UInt32) raises -> List[UInt8]:
        """The bytes of `cell`, which must be `present` or `recheck` (a
        recheck reads them to re-hash them)."""
        var byte = self._cells.load(cell)
        if not byte:
            raise Error(String(_named(self.pack), "cell ", cell, " outside a pack of ", self.cell_count(), " cells"))
        var state = byte.value().state()
        if not state or (state.value() != CellState.PRESENT and state.value() != CellState.RECHECK):
            raise Error(String(_named(self.pack), "cell ", cell, " is ", byte.value(), ", not readable"))
        var span = self._cells.range_of(cell)
        try:
            return self._fs.read_range(EntryFile.DATA, span[0], span[1])
        except e:
            raise Error(String(_named(self.pack), "pread the cell: ", String(e)))
