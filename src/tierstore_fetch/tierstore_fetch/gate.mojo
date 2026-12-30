# =============================================================================
# gate.mojo: a bound on a count shared by the fills of a node, with its
# takers queued by class (4.8).
#
# A port of crates/tierstore-fetch/src/gate.rs with no waiting in it: the
# engine asks (`request`), and a request that does not fit is queued; giving
# room back (`release`) names the queued requests it let in, in order, and
# a queued request can be taken back (`cancel`). A taker of a class waits if
# a taker of its class or a better one is waiting, so a demand request never
# waits behind a prepare or background one, and requests of one class come in
# the order they asked; the head of the best class that does not fit holds
# every class behind it. A gate with nothing taken always lets a request in,
# whatever its size, so the gate never stops every fill.
#
# Two gates of the engine are built on it: the dirty-byte cap (bytes of cells
# handed to publish and not returned) and the slots of the cell buffer pool
# (`CellPool` of pool.rs: one slot per 1 MiB buffer).
# =============================================================================

from .ids import Class


@fieldwise_init
struct Level(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """The level of a gate: taken now, the most taken at once, the total
    ever let in, requests waiting now, and requests that ever waited."""

    var used: UInt64
    var peak: UInt64
    var admitted: UInt64
    var waiting: UInt64
    var waits: UInt64

    def __eq__(self, other: Level) -> Bool:
        return (
            self.used == other.used
            and self.peak == other.peak
            and self.admitted == other.admitted
            and self.waiting == other.waiting
            and self.waits == other.waits
        )

    def __ne__(self, other: Level) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """`used/peak/admitted/waiting/waits`."""
        writer.write(self.used, "/", self.peak, "/", self.admitted, "/", self.waiting, "/", self.waits)


@fieldwise_init
struct _Waiter(Copyable, ImplicitlyCopyable, Movable):
    var id: UInt64
    var need: UInt64


struct Gate(Movable):
    """A bound of `cap` on a shared count."""

    var _cap: UInt64
    var _queues: List[List[_Waiter]]
    var _level: Level

    def __init__(out self, cap: UInt64):
        """An empty gate of `cap`."""
        self._cap = cap
        self._queues = List[List[_Waiter]]()
        for _ in range(3):
            self._queues.append(List[_Waiter]())
        self._level = Level(0, 0, 0, 0, 0)

    def cap(self) -> UInt64:
        """The bound."""
        return self._cap

    def _fits(self, need: UInt64) -> Bool:
        return self._level.used == 0 or (
            need <= self._cap and self._level.used <= self._cap - need
        )

    def _admit(mut self, need: UInt64):
        self._level.used += need
        if self._level.used > self._level.peak:
            self._level.peak = self._level.used
        self._level.admitted += need

    def request(mut self, id: UInt64, class_: Class, need: UInt64) -> Bool:
        """Takes `need` for request `id` of `class_`: true when it is let in
        now; else it is queued, and a later `release` names `id` when it is
        let in."""
        var ahead = False
        for i in range(class_.index() + 1):
            if len(self._queues[i]) > 0:
                ahead = True
                break
        if not ahead and self._fits(need):
            self._admit(need)
            return True
        self._queues[class_.index()].append(_Waiter(id, need))
        self._level.waiting += 1
        self._level.waits += 1
        return False

    def release(mut self, n: UInt64) -> List[UInt64]:
        """Gives back `n` (at most what is taken), and lets in the queued
        requests that now fit, best class first, in order; returns their
        ids, in the order let in."""
        self._level.used = self._level.used - n if n <= self._level.used else 0
        return self._grant()

    def _grant(mut self) -> List[UInt64]:
        var granted = List[UInt64]()
        while True:
            var best = -1
            for i in range(3):
                if len(self._queues[i]) > 0:
                    best = i
                    break
            if best < 0:
                break
            var head = self._queues[best][0]
            if not self._fits(head.need):
                break
            _ = self._queues[best].pop(0)
            self._admit(head.need)
            self._level.waiting -= 1
            granted.append(head.id)
        return granted^

    def cancel(mut self, id: UInt64) -> List[UInt64]:
        """Takes back queued request `id` (none if it is not queued); a head
        that held the others back no longer does, so the ids of the requests
        that are let in by it are returned."""
        for c in range(3):
            for i in range(len(self._queues[c])):
                if self._queues[c][i].id == id:
                    _ = self._queues[c].pop(i)
                    self._level.waiting -= 1
                    return self._grant()
        return List[UInt64]()

    def is_waiting(self, id: UInt64) -> Bool:
        """Whether request `id` is queued."""
        for c in range(3):
            for i in range(len(self._queues[c])):
                if self._queues[c][i].id == id:
                    return True
        return False

    def level(self) -> Level:
        """The gate's level now."""
        return self._level
