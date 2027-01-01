# =============================================================================
# budget.mojo: the flow control of the fill: a fixed number of permits.
#
# The port of the Rust release's `FetchBudget` (crates/tierstore/src/server/
# local_cache/large/fetch_budget.rs) for a store that is not a drive: every
# GET takes one permit, the permits are the GETs that may run at once, and
# nothing else bounds them. The fetch engine never waits for a permit: it asks
# again for each asker, and this budget says which asker is next, as the Rust
# one wakes its waiters:
#
#   - an asker finds permits free only when nobody waits (a permit given back
#     goes to a waiter first);
#   - the waiters are in the order of their class (demand, then prepare, then
#     background), the oldest of a class first;
#   - a part of several permits that does not fit the permits free keeps the
#     head of the queue, so no worse class passes it, and its charge is never
#     more than the whole budget.
#
# The budget learns nothing from what a response showed (`observe` is empty),
# and keeps nothing of a slow spell. The part size is the design's size of
# the pack's size class: 32 MiB up to 512 MiB, 64 MiB above.
# =============================================================================

from tierstore_fetch import Budget, Charge, Class, Observation, Permit, size_class

comptime _MIB = UInt64(1) << 20


@fieldwise_init
struct _Waiter(Copyable, Movable):
    """An asker not yet given its permits."""

    var asker: UInt64
    var rank: Int
    var parts: Int


struct FillBudget(Budget, Movable):
    """`permits` GETs at once (module header)."""

    var _total: Int
    var _free: Int
    var _next_id: UInt64
    var _waiting: List[_Waiter]

    def __init__(out self, permits: Int):
        """A budget of `permits` permits (at least one)."""
        self._total = max(permits, 1)
        self._free = self._total
        self._next_id = 0
        self._waiting = List[_Waiter]()

    def total(self) -> Int:
        """The permits the budget has."""
        return self._total

    def free(self) -> Int:
        """The permits not given now."""
        return self._free

    def waiting(self) -> Int:
        """The askers waiting for permits now."""
        return len(self._waiting)

    def acquire(mut self, asker: UInt64, charge: Charge) -> Optional[Permit]:
        var parts = min(max(Int(charge.parts), 1), self._total)
        var at = -1
        for k in range(len(self._waiting)):
            if self._waiting[k].asker == asker:
                at = k
                break
        if at < 0:
            if len(self._waiting) == 0 and parts <= self._free:
                return self._grant(parts)
            self._waiting.append(_Waiter(asker, charge.class_.index(), parts))
            at = len(self._waiting) - 1
        if self._first() != at or parts > self._free:
            return None
        _ = self._waiting.pop(at)
        return self._grant(parts)

    def release(mut self, permit: Permit):
        self._free = min(self._free + Int(permit.count), self._total)

    def observe(mut self, observation: Observation):
        pass

    def part_size(self, pack_size: UInt64) -> UInt64:
        if size_class(pack_size) < 2:
            return 32 * _MIB
        return 64 * _MIB

    def _first(self) -> Int:
        """The waiter that goes first: the best class, the oldest of it."""
        var best = 0
        for k in range(1, len(self._waiting)):
            if self._waiting[k].rank < self._waiting[best].rank:
                best = k
        return best

    def _grant(mut self, parts: Int) -> Permit:
        self._free -= parts
        self._next_id += 1
        return Permit(self._next_id, UInt32(parts))
