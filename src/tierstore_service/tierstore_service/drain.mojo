# =============================================================================
# drain.mojo: the requests a service has taken, and its drain.
#
# The drain of the Rust release (`server/drain.rs`, `server/mod.rs`,
# `crates/tierstore/docs/operations.md`, "Drain and restart") has three
# phases, and so does this one:
#
# 1. serving: the service takes every request, and `/readyz` says ready;
# 2. not ready, from the start of the drain for `server.drain_lb_wait`: the
#    service still takes and serves every request (the load balancer is
#    still moving clients away), and `/readyz` says `draining`;
# 3. settled, from the end of that wait: the listeners are closed, so the
#    kernel refuses a new connection, and no new request is taken; the
#    requests taken before run to their end. The drain ends when the last
#    of them has ended, or at `server.drain_deadline` after the settle,
#    when the requests still running are counted as cut (`Drained`).
#
# A request is taken with `RequestGate.admit`, which answers none once the
# service has settled; the `Admitted` it answers counts the request until it
# is dropped. The count and the settle share one atomic word (the settle is
# its `_CLOSED` bit), so a request is either counted before the settle or
# refused without touching the count: the drain never counts a refused one.
#
# The settle closes the listening sockets (or, when the S3 front borrowed
# them, leaves them for the front to close once its threads have ended:
# listeners.mojo): a connection the kernel had queued and nothing had
# accepted is reset. The Rust release's door first accepts and serves those;
# it is not ported. `DrainRun` moves the phases on the times it is given, so a test
# drives it with a manual clock and reads no time of its own.
# =============================================================================

from std.collections import Optional
from std.memory import ArcPointer

from atomic_alias import AtomicI32
from async_rt.runtime.wake_primitives import wait_on_address, wake_all_by_address

comptime SERVING: Int32 = 0
"""The service takes every request; `/readyz` says ready."""
comptime NOT_READY: Int32 = 1
"""The drain has begun: every request is still taken; `/readyz` says
`draining`."""
comptime SETTLED: Int32 = 2
"""The listeners are closed and no new request is taken."""

comptime NS_PER_MS: UInt64 = 1_000_000

comptime _CLOSED: Int32 = 1 << 30
"""The bit of the request word that the settle sets; below it, the count of
requests taken and not ended."""


struct _GateCell(Movable):
    """What every handle of one gate shares."""

    var phase: AtomicI32
    var requests: AtomicI32
    """The count of requests taken and not ended, with `_CLOSED` set once the
    service has settled."""

    def __init__(out self):
        self.phase = AtomicI32(SERVING)
        self.requests = AtomicI32(Int32(0))


struct Admitted(Movable):
    """One request the service took. Dropping it ends the request."""

    var _cell: ArcPointer[_GateCell]

    def __init__(out self, cell: ArcPointer[_GateCell]):
        self._cell = ArcPointer[_GateCell](copy=cell)

    def __deinit__(deinit self):
        _ = self._cell[].requests.fetch_sub(Int32(1))
        _ = wake_all_by_address(self._cell[].requests)


struct RequestGate(Copyable, Movable):
    """The phase of a service and the requests it has taken; its copies
    share them, so a connection's task holds one and the drain another."""

    var _cell: ArcPointer[_GateCell]

    def __init__(out self):
        """A gate that serves, with no request taken."""
        self._cell = ArcPointer[_GateCell](_GateCell())

    def admit(self) -> Optional[Admitted]:
        """The request, counted until its `Admitted` is dropped, or none once
        the service has settled."""
        var word = self._cell[].requests.load()
        while True:
            if word & _CLOSED != 0:
                return None
            if self._cell[].requests.compare_exchange(word, word + 1):
                return Admitted(self._cell)
            word = self._cell[].requests.load()

    def phase(self) -> Int32:
        """`SERVING`, `NOT_READY` or `SETTLED`."""
        return self._cell[].phase.load()

    def ready(self) -> Bool:
        """What `/readyz` answers: true until the drain begins."""
        return self.phase() == SERVING

    def in_flight(self) -> Int:
        """The requests taken and not ended."""
        return Int(self._cell[].requests.load() & (_CLOSED - 1))

    def begin(self) -> Bool:
        """Begins the drain; true for the call that began it."""
        var serving = SERVING
        return self._cell[].phase.compare_exchange(serving, NOT_READY)

    def settle(self):
        """Takes no new request from now on."""
        self._cell[].phase.store(SETTLED)
        var word = self._cell[].requests.load()
        while word & _CLOSED == 0:
            if self._cell[].requests.compare_exchange(word, word | _CLOSED):
                break
            word = self._cell[].requests.load()

    def wait_for_an_end(self, seen: Int, timeout_ns: Int64):
        """Waits until the count of requests is no longer `seen`, or for
        about `timeout_ns` (a bound, not a promise: the caller reads the
        count and the time again)."""
        var word = self._cell[].requests.load()
        if Int(word & (_CLOSED - 1)) != seen:
            return
        _ = wait_on_address(self._cell[].requests, expected=word, timeout_ns=timeout_ns)


@fieldwise_init
struct Drained(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """How a drain ended: the requests cut at its deadline (0 when every
    request ended)."""

    var abandoned: Int

    def __eq__(self, other: Self) -> Bool:
        return self.abandoned == other.abandoned

    def __ne__(self, other: Self) -> Bool:
        return not self == other

    def write_to(self, mut writer: Some[Writer]):
        writer.write("Drained(abandoned=", self.abandoned, ")")


comptime DRAIN_WAITING: Int = 0
"""`DrainRun.step`: the drain goes on."""
comptime DRAIN_SETTLE: Int = 1
"""`DrainRun.step`: the wait for the load balancer is over: the caller closes
the listeners now. Answered once."""
comptime DRAIN_ENDED: Int = 2
"""`DrainRun.step`: the drain is over; `DrainRun.drained` says how."""


def _ms_to_ns(ms: UInt64) -> UInt64:
    if ms > UInt64.MAX // NS_PER_MS:
        return UInt64.MAX
    return ms * NS_PER_MS


def _after(start: UInt64, wait: UInt64) -> UInt64:
    return UInt64.MAX if wait > UInt64.MAX - start else start + wait


struct DrainRun(Movable):
    """One drain of a gate, moved on by the times `step` is given."""

    var _gate: RequestGate
    var _settle_at: UInt64
    var _deadline_ns: UInt64
    var _end_at: Optional[UInt64]
    var _drained: Optional[Drained]

    def __init__(out self, gate: RequestGate, lb_wait_ms: UInt64, deadline_ms: UInt64, now_ns: UInt64):
        """Begins the drain of `gate` at `now_ns` (see the header)."""
        self._gate = gate.copy()
        _ = self._gate.begin()
        self._settle_at = _after(now_ns, _ms_to_ns(lb_wait_ms))
        self._deadline_ns = _ms_to_ns(deadline_ms)
        self._end_at = None
        self._drained = None

    def step(mut self, now_ns: UInt64) -> Int:
        """Moves the drain to `now_ns`: `DRAIN_SETTLE` when it settles now,
        `DRAIN_ENDED` once it has ended, else `DRAIN_WAITING`."""
        if self._drained:
            return DRAIN_ENDED
        if not self._end_at:
            if now_ns < self._settle_at:
                return DRAIN_WAITING
            self._gate.settle()
            self._end_at = _after(now_ns, self._deadline_ns)
            return DRAIN_SETTLE
        var running = self._gate.in_flight()
        if running == 0:
            self._drained = Drained(0)
        elif now_ns >= self._end_at.value():
            self._drained = Drained(running)
        else:
            return DRAIN_WAITING
        return DRAIN_ENDED

    def next_ns(self) -> UInt64:
        """The time the drain moves at with no request ending: the settle, or
        the deadline after it."""
        if not self._end_at:
            return self._settle_at
        return self._end_at.value()

    def drained(self) -> Optional[Drained]:
        """How the drain ended, once it has."""
        return self._drained.copy()
