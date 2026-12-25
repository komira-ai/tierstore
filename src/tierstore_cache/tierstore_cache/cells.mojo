# =============================================================================
# cells.mojo: the cells of a pack and the states of a cell.
#
# A pack is cut into cells of 1 MiB from its start; the last cell has what is
# left (at least 1 byte). Cell n is the bytes from n MiB of the data file. A
# pack has at most UInt32.MAX cells (the Rust release's `StatePageLayout::
# for_pack`); a larger one is refused before any file is made.
#
# A cell's state has the numbers of the Rust release's `CellState`
# (crates/tierstore-fetch-api/src/cell.rs), so a log or a metric reads the
# same from either release. This step reaches four of them:
#
#   absent  -> claimed   a fill claims the cell (`PackEntry.claim`)
#   claimed -> absent    the fill gave up (`abandon`)
#   claimed -> present   the fill's bytes are written (`publish`)
#   claimed -> bad       the bytes failed their check (`mark_bad`)
#
# The journal (step T7, entry_journal.mojo) adds `recheck` (bytes on disk
# from another boot, re-hashed before they are served) and `evicting` (the
# evictor owns the cell), and the cell byte (`CellByte`): the state in the low
# 3 bits and `durable` in bit 7, set once the batch `fdatasync` covered the
# cell. `Transition` is the Rust release's table of the moves a CAS of the
# byte may make. A `PackEntry` holds the four states of step T6; only a
# `present` cell is read.
# =============================================================================

comptime CELL_SHIFT = 20
comptime CELL_BYTES = UInt64(1) << UInt64(CELL_SHIFT)
comptime MAX_CELLS = UInt64(4294967295)


struct CellState(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """The state of one cell."""

    var _bits: UInt8

    comptime ABSENT = CellState(bits=UInt8(0))
    comptime CLAIMED = CellState(bits=UInt8(1))
    comptime PRESENT = CellState(bits=UInt8(2))
    comptime RECHECK = CellState(bits=UInt8(3))
    comptime EVICTING = CellState(bits=UInt8(4))
    comptime BAD = CellState(bits=UInt8(5))

    def __init__(out self, *, bits: UInt8):
        self._bits = bits

    def bits(self) -> UInt8:
        """The state's number, the Rust release's `CellState::bits`."""
        return self._bits

    def __eq__(self, other: CellState) -> Bool:
        return self._bits == other._bits

    def __ne__(self, other: CellState) -> Bool:
        return self._bits != other._bits

    def write_to[W: Writer](self, mut writer: W):
        """The state's name: `absent`, `claimed`, `present`, `recheck`,
        `evicting` or `bad`."""
        if self == CellState.CLAIMED:
            writer.write("claimed")
        elif self == CellState.PRESENT:
            writer.write("present")
        elif self == CellState.RECHECK:
            writer.write("recheck")
        elif self == CellState.EVICTING:
            writer.write("evicting")
        elif self == CellState.BAD:
            writer.write("bad")
        else:
            writer.write("absent")


def cell_count(size: UInt64) -> UInt64:
    """The cells of a pack of `size` bytes: `size` in MiB, rounded up."""
    var whole = size >> UInt64(CELL_SHIFT)
    if size & (CELL_BYTES - 1) != 0:
        return whole + 1
    return whole


# The bit of the cell byte that says the cell's bytes are durable.
comptime DURABLE_BIT = UInt8(0x80)
# The bits of the cell byte that hold the state.
comptime STATE_MASK = UInt8(0x07)


def _hex_digit(n: UInt8) -> String:
    """The lowercase hex digit of `n` (0 to 15)."""
    if n < 10:
        return chr(Int(n) + 48)
    return chr(Int(n) + 87)


struct CellByte(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """One cell's byte: its state in the low 3 bits and `durable` in bit 7
    (the Rust release's `CellByte`). Bits 3 to 6 are 0 in every byte this
    release writes; a byte with any of them set is no state of this one."""

    var value: UInt8

    def __init__(out self, value: UInt8):
        self.value = value

    @staticmethod
    def of(state: CellState, durable: Bool) -> CellByte:
        """The byte of `state`, with the `durable` bit when `durable`."""
        if durable:
            return CellByte(state.bits() | DURABLE_BIT)
        return CellByte(state.bits())

    def state(self) -> Optional[CellState]:
        """The cell's state, or none for a byte whose state bits are 6 or 7
        or that has any of bits 3 to 6 set."""
        var bits = self.value & ~DURABLE_BIT
        if bits > UInt8(5):
            return None
        return CellState(bits=bits)

    def durable(self) -> Bool:
        """Whether the `durable` bit is set."""
        return self.value & DURABLE_BIT != 0

    def servable(self) -> Bool:
        """Whether the cell may be served: `present`, durable or not."""
        return self.value & ~DURABLE_BIT == CellState.PRESENT.bits()

    def __eq__(self, other: CellByte) -> Bool:
        return self.value == other.value

    def __ne__(self, other: CellByte) -> Bool:
        return self.value != other.value

    def write_to[W: Writer](self, mut writer: W):
        """`<state>`, `<state>+durable`, or the byte in hex when it is no
        state."""
        var state = self.state()
        if not state:
            writer.write("0x", _hex_digit(self.value >> 4), _hex_digit(self.value & 0x0F))
            return
        writer.write(state.value())
        if self.durable():
            writer.write("+durable")


struct Transition(Copyable, Equatable, ImplicitlyCopyable, Movable):
    """A move of a cell's byte that a CAS makes, from a named state (the Rust
    release's `Transition`, crates/tierstore-fetch-api/src/cell.rs)."""

    var _id: UInt8

    # absent -> claimed: a fetch attempt claims the cell.
    comptime CLAIM = Transition(id=UInt8(0))
    # claimed -> absent: the attempt failed.
    comptime ABANDON = Transition(id=UInt8(1))
    # claimed -> present: the verified bytes are written.
    comptime PUBLISH = Transition(id=UInt8(2))
    # claimed -> bad: the second verification failure.
    comptime MARK_BAD = Transition(id=UInt8(3))
    # present -> present + durable: the batch `fdatasync` covered the cell.
    comptime DURABLE = Transition(id=UInt8(4))
    # present -> evicting: the evictor won the cell; `durable` stays.
    comptime BEGIN_EVICT = Transition(id=UInt8(5))
    # evicting -> present: a reader stayed; `durable` stays.
    comptime ABORT_EVICT = Transition(id=UInt8(6))
    # evicting -> absent: punched.
    comptime FINISH_EVICT = Transition(id=UInt8(7))
    # recheck -> present: the re-hash matched.
    comptime RECHECK_OK = Transition(id=UInt8(8))
    # recheck -> absent: the re-hash did not match.
    comptime RECHECK_FAILED = Transition(id=UInt8(9))
    # bad -> absent: the time of a bad cell expired.
    comptime EXPIRE_BAD = Transition(id=UInt8(10))

    def __init__(out self, *, id: UInt8):
        self._id = id

    def __eq__(self, other: Transition) -> Bool:
        return self._id == other._id

    def __ne__(self, other: Transition) -> Bool:
        return self._id != other._id

    def source(self) -> CellState:
        """The state the cell must be in."""
        if self == Transition.CLAIM:
            return CellState.ABSENT
        if self == Transition.ABANDON or self == Transition.PUBLISH or self == Transition.MARK_BAD:
            return CellState.CLAIMED
        if self == Transition.DURABLE or self == Transition.BEGIN_EVICT:
            return CellState.PRESENT
        if self == Transition.ABORT_EVICT or self == Transition.FINISH_EVICT:
            return CellState.EVICTING
        if self == Transition.RECHECK_OK or self == Transition.RECHECK_FAILED:
            return CellState.RECHECK
        return CellState.BAD

    def target(self) -> CellState:
        """The state the cell is in after the move."""
        if self == Transition.CLAIM:
            return CellState.CLAIMED
        if self == Transition.MARK_BAD:
            return CellState.BAD
        if self == Transition.BEGIN_EVICT:
            return CellState.EVICTING
        if (
            self == Transition.PUBLISH
            or self == Transition.DURABLE
            or self == Transition.ABORT_EVICT
            or self == Transition.RECHECK_OK
        ):
            return CellState.PRESENT
        return CellState.ABSENT

    def apply(self, current: CellByte) -> Optional[CellByte]:
        """The byte after the move from `current`, or none when `current` is
        not exactly the source state (with or without `durable`). `DURABLE`
        sets the bit; `BEGIN_EVICT` and `ABORT_EVICT` keep it, so a cell
        whose eviction is aborted is as durable as it was; every other move
        clears it."""
        if current.value & ~DURABLE_BIT != self.source().bits():
            return None
        var durable = False
        if self == Transition.DURABLE:
            durable = True
        elif self == Transition.BEGIN_EVICT or self == Transition.ABORT_EVICT:
            durable = current.durable()
        return CellByte.of(self.target(), durable)
