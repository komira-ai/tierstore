# =============================================================================
# health.mojo: which endpoints of an upstream take requests now.
#
# A port of the Rust release's crates/objstore-s3/src/s3/health.rs. An
# endpoint that stalled (no byte of an answer in time) or whose connection
# could not be made is set aside for a while, and the requests go to the other
# endpoints, in turn, meanwhile.
#
# - The first failure sets the endpoint aside for `FIRST_ASIDE_NS` (2 s); each
#   failure after it with no answer between doubles that, up to
#   `MAX_ASIDE_NS` (30 s). Each time is shortened by up to a quarter, by a
#   number drawn from the upstream's seed, the endpoint and the failure, so
#   the clients of one store do not all come back to it at the same moment.
# - When the time is up, the next pick names the endpoint among its probes
#   and holds it aside for the probe (at most `probe_hold_ns`, after which
#   another probe is named). An answer to the probe puts the endpoint back in
#   turn; no answer sets it aside for the next, longer, time.
# - The last endpoint in turn is never set aside: its failure is the
#   request's error, as with one endpoint, and the requests go on to it.
# - An answer of any status, to any request, puts its endpoint back in turn
#   and clears its failures.
# - A failure of a request to an endpoint already set aside (one that was on
#   its way before) changes nothing: one stall seen by many requests is one
#   failure.
#
# Times are nanoseconds of the upstream's clock. The table holds one state per
# endpoint, sized when it is made.
# =============================================================================

comptime FIRST_ASIDE_NS = UInt64(2_000_000_000)
"""How long an endpoint is set aside after its first failure."""
comptime MAX_ASIDE_NS = UInt64(30_000_000_000)
"""The longest an endpoint is set aside at a time."""

comptime VERDICT_SET_ASIDE = UInt8(0)
"""The endpoint is set aside now."""
comptime VERDICT_ALREADY_ASIDE = UInt8(1)
"""The endpoint was aside already: nothing changed."""
comptime VERDICT_LAST_IN_TURN = UInt8(2)
"""The endpoint stays in turn: it is the last one in turn."""


@fieldwise_init
struct _State(Copyable, Movable):
    var failures: UInt32
    var aside_until: Optional[UInt64]


@fieldwise_init
struct Pick(Movable):
    """The endpoint a request goes to, and the endpoints whose time aside is
    up, each now held aside for its probe."""

    var index: Int
    var probes: List[Int]


@fieldwise_init
struct Verdict(Copyable, Movable):
    """What a stall or a failed connect did to its endpoint: one of the
    `VERDICT_*` kinds, and for `VERDICT_SET_ASIDE` for how long."""

    var kind: UInt8
    var aside_ns: UInt64

    def aside(self) -> Bool:
        """Whether the endpoint is aside now, so that the next pick is
        another endpoint."""
        return self.kind != VERDICT_LAST_IN_TURN


def mix(z0: UInt64) -> UInt64:
    """SplitMix64's finaliser: a well-spread 64-bit number for each input,
    and a different one for each different input."""
    var z = z0 + UInt64(0x9E3779B97F4A7C15)
    z = (z ^ (z >> 30)) * UInt64(0xBF58476D1CE4E5B9)
    z = (z ^ (z >> 27)) * UInt64(0x94D049BB133111EB)
    return z ^ (z >> 31)


struct Health(Movable, Sized):
    """The endpoints of one upstream and which of them take requests."""

    var _states: List[_State]
    # Where the next pick starts looking: the position after the endpoint
    # picked last.
    var _next: Int
    var _seed: UInt64
    var _probe_hold_ns: UInt64

    def __init__(out self, endpoints: Int, seed: UInt64, probe_hold_ns: UInt64) raises:
        """`endpoints` endpoints (at least one), all in turn."""
        if endpoints < 1:
            raise Error("UpstreamError: an upstream has at least one endpoint")
        self._states = List[_State](capacity=endpoints)
        for _ in range(endpoints):
            self._states.append(_State(UInt32(0), Optional[UInt64]()))
        self._next = 0
        self._seed = seed
        self._probe_hold_ns = probe_hold_ns

    def __len__(self) -> Int:
        return len(self._states)

    def pick(mut self, now: UInt64) -> Pick:
        """The endpoint for the next request at `now`: the first in turn at or
        after the one after the endpoint picked last. An endpoint whose time
        aside is up is among the probes, and held aside for its probe."""
        var probes = List[Int]()
        for i in range(len(self._states)):
            if self._states[i].aside_until and self._states[i].aside_until.value() <= now:
                self._states[i].aside_until = Optional[UInt64](now + self._probe_hold_ns)
                probes.append(i)
        var count = len(self._states)
        # One endpoint is always in turn: `failed` never sets the last aside.
        var index = 0
        for step in range(count):
            var i = (self._next + step) % count
            if not self._states[i].aside_until:
                index = i
                break
        self._next = (index + 1) % count
        return Pick(index, probes^)

    def answered(mut self, index: Int) -> Bool:
        """Endpoint `index` answered: it is in turn, with no failures. Whether
        it was aside."""
        var was_aside = Bool(self._states[index].aside_until)
        self._states[index] = _State(UInt32(0), Optional[UInt64]())
        return was_aside

    def failed(mut self, index: Int, now: UInt64) -> Verdict:
        """A request to endpoint `index` stalled or could not connect, at
        `now`: what that did to the endpoint."""
        if self._states[index].aside_until:
            return Verdict(VERDICT_ALREADY_ASIDE, UInt64(0))
        var last = self._in_turn() == 1
        if self._states[index].failures < UInt32.MAX:
            self._states[index].failures += 1
        if last:
            return Verdict(VERDICT_LAST_IN_TURN, UInt64(0))
        var aside = self.aside_for(index, self._states[index].failures)
        self._states[index].aside_until = Optional[UInt64](now + aside)
        return Verdict(VERDICT_SET_ASIDE, aside)

    def probe_failed(mut self, index: Int, now: UInt64) -> Optional[UInt64]:
        """The probe of endpoint `index` got no answer, at `now`: it is set
        aside again, for longer, and the time is given; none when it is in
        turn already (another answer proved it alive while the probe was
        out), and then nothing changes."""
        if not self._states[index].aside_until:
            return Optional[UInt64]()
        if self._states[index].failures < UInt32.MAX:
            self._states[index].failures += 1
        var aside = self.aside_for(index, self._states[index].failures)
        self._states[index].aside_until = Optional[UInt64](now + aside)
        return Optional[UInt64](aside)

    def aside(self) -> List[Bool]:
        """For each endpoint, whether it is set aside."""
        var out = List[Bool](capacity=len(self._states))
        for i in range(len(self._states)):
            out.append(Bool(self._states[i].aside_until))
        return out^

    def aside_until(self, index: Int) -> Optional[UInt64]:
        """Until when endpoint `index` is aside; none while it is in turn."""
        return self._states[index].aside_until

    def aside_for(self, index: Int, failures: UInt32) -> UInt64:
        """How long endpoint `index` is set aside after its `failures`-th
        failure in a row (at least one): `FIRST_ASIDE_NS` doubled for each
        failure after the first, at most `MAX_ASIDE_NS`, shortened by a part
        of up to a quarter of it drawn from the seed, the endpoint and the
        failure."""
        var doublings = max(min(Int(failures) - 1, 16), 0)
        var full = min(FIRST_ASIDE_NS << UInt64(doublings), MAX_ASIDE_NS)
        var drawn = mix(self._seed ^ (UInt64(index) << 32) ^ UInt64(failures))
        # A quarter of `full` times a fraction in [0, 1], in steps of 2^-32.
        var cut = UInt128(full // 4) * UInt128(drawn >> 32) // UInt128(UInt32.MAX)
        return full - UInt64(cut)

    def _in_turn(self) -> Int:
        var n = 0
        for i in range(len(self._states)):
            if not self._states[i].aside_until:
                n += 1
        return n
