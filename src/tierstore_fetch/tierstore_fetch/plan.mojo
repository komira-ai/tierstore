# =============================================================================
# plan.mojo: the part plan of one fill (4.4): which cells each part covers.
#
# A port of crates/tierstore-fetch/src/plan.rs. Pure: sizes in, cell ranges
# out.
#
# - A pack of at most `small_pack_max` bytes: the first-touch cells (at least
#   `first_piece_min_cells`, at most `first_piece_max_cells`), then one part
#   for the rest after them and one for the cells before them.
# - A larger pack: the steady grid is anchored at offset 0 with pitch `P`.
#   The ramp covers `[first-touch cell, next grid boundary)` in doubling
#   pieces from `ramp_first_cells`, capped at `P/2`, the last trimmed to the
#   boundary; every later part is a whole grid part (the last one trimmed at
#   the pack's end), and the cells before the first touch are whole grid
#   parts plus the head of the first-touch cell's grid part.
# - Parts are also cut at the given cells (a chain's block extents), so no
#   part crosses one.
# =============================================================================

from tierstore_cache import CELL_BYTES
from tierstore_cache.cells import CELL_SHIFT

from .config import EngineConfig


@fieldwise_init
struct Piece(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """Cells `first` to `end - 1` of a pack: one part of the plan."""

    var first: UInt32
    var end: UInt32

    def cells(self) -> UInt32:
        """The number of cells."""
        return self.end - self.first

    def __eq__(self, other: Piece) -> Bool:
        return self.first == other.first and self.end == other.end

    def __ne__(self, other: Piece) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """`first..end`."""
        writer.write(self.first, "..", self.end)


@fieldwise_init
struct PlanInput(Copyable, ImplicitlyCopyable, Movable):
    """What a plan is made from: the pack's size, the part size `P` (rounded
    down to whole cells, at least one), and the first cell anyone asked for
    with the cells of that request."""

    var pack_size: UInt64
    var part_size: UInt64
    var first_touch: UInt32
    var first_touch_cells: UInt32


def cell_count(size: UInt64) -> Optional[UInt32]:
    """The cells of a pack of `size` bytes, or none past `UInt32.MAX`
    cells."""
    var whole = size >> UInt64(CELL_SHIFT)
    if size & (CELL_BYTES - 1) != 0:
        whole += 1
    if whole > UInt64(UInt32.MAX):
        return None
    return UInt32(whole)


def size_class(pack_size: UInt64) -> UInt8:
    """The size class of a pack for the budget's signals: 0 up to 32 MiB, 1
    up to 512 MiB, 2 above."""
    if pack_size <= 32 * CELL_BYTES:
        return 0
    if pack_size <= 512 * CELL_BYTES:
        return 1
    return 2


def _push(mut pieces: List[Piece], first: UInt32, end: UInt32):
    if first < end:
        pieces.append(Piece(first, end))


def _min(a: UInt32, b: UInt32) -> UInt32:
    return a if a < b else b


def _sat_add(a: UInt32, b: UInt32) -> UInt32:
    if b > UInt32.MAX - a:
        return UInt32.MAX
    return a + b


def _small(config: EngineConfig, n: UInt32, ft: UInt32, touched: UInt32) -> List[Piece]:
    var cells = touched
    if cells > config.first_piece_max_cells:
        cells = config.first_piece_max_cells
    if cells < config.first_piece_min_cells:
        cells = config.first_piece_min_cells
    var end = _min(_sat_add(ft, cells), n)
    var pieces = List[Piece]()
    _push(pieces, 0, ft)
    _push(pieces, ft, end)
    _push(pieces, end, n)
    return pieces^


def _large(config: EngineConfig, n: UInt32, ft: UInt32, p: UInt32) -> List[Piece]:
    var pieces = List[Piece]()
    var grid_start = ft // p * p
    var boundary = _min(_sat_add(grid_start, p), n)
    # Before the first touch: whole grid parts, then the head of the first
    # touch's grid part.
    var at = UInt32(0)
    while at < grid_start:
        _push(pieces, at, at + p)
        at += p
    _push(pieces, grid_start, ft)
    # The ramp, relative to the grid.
    var cap = p // 2
    if cap < 1:
        cap = 1
    var size = config.ramp_first_cells
    if size < 1:
        size = 1
    at = ft
    while at < boundary:
        var step = _min(_min(size, cap), boundary - at)
        _push(pieces, at, at + step)
        at += step
        if size > UInt32.MAX // 2:
            size = UInt32.MAX
        else:
            size *= 2
    # Whole grid parts to the end.
    at = boundary
    while at < n:
        var end = _min(_sat_add(at, p), n)
        _push(pieces, at, end)
        at = end
    return pieces^


def _sorted(var cells: List[UInt32]) -> List[UInt32]:
    sort(cells)
    return cells^


def _cut(pieces: List[Piece], cuts: List[UInt32]) -> List[Piece]:
    var sorted = _sorted(cuts.copy())
    var out = List[Piece]()
    for i in range(len(pieces)):
        var piece = pieces[i]
        var first = piece.first
        for j in range(len(sorted)):
            var c = sorted[j]
            if c > piece.first and c < piece.end and c > first:
                _push(out, first, c)
                first = c
        _push(out, first, piece.end)
    return out^


def plan(config: EngineConfig, input: PlanInput, cuts: List[UInt32]) -> List[Piece]:
    """The plan: pieces sorted by first cell, disjoint, covering every cell
    of the pack, and cut at every cell of `cuts` (the extents of a chain's
    blocks; any order)."""
    var count = cell_count(input.pack_size)
    var n = count.value() if count else UInt32.MAX
    if n == 0:
        return List[Piece]()
    var ft = _min(input.first_touch, n - 1)
    var pieces: List[Piece]
    if input.pack_size <= config.small_pack_max:
        pieces = _small(config, n, ft, input.first_touch_cells)
    else:
        var cells = input.part_size >> UInt64(CELL_SHIFT)
        var p = UInt32(cells) if cells <= UInt64(UInt32.MAX) else UInt32.MAX
        if p < 1:
            p = 1
        pieces = _large(config, n, ft, p)
    # Sorted by first cell as they are made (`_small` and `_large` push them
    # in order, and `_cut` splits each in place), which the Rust plan's
    # `sort_unstable` makes sure of.
    return _cut(pieces, cuts)


def piece_of(pieces: List[Piece], cell: UInt32) -> Optional[Int]:
    """The index of the piece that holds `cell` in a plan made by `plan`, or
    none past the pack."""
    for i in range(len(pieces)):
        if pieces[i].end > cell:
            if pieces[i].first <= cell:
                return i
            return None
    return None
