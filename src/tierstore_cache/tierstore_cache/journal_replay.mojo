# =============================================================================
# journal_replay.mojo: what an open of an entry's journal restores, and the
# replay that decides it (the Rust release's `Trust`, `DiscardReason`,
# `Recovery` and `replay`, crates/tierstore-journal/src/journal.rs), with
# the reports of a commit and of a punch, and the hook through which the
# journal reads and marks an entry's cell bytes (`CellStates`).
#
# A replay loads the snapshot, then applies the journal's records in order:
# an `ADD` makes its cells committed, a `PUNCH` makes them absent, so a
# punched cell is never restored. Cells written in this boot are trusted
# (`present`, durable); cells of another boot, or of a boot that was not
# known, are `recheck`: on disk, but re-hashed before they are served.
# =============================================================================

from .boot_id import BootId, same_boot
from .cell_set import CellRun, CellSet
from .cells import CellByte, CellState, Transition
from .journal_format import JournalImage, RecordKind, Snapshot


struct Trust(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """Whether the cells an open restored were written in this boot."""

    var _recheck: Bool

    # The snapshot and the journal replayed were written in this boot (a
    # process crash, or a clean close): committed cells are restored
    # `present`, durable, with no re-hash.
    comptime SAME_BOOT = Trust(recheck=False)
    # Another boot, or no boot id on either side (a power loss, a kernel
    # crash): every restored cell is `recheck`.
    comptime RECHECK = Trust(recheck=True)

    def __init__(out self, *, recheck: Bool):
        self._recheck = recheck

    def __eq__(self, other: Trust) -> Bool:
        return self._recheck == other._recheck

    def __ne__(self, other: Trust) -> Bool:
        return self._recheck != other._recheck

    def write_to[W: Writer](self, mut writer: W):
        """`same boot` or `recheck`."""
        if self._recheck:
            writer.write("recheck")
        else:
            writer.write("same boot")


struct Settle(Copyable, Equatable, ImplicitlyCopyable, Movable):
    """How a `recheck` (or `bad`) cell settled."""

    var _id: UInt8

    # The bytes on disk hashed right: the cell is `present`, and the next
    # commit journals it as committed in this boot.
    comptime RECHECK_OK = Settle(id=UInt8(0))
    # The bytes did not hash right: the cell is `absent` and is not
    # rechecked after a restart.
    comptime RECHECK_FAILED = Settle(id=UInt8(1))
    # A bad cell's time ran out: it is `absent`; nothing the journal holds
    # changes.
    comptime EXPIRE_BAD = Settle(id=UInt8(2))

    def __init__(out self, *, id: UInt8):
        self._id = id

    def transition(self) -> Transition:
        """The move of the cell's byte."""
        if self._id == 0:
            return Transition.RECHECK_OK
        if self._id == 1:
            return Transition.RECHECK_FAILED
        return Transition.EXPIRE_BAD

    def __eq__(self, other: Settle) -> Bool:
        return self._id == other._id

    def __ne__(self, other: Settle) -> Bool:
        return self._id != other._id


comptime _SNAPSHOT = UInt8(0)
comptime _IDENTITY = UInt8(1)
comptime _JOURNAL_AHEAD = UInt8(2)
comptime _UNKNOWN_RECORD = UInt8(3)
comptime _RUN_OUTSIDE = UInt8(4)


struct DiscardReason(Copyable, Equatable, Movable, Writable):
    """Why an open restored nothing from an entry's files and started it
    empty (every cell `absent`, the data file punched whole). None is an
    error: the cells are fetched again."""

    var _kind: UInt8
    var _error: String
    var _journal: UInt64
    var _snapshot: UInt64
    var _record: UInt8
    var _run: CellRun

    def __init__(
        out self, *, kind: UInt8, var error: String, journal: UInt64, snapshot: UInt64, record: UInt8, run: CellRun
    ):
        self._kind = kind
        self._error = error^
        self._journal = journal
        self._snapshot = snapshot
        self._record = record
        self._run = run

    @staticmethod
    def snapshot(error: String) -> DiscardReason:
        """The snapshot could not be read as one (torn, flipped, another
        format or version); `error` says why, as the format error's text
        without its `FormatError: ` prefix."""
        return DiscardReason(
            kind=_SNAPSHOT, error=error.copy(), journal=0, snapshot=0, record=UInt8(0), run=CellRun(0, 0)
        )

    @staticmethod
    def identity() -> DiscardReason:
        """The snapshot is another pack's, or of another size."""
        return DiscardReason(kind=_IDENTITY, error=String(), journal=0, snapshot=0, record=UInt8(0), run=CellRun(0, 0))

    @staticmethod
    def journal_ahead(journal: UInt64, snapshot: UInt64) -> DiscardReason:
        """The journal follows a later snapshot than the one on disk."""
        return DiscardReason(
            kind=_JOURNAL_AHEAD, error=String(), journal=journal, snapshot=snapshot, record=UInt8(0), run=CellRun(0, 0)
        )

    @staticmethod
    def unknown_record(kind: UInt8) -> DiscardReason:
        """A record of a kind this release does not read (written by a later
        release): what it did to the cells is unknown."""
        return DiscardReason(
            kind=_UNKNOWN_RECORD, error=String(), journal=0, snapshot=0, record=kind, run=CellRun(0, 0)
        )

    @staticmethod
    def run_outside_pack(run: CellRun) -> DiscardReason:
        """A record whose run leaves the pack."""
        return DiscardReason(kind=_RUN_OUTSIDE, error=String(), journal=0, snapshot=0, record=UInt8(0), run=run)

    def __eq__(self, other: DiscardReason) -> Bool:
        return (
            self._kind == other._kind
            and self._error == other._error
            and self._journal == other._journal
            and self._snapshot == other._snapshot
            and self._record == other._record
            and self._run == other._run
        )

    def __ne__(self, other: DiscardReason) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """`snapshot: <error>`, `identity`, `journal ahead: journal <n>,
        snapshot <m>`, `unknown record kind <k>` or `run outside the pack:
        <first>+<count>`."""
        if self._kind == _SNAPSHOT:
            writer.write("snapshot: ", self._error)
        elif self._kind == _IDENTITY:
            writer.write("identity")
        elif self._kind == _JOURNAL_AHEAD:
            writer.write("journal ahead: journal ", self._journal, ", snapshot ", self._snapshot)
        elif self._kind == _UNKNOWN_RECORD:
            writer.write("unknown record kind ", self._record)
        else:
            writer.write("run outside the pack: ", self._run)


struct Recovery(Copyable, Movable):
    """What an open restored."""

    # The byte of every cell, to start the entry with: `present + durable`
    # for a cell committed in this boot, `recheck` for one whose bytes may
    # not be what was committed, `absent` for every other.
    var cells: List[CellByte]
    # The last use the snapshot recorded (0 for a new entry).
    var last_use: UInt64
    # Whether the restored cells were trusted. `SAME_BOOT` when nothing was
    # replayed (a new or a discarded entry).
    var trust: Trust
    # No snapshot existed: a new entry (or one whose making did not reach
    # the disk).
    var fresh: Bool
    # Why the files were discarded, if they were.
    var discarded: Optional[DiscardReason]
    # The journal records replayed.
    var records: UInt32
    # The bytes of the journal after its last good record: a torn append, or
    # a stale tail.
    var tail_bytes: UInt64
    # Whether the open folded the state into a new snapshot and journal
    # (every open but that of an entry closed cleanly in this boot).
    var folded: Bool

    def __init__(out self, *, fresh: Bool, tail_bytes: UInt64):
        self.cells = List[CellByte]()
        self.last_use = 0
        self.trust = Trust.SAME_BOOT
        self.fresh = fresh
        self.discarded = None
        self.records = 0
        self.tail_bytes = tail_bytes
        self.folded = True

    def count(self, state: CellState) -> UInt32:
        """The cells restored in `state`."""
        var n = UInt32(0)
        for i in range(len(self.cells)):
            var s = self.cells[i].state()
            if s and s.value() == state:
                n += 1
        return n

    def states(self) -> List[CellState]:
        """The state of every cell, in order."""
        var out = List[CellState]()
        for i in range(len(self.cells)):
            var s = self.cells[i].state()
            if s:
                out.append(s.value())
        return out^


@fieldwise_init
struct CommitReport(Copyable, ImplicitlyCopyable, Movable):
    """What a commit did."""

    # `fdatasync`s of the data file: 0 or 1.
    var data_syncs: UInt32
    # Cells newly durable.
    var cells_durable: UInt32
    # Journal records appended.
    var records: UInt32


@fieldwise_init
struct PunchReport(Copyable, ImplicitlyCopyable, Movable):
    """What a punch did."""

    # `fdatasync`s of the journal: 0 or 1 for the whole call.
    var journal_syncs: UInt32
    # `PUNCH` records appended.
    var records: UInt32
    # Bytes released from the data file.
    var bytes_punched: UInt64


trait CellStates:
    """What the journal needs of an entry's cell bytes. The journal calls it
    while it runs a commit or a punch; an implementation only loads and
    moves bytes."""

    def load(self, cell: UInt32) -> Optional[CellByte]:
        """The byte of `cell`, or none outside the pack."""
        ...

    def mark_durable(mut self, cell: UInt32) -> Bool:
        """Moves `cell` `present -> present + durable` (`Transition.DURABLE`)
        from the byte it holds; whether it moved."""
        ...

    def last_use(self) -> UInt64:
        """The entry's last use, in milliseconds of the injected clock, for
        the snapshot."""
        ...


struct _Replayed(Copyable, Movable):
    """What the files of an entry say, before it is decided whether to trust
    them."""

    var trusted: CellSet
    var untrusted: CellSet
    var last_use: UInt64
    var trust: Trust
    var records: UInt32
    var tail_bytes: UInt64
    # The snapshot's epoch, and whether its journal is exactly a clean header
    # of it written in this boot (then nothing needs folding).
    var epoch: UInt64
    var clean: Bool

    def __init__(out self, *, var trusted: CellSet, var untrusted: CellSet, snapshot: Snapshot, trust: Trust):
        self.trusted = trusted^
        self.untrusted = untrusted^
        self.last_use = snapshot.last_use
        self.trust = trust
        self.records = 0
        self.tail_bytes = 0
        self.epoch = snapshot.epoch
        self.clean = False


@fieldwise_init
struct _ReplayOutcome(Movable):
    """A replay's state, or why the files are discarded (`discard` set)."""

    var replayed: Optional[_Replayed]
    var discard: Optional[DiscardReason]


def _equal_boots(a: Optional[BootId], b: Optional[BootId]) -> Bool:
    """Whether two boot fields are equal: both unknown, or both the same
    id."""
    if not a:
        return not b
    if not b:
        return False
    return a.value() == b.value()


def _replay(snapshot: Snapshot, image: JournalImage, boot: Optional[BootId]) -> _ReplayOutcome:
    """Replays `snapshot` and the journal `image` for an open in boot
    `boot`."""
    var cells = snapshot.present.cell_count()
    var snap_trusted = same_boot(snapshot.boot, boot)
    var trusted = CellSet(cells)
    var untrusted = snapshot.recheck.copy()
    var present = snapshot.present.members()
    for i in range(len(present)):
        if snap_trusted:
            trusted.insert(present[i])
        else:
            untrusted.insert(present[i])
    var trust = Trust.SAME_BOOT if snap_trusted else Trust.RECHECK
    var replayed = _Replayed(trusted=trusted^, untrusted=untrusted^, snapshot=snapshot, trust=trust)
    replayed.tail_bytes = image.tail_len
    if not image.header:
        return _ReplayOutcome(replayed^, None)
    var header = image.header.value().copy()
    if header.epoch > snapshot.epoch:
        return _ReplayOutcome(None, DiscardReason.journal_ahead(header.epoch, snapshot.epoch))
    var replay_records = header.epoch == snapshot.epoch
    if replay_records:
        if image.unknown:
            return _ReplayOutcome(None, DiscardReason.unknown_record(image.unknown.value()))
        replayed.clean = (
            snap_trusted
            and _equal_boots(header.boot, snapshot.boot)
            and len(image.records) == 0
            and image.tail_len == 0
        )
    var journal_trusted = same_boot(header.boot, boot)
    if replay_records and len(image.records) > 0 and not journal_trusted:
        replayed.trust = Trust.RECHECK
    if not replay_records:
        return _ReplayOutcome(replayed^, None)
    for i in range(len(image.records)):
        var r = image.records[i]
        if r.run.end() > UInt64(cells):
            return _ReplayOutcome(None, DiscardReason.run_outside_pack(r.run))
        for c in range(Int(r.run.first), Int(r.run.end())):
            var cell = UInt32(c)
            if r.kind == RecordKind.ADD and journal_trusted:
                replayed.trusted.insert(cell)
                replayed.untrusted.remove(cell)
            elif r.kind == RecordKind.ADD:
                replayed.untrusted.insert(cell)
                replayed.trusted.remove(cell)
            else:
                replayed.trusted.remove(cell)
                replayed.untrusted.remove(cell)
    replayed.records = UInt32(len(image.records))
    return _ReplayOutcome(replayed^, None)
