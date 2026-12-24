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
# `recheck` (bytes of an earlier boot, step T7) and `evicting` (step T8) come
# with the steps that make them. Only a `present` cell is read.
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
        """The state's name: `absent`, `claimed`, `present` or `bad`."""
        if self == CellState.CLAIMED:
            writer.write("claimed")
        elif self == CellState.PRESENT:
            writer.write("present")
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
