# =============================================================================
# entry.mojo: a pack's cache entry as the fetch engine sees it.
#
# `FillEntry` is the engine's `Entry` over a `PackEntry` of tierstore_cache
# (the real files of `packs-v2/`): a handle, whose copies are the one entry
# (an `ArcPointer`), whose methods do not raise (an error of the entry is the
# answer "no": a cell that cannot be claimed is not won, a state that cannot
# be read is none).
#
# Only the engine thread of the fill calls an entry's methods, so the
# entry's own rule (one call at a time) holds. The files are not read through
# it: the client reads the bytes of a ready range from the `.pack` file by its
# path.
#
# `settle` is the move out of `recheck` and `bad`. A `PackEntry` has no
# `recheck` cell (that state comes from a journal's replay, and the fill has
# no journal: nothing survives a restart) and a `bad` cell only after a
# digest check failed twice (the fill is given no digests): `settle` answers
# that the cell is not in the state it names.
# =============================================================================

from std.memory import ArcPointer

from tierstore_cache import CellState, HolderId, PackEntry
from tierstore_fetch import Entry


struct FillEntry(Entry, Copyable, Movable):
    """The engine's handle on a `PackEntry` (module header)."""

    var _entry: ArcPointer[PackEntry]

    def __init__(out self, entry: ArcPointer[PackEntry]):
        """A handle on `entry`."""
        self._entry = entry.copy()

    def __init__(out self, *, copy: Self):
        self._entry = copy._entry.copy()

    def cell_state(self, cell: UInt32) -> Optional[CellState]:
        try:
            return Optional[CellState](self._entry[].state(cell))
        except:
            return Optional[CellState]()

    def claim(mut self, cell: UInt32) -> Bool:
        try:
            return self._entry[].claim(cell)
        except:
            return False

    def abandon(mut self, cell: UInt32):
        try:
            _ = self._entry[].abandon(cell)
        except:
            pass

    def mark_bad(mut self, cell: UInt32):
        try:
            _ = self._entry[].mark_bad(cell)
        except:
            pass

    def settle(mut self, cell: UInt32, how: UInt8) -> Bool:
        return False

    def hold(mut self, holder: HolderId):
        self._entry[].hold(holder)

    def release(mut self, holder: HolderId) -> Bool:
        try:
            return self._entry[].release(holder)
        except:
            return False
