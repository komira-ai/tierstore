# =============================================================================
# wants.mojo: the bound on the cells the fills of a node want at once.
#
# A port of crates/tierstore-fetch/src/wants.rs: a want of a cell holds one
# slot from when the engine takes it until the cell is present or the want
# fails. A `demand` want always takes its slot (a reader waits on it); a
# `prepare` or `background` want at the limit is declined, and the asker comes
# back later.
# =============================================================================

from .ids import Class

comptime MOST_WANTS = UInt64(4_194_304)
"""The default most cells wanted at once: 4 TiB of 1 MiB cells, so a
prepare of a whole tree of that size is not cut."""


struct WantBook(Copyable, Movable):
    """The wants held now, the limit, and the wants declined."""

    var _limit: UInt64
    var _held: UInt64
    var _declined: UInt64

    def __init__(out self, limit: UInt64):
        """A book of `limit` wants, none held."""
        self._limit = limit
        self._held = 0
        self._declined = 0

    def admit(mut self, class_: Class) -> Bool:
        """Takes one want of `class_`: false (and counted declined) for a
        non-demand want at the limit."""
        if class_ != Class.DEMAND and self._held >= self._limit:
            self._declined += 1
            return False
        self._held += 1
        return True

    def release(mut self, n: UInt64):
        """Gives back `n` wants (at most those held)."""
        self._held = self._held - n if n <= self._held else 0

    def held(self) -> UInt64:
        """The wants held now."""
        return self._held

    def limit(self) -> UInt64:
        """The limit."""
        return self._limit

    def declined(self) -> UInt64:
        """The wants declined so far."""
        return self._declined
