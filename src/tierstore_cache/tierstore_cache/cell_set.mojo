# =============================================================================
# cell_set.mojo: sets of the cells of one pack, and the runs a journal record
# names (the Rust release's `CellSet` and `runs_of`,
# crates/tierstore-journal/src/cells.rs, and `CellRun`,
# crates/tierstore-fetch-api/src/ids.rs).
#
# A set is a bitmap of one bit per cell of the pack, the least significant
# bit of byte 0 first: the form the snapshot stores (journal_format.mojo). Its
# size is fixed when it is made, from the pack's cell count; a cell outside
# the pack is never in it.
# =============================================================================


@fieldwise_init
struct CellRun(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """The cells `first` to `first + count - 1`."""

    var first: UInt32
    var count: UInt32

    def end(self) -> UInt64:
        """One past the run's last cell."""
        return UInt64(self.first) + UInt64(self.count)

    def __eq__(self, other: CellRun) -> Bool:
        return self.first == other.first and self.count == other.count

    def __ne__(self, other: CellRun) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """`first+count`, as `1+2`."""
        writer.write(self.first, "+", self.count)


struct CellSet(Copyable, Equatable, Movable, Writable):
    """A set of the cells of a pack of `cell_count()` cells."""

    var _cells: UInt32
    var _bits: List[UInt8]

    def __init__(out self, cells: UInt32):
        """The empty set of a pack of `cells` cells."""
        self._cells = cells
        self._bits = List[UInt8](length=CellSet.bytes_for(cells), fill=UInt8(0))

    @staticmethod
    def bytes_for(cells: UInt32) -> Int:
        """The bytes of the bitmap of `cells` cells."""
        return Int((UInt64(cells) + 7) // 8)

    @staticmethod
    def from_bits(cells: UInt32, bits: Span[UInt8, _]) -> Optional[CellSet]:
        """The set the bitmap `bits` of `cells` cells holds, or none when the
        bitmap is not `bytes_for(cells)` bytes or sets a bit past the last
        cell."""
        if len(bits) != CellSet.bytes_for(cells):
            return None
        var spare = (8 - Int(cells % 8)) % 8
        if spare != 0 and len(bits) > 0:
            if bits[len(bits) - 1] >> UInt8(8 - spare) != 0:
                return None
        var set = CellSet(cells)
        for i in range(len(bits)):
            set._bits[i] = bits[i]
        return set^

    def bits(self) -> List[UInt8]:
        """The bitmap, a copy."""
        return self._bits.copy()

    def cell_count(self) -> UInt32:
        """The pack's cell count."""
        return self._cells

    def contains(self, cell: UInt32) -> Bool:
        """Whether `cell` is in the set; a cell outside the pack never is."""
        if cell >= self._cells:
            return False
        return self._bits[Int(cell // 8)] & (UInt8(1) << UInt8(cell % 8)) != 0

    def insert(mut self, cell: UInt32):
        """Adds `cell`; a cell outside the pack is ignored."""
        if cell < self._cells:
            self._bits[Int(cell // 8)] |= UInt8(1) << UInt8(cell % 8)

    def remove(mut self, cell: UInt32):
        """Removes `cell`."""
        if cell < self._cells:
            self._bits[Int(cell // 8)] &= ~(UInt8(1) << UInt8(cell % 8))

    def clear(mut self):
        """Removes every cell."""
        for i in range(len(self._bits)):
            self._bits[i] = 0

    def members(self) -> List[UInt32]:
        """The cells of the set, ascending."""
        var out = List[UInt32]()
        for byte in range(len(self._bits)):
            var b = self._bits[byte]
            if b == 0:
                continue
            for bit in range(8):
                if b & (UInt8(1) << UInt8(bit)) != 0:
                    out.append(UInt32(byte * 8 + bit))
        return out^

    def count(self) -> UInt32:
        """The number of cells in the set."""
        var n = UInt32(0)
        for i in range(len(self._bits)):
            var b = self._bits[i]
            while b != 0:
                n += UInt32(b & 1)
                b >>= 1
        return n

    def is_empty(self) -> Bool:
        """Whether no cell is in the set."""
        for i in range(len(self._bits)):
            if self._bits[i] != 0:
                return False
        return True

    def __eq__(self, other: CellSet) -> Bool:
        if self._cells != other._cells:
            return False
        for i in range(len(self._bits)):
            if self._bits[i] != other._bits[i]:
                return False
        return True

    def __ne__(self, other: CellSet) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """The members, as `{0, 3, 9}`."""
        var cells = self.members()
        writer.write("{")
        for i in range(len(cells)):
            if i > 0:
                writer.write(", ")
            writer.write(cells[i])
        writer.write("}")


def runs_of(cells: List[UInt32]) -> List[CellRun]:
    """The contiguous runs of `cells`, which should be ascending: one run per
    maximal sequence of consecutive cells; a repeated cell joins its run, and
    a cell below its predecessor starts a run of its own."""
    var runs = List[CellRun]()
    for i in range(len(cells)):
        var c = cells[i]
        if len(runs) > 0:
            var last = runs[len(runs) - 1]
            if last.end() == UInt64(c):
                runs[len(runs) - 1] = CellRun(last.first, last.count + 1)
                continue
            if c >= last.first and UInt64(c) < last.end():
                continue
        runs.append(CellRun(c, UInt32(1)))
    return runs^
