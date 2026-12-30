# =============================================================================
# route.mojo: which copy of a location serves a part (4.6, 10.6).
#
# A port of crates/tierstore-fetch/src/route.rs: the first choice, the
# alternative a retry goes to, and whether a demand part may be hedged. Pure:
# a location, the copies the fill excluded (by index), what the devices last
# said, and the time. The Rust `Routing` view is here three functions of the
# same arguments.
#
# - First choice: healthy before unhealthy (a device `stalled`, `failed`,
#   `down`, `suspect`, `out` or `indexing`, or one that answered `503` within
#   the busy window, is unhealthy), then a promoted copy, then hot copies,
#   then cold extents, then a degraded read; among equals the lowest
#   advertised queue wait, then the location's order.
# - Alternative (a retry): the same order among sources on another device;
#   else the first choice (the same source on a fresh connection).
# - Hedge (only `demand`): another hot copy whose advertised queue wait is not
#   longer than the current device's, or, for a cold range of at most
#   `degraded_max`, a degraded read whose source drives each advertise no
#   queued request; never when the current device is in a decrease state, and
#   never to an unhealthy device or the current one.
# =============================================================================

from .upstream import (
    DRIVE_DRAIN,
    DRIVE_UP,
    DeviceRef,
    DriveSignals,
    Location,
    SOURCE_COLD,
    SOURCE_DEGRADED,
    SOURCE_HOT,
    SOURCE_HOT_CLEAN,
    Source,
)


@fieldwise_init
struct DeviceInfo(Copyable, ImplicitlyCopyable, Movable):
    """What the engine last learned about one device: its queue wait, its
    drive's queue length and state (each when said), and until when it is in
    a decrease state (it answered `503`)."""

    var queue_wait_ms: Optional[UInt32]
    var drive_queue: Optional[UInt32]
    var state: Optional[UInt8]
    var busy_until: UInt64

    @staticmethod
    def unheard() -> DeviceInfo:
        """A device nothing was heard from."""
        return DeviceInfo(Optional[UInt32](), Optional[UInt32](), Optional[UInt8](), 0)


struct DeviceBook(Copyable, Movable):
    """What the engine knows of every device it has heard from."""

    var _devices: List[DeviceRef]
    var _infos: List[DeviceInfo]

    def __init__(out self):
        """A book that has heard from no device."""
        self._devices = List[DeviceRef]()
        self._infos = List[DeviceInfo]()

    def _index(mut self, device: DeviceRef) -> Int:
        for i in range(len(self._devices)):
            if self._devices[i] == device:
                return i
        self._devices.append(device)
        self._infos.append(DeviceInfo.unheard())
        return len(self._devices) - 1

    def signals(mut self, device: DeviceRef, s: DriveSignals):
        """Takes in a response's or a ping's signals; a field the answer
        left out keeps its value."""
        var i = self._index(device)
        if s.queue_wait_ms:
            self._infos[i].queue_wait_ms = s.queue_wait_ms
        if s.drive_queue:
            self._infos[i].drive_queue = s.drive_queue
        if s.drive_state:
            self._infos[i].state = s.drive_state

    def busy(mut self, device: DeviceRef, until: UInt64):
        """`device` answered `503`: in a decrease state until `until` (never
        moved back)."""
        var i = self._index(device)
        if until > self._infos[i].busy_until:
            self._infos[i].busy_until = until

    def get(self, device: DeviceRef) -> DeviceInfo:
        """What is known of `device`."""
        for i in range(len(self._devices)):
            if self._devices[i] == device:
                return self._infos[i]
        return DeviceInfo.unheard()

    def healthy(self, device: DeviceRef, now: UInt64) -> Bool:
        """Whether `device` serves reads (state unknown, `up` or `drain`) and
        is not in a decrease state at `now`."""
        var d = self.get(device)
        var state_ok = True
        if d.state:
            var s = d.state.value()
            state_ok = s == DRIVE_UP or s == DRIVE_DRAIN
        return state_ok and d.busy_until <= now

    def decreasing(self, device: DeviceRef, now: UInt64) -> Bool:
        """Whether `device` is in a decrease state at `now`."""
        return self.get(device).busy_until > now


def tier(kind: UInt8) -> UInt8:
    """The rank of a source kind: promoted 0, hot 1, cold 2, degraded 3."""
    if kind == SOURCE_HOT_CLEAN:
        return 0
    if kind == SOURCE_HOT:
        return 1
    if kind == SOURCE_COLD:
        return 2
    return 3


def covers(source: Source, offset: UInt64) -> Bool:
    """Whether `source` holds byte `offset` of the object."""
    var end = source.extent.end()
    var last = end.value() if end else UInt64.MAX
    return source.extent.offset <= offset and offset < last


def _excluded(excluded: List[Int], i: Int) -> Bool:
    for j in range(len(excluded)):
        if excluded[j] == i:
            return True
    return False


def _better(
    location: Location, book: DeviceBook, now: UInt64, a: Int, b: Int
) -> Bool:
    """Whether source `a` goes before source `b`: healthy, tier, queue wait,
    then index."""
    var sa = location.sources[a].copy()
    var sb = location.sources[b].copy()
    var ua = not book.healthy(sa.device, now)
    var ub = not book.healthy(sb.device, now)
    if ua != ub:
        return not ua
    var ta = tier(sa.kind)
    var tb = tier(sb.kind)
    if ta != tb:
        return ta < tb
    var wa = book.get(sa.device).queue_wait_ms
    var wb = book.get(sb.device).queue_wait_ms
    var va = wa.value() if wa else UInt32(0)
    var vb = wb.value() if wb else UInt32(0)
    if va != vb:
        return va < vb
    return a < b


def _best(location: Location, book: DeviceBook, now: UInt64, candidates: List[Int]) -> Optional[Int]:
    if len(candidates) == 0:
        return None
    var best = candidates[0]
    for k in range(1, len(candidates)):
        if _better(location, book, now, candidates[k], best):
            best = candidates[k]
    return best


def _candidates(location: Location, excluded: List[Int], offset: UInt64) -> List[Int]:
    var out = List[Int]()
    for i in range(len(location.sources)):
        if not _excluded(excluded, i) and covers(location.sources[i], offset):
            out.append(i)
    return out^


def first_choice(
    location: Location, excluded: List[Int], book: DeviceBook, now: UInt64, offset: UInt64
) -> Optional[Int]:
    """The first choice for a part starting at `offset`: the index of its
    source, or none when no copy that is not excluded holds the byte."""
    return _best(location, book, now, _candidates(location, excluded, offset))


def alternative(
    location: Location,
    excluded: List[Int],
    book: DeviceBook,
    now: UInt64,
    offset: UInt64,
    failed: DeviceRef,
) -> Optional[Int]:
    """The source a retry of a part at `offset` goes to after a failure on
    `failed`: another device's, else the first choice (`failed` itself, on a
    fresh connection, when it is still a candidate)."""
    var all = _candidates(location, excluded, offset)
    var other = List[Int]()
    for k in range(len(all)):
        if location.sources[all[k]].device != failed:
            other.append(all[k])
    var best = _best(location, book, now, other)
    if best:
        return best
    return _best(location, book, now, all)


def hedge_target(
    location: Location,
    excluded: List[Int],
    book: DeviceBook,
    now: UInt64,
    offset: UInt64,
    length: UInt64,
    current: Source,
    degraded_max: UInt64,
) -> Optional[Int]:
    """The source a hedge of a demand part of `length` bytes at `offset`, now
    served by `current`, goes to, if the rules of 4.6 allow one."""
    if book.decreasing(current.device, now):
        return None
    var cw = book.get(current.device).queue_wait_ms
    var current_wait = cw.value() if cw else UInt32(0)
    var all = _candidates(location, excluded, offset)
    var fit = List[Int]()
    for k in range(len(all)):
        var s = location.sources[all[k]].copy()
        var d = book.get(s.device)
        var allowed = False
        if s.kind == SOURCE_HOT or s.kind == SOURCE_HOT_CLEAN:
            var w = d.queue_wait_ms.value() if d.queue_wait_ms else UInt32(0)
            allowed = current.is_hot() and w <= current_wait
        elif s.kind == SOURCE_DEGRADED:
            var idle = True
            for j in range(len(s.sources)):
                var q = book.get(s.sources[j]).drive_queue
                if not q or q.value() != 0:
                    idle = False
            allowed = current.kind == SOURCE_COLD and length <= degraded_max and idle
        if allowed and s.device != current.device and book.healthy(s.device, now):
            fit.append(all[k])
    return _best(location, book, now, fit)
