# =============================================================================
# entry.mojo: the engine's view of a pack's cache entry.
#
# A port of the parts of crates/tierstore-fetch-api/src/entry.rs the engine
# calls under its lock: the state of a cell, the claims a fill makes and gives
# up, marking a cell bad, settling a `recheck` or `bad` cell, and the holds
# of the entry. Opening an entry, publishing a cell's bytes and reading a
# cell back are file I/O: the engine asks its caller for them (action.mojo).
# =============================================================================

from tierstore_cache import CellState, HolderId

comptime SETTLE_RECHECK_OK = UInt8(0)
"""A `recheck` cell's bytes matched: it is `present`."""
comptime SETTLE_RECHECK_FAILED = UInt8(1)
"""A `recheck` cell's bytes did not match: it is `absent`."""
comptime SETTLE_EXPIRE_BAD = UInt8(2)
"""A `bad` cell's time is up: it is `absent`."""

comptime FILL_HOLDER = HolderId(UInt64.MAX)
"""The holder a fill holds its entry under, apart from the holders of the
read path (sessions count up from 2^32, the S3 front is 1)."""


trait Entry(Copyable, Movable, Deinitable):
    """One pack's entry, as the engine sees it. A value of the trait is a
    handle: its copies are the same entry."""

    def cell_state(self, cell: UInt32) -> Optional[CellState]:
        """The state of `cell`; none past the pack or for a byte that names
        no state."""
        ...

    def claim(mut self, cell: UInt32) -> Bool:
        """`absent` to `claimed`: whether this claim won the cell."""
        ...

    def abandon(mut self, cell: UInt32):
        """`claimed` to `absent`: the fill gave the cell up."""
        ...

    def mark_bad(mut self, cell: UInt32):
        """`claimed` to `bad`: the cell's bytes failed twice."""
        ...

    def settle(mut self, cell: UInt32, how: UInt8) -> Bool:
        """One of `SETTLE_*`: whether the cell was in the state it names."""
        ...

    def hold(mut self, holder: HolderId):
        """`holder` holds the entry once more: no removal takes it."""
        ...

    def release(mut self, holder: HolderId) -> Bool:
        """`holder` lets go of one hold; whether it held one."""
        ...
