# =============================================================================
# hash_lane.mojo: the bounded hash lane.
#
# The port of the Rust release's crates/tierstore-hashpool (pool.rs, shared.rs)
# onto komira's fixed I/O lane (`async_rt`, `PerCoreAsyncRuntime.attach_io_workers`
# and `submit_blocking`).
#
# The lane is a `PerCoreAsyncRuntime` with ONE compute worker and `threads` I/O
# workers. The compute worker exists only because the runtime wants one before
# it takes an I/O lane; it is given no work and idles. The I/O workers are the
# hash threads: exactly `threads` of them for the life of the lane, none added
# later, none per cell. The reactor backend is an argument; the default,
# `PARKING_BACKEND`, is epoll on Linux and kqueue on macOS, where an idle worker
# parks in the kernel and costs no CPU (the lane shares the host with the jobs).
# `BACKEND_MOCK` opens no descriptor but its idle workers keep yielding.
#
# Admission (shared.rs). A cell holds one of `QUEUE_CELLS` slots from admission
# until its hash is done. A fill is admitted while a slot is free; a recheck cell
# also needs fewer than `RECHECK_CELLS` recheck cells held. `submit` never waits:
# it answers at once with a ticket, or hands the job back with the reason, "full"
# (every slot held) or "recheck full" (a recheck cell with `RECHECK_CELLS`
# recheck cells held). That answer is the receive pause of the Rust pool: the
# caller waits and submits again. Each such answer is counted in the stats
# (`paused`, by priority).
#
# Order of hashing (shared.rs). A thread takes the oldest queued fill, else the
# oldest recheck cell. Every admitted job queues in the shared state and posts
# one token to the I/O lane; a token, run on a lane thread, takes the next job by
# that rule and hashes it OUTSIDE the lock. The slots are at most 32 and each
# I/O worker's queue holds 1024 tokens, so the lane never refuses a token while
# a slot is held; if it ever does, the admission is undone, the job is handed
# back with the reason "lane refused", and nothing is dropped.
#
# The bytes of a job are moved in and handed back only through the ticket, with
# the verdict; the lane never copies them.
#
# Not ported from the Rust pool: `waiting`, `pause_wait_ms` and the waiter
# tickets and granting (nothing waits inside the lane: the caller does).
#
# Hashing goes through the `CellHasher` trait. The production conformer is
# `Sha256Cells`; the trait exists so a test can hold hashes in flight (a hasher
# that waits on a gate) and show that M cells in flight at once run on exactly
# `threads` threads.
#
# Every error raised here starts with `HashLaneError: `.
# =============================================================================

from std.memory import ArcPointer
from std.sys import CompilationTarget

from atomic_alias import AtomicI32
from clock import Clock
from crypto import sha256
from sync import SpinMutex

from async_rt.ops.waker_sink import NoopSink
from async_rt.reactor.reactor import BACKEND_EPOLL, BACKEND_KQUEUE
from async_rt.runtime.io_lane import IoWork, submit_blocking
from async_rt.runtime.runtime import PLACEMENT_FIXED, PerCoreAsyncRuntime
from async_rt.runtime.wake_primitives import wait_on_address, wake_all_by_address

from .hash_plan import (
    QUEUE_CELLS,
    RECHECK_CELLS,
    BytesPerSec,
    hash_threads,
    measure_core_sha_rate,
)

comptime PARKING_BACKEND: UInt8 = (
    BACKEND_KQUEUE if CompilationTarget.is_macos() else BACKEND_EPOLL
)
"""The reactor backend whose idle workers park: kqueue on macOS, epoll
elsewhere."""

comptime _PENDING: Int32 = 0
comptime _DONE: Int32 = 1

# How long a waiter parks before it looks at its word again. The wake after the
# store is what ends the wait; the bound only keeps a lost wake from costing
# more than a millisecond (the convention of komira's `IoTicket.wait`).
comptime _RECHECK_NS: Int64 = 1_000_000

# What `submit` answered.
comptime _ADMITTED: UInt8 = 0
comptime _FULL: UInt8 = 1
comptime _RECHECK_FULL: UInt8 = 2
comptime _LANE_REFUSED: UInt8 = 3


def _noop_sink_factory() -> NoopSink:
    return NoopSink(_placeholder=UInt8(0))


struct VerifyPriority(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """Whose cell it is: a `FILL` (a cell a fetch just received) or a
    `RECHECK` (a cell a sweep is checking again)."""

    var _code: UInt8

    comptime FILL = VerifyPriority(code=UInt8(0))
    comptime RECHECK = VerifyPriority(code=UInt8(1))

    def __init__(out self, *, code: UInt8):
        self._code = code

    def __eq__(self, other: VerifyPriority) -> Bool:
        return self._code == other._code

    def __ne__(self, other: VerifyPriority) -> Bool:
        return self._code != other._code

    def write_to[W: Writer](self, mut writer: W):
        """`fill` or `recheck`."""
        if self._code == 1:
            writer.write("recheck")
        else:
            writer.write("fill")


struct Verdict(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """What the hash said of a cell: `MATCH` (its SHA-256 is the expected
    one) or `MISMATCH`."""

    var _code: UInt8

    comptime MATCH = Verdict(code=UInt8(0))
    comptime MISMATCH = Verdict(code=UInt8(1))

    def __init__(out self, *, code: UInt8):
        self._code = code

    def __eq__(self, other: Verdict) -> Bool:
        return self._code == other._code

    def __ne__(self, other: Verdict) -> Bool:
        return self._code != other._code

    def write_to[W: Writer](self, mut writer: W):
        """`match` or `mismatch`."""
        if self._code == 1:
            writer.write("mismatch")
        else:
            writer.write("match")


struct ByPriority(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """A count kept separately for fills and recheck cells."""

    var fill: UInt64
    var recheck: UInt64

    def __init__(out self, fill: UInt64 = 0, recheck: UInt64 = 0):
        self.fill = fill
        self.recheck = recheck

    def bump(mut self, priority: VerifyPriority):
        """Counts one more of `priority`."""
        if priority == VerifyPriority.RECHECK:
            self.recheck += 1
        else:
            self.fill += 1

    def __eq__(self, other: ByPriority) -> Bool:
        return self.fill == other.fill and self.recheck == other.recheck

    def __ne__(self, other: ByPriority) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """`fill <n>, recheck <n>`."""
        writer.write("fill ", self.fill, ", recheck ", self.recheck)


struct LaneStats(Copyable, Movable):
    """What the lane is doing and has done."""

    # Cells being hashed now.
    var busy: Int
    # Cells admitted and waiting for a thread.
    var queued: Int
    # Cells holding a slot: queued or being hashed. Never above `QUEUE_CELLS`.
    var held: Int
    # Recheck cells among `held`. Never above `RECHECK_CELLS`.
    var held_recheck: Int
    # The most cells `held` has been.
    var high_water: Int
    # Submissions handed back for want of a slot, by priority.
    var paused: ByPriority
    # Cells hashed, by priority.
    var verified: ByPriority
    # Cells whose SHA-256 was not the expected one, by priority.
    var mismatched: ByPriority

    def __init__(out self):
        self.busy = 0
        self.queued = 0
        self.held = 0
        self.held_recheck = 0
        self.high_water = 0
        self.paused = ByPriority()
        self.verified = ByPriority()
        self.mismatched = ByPriority()


trait CellHasher(Deinitable, Movable):
    """What hashes a cell. `HashLane` calls it from its hash threads, several
    at once, with no lock held."""

    def digest_of(self, bytes: Span[UInt8, _]) -> Array[UInt8, 32]:
        """The SHA-256 of `bytes`."""
        ...


struct Sha256Cells(CellHasher, Movable):
    """The production hasher: komira's `crypto` SHA-256."""

    def __init__(out self):
        pass

    def digest_of(self, bytes: Span[UInt8, _]) -> Array[UInt8, 32]:
        return sha256(bytes)


struct CellJob(Movable):
    """One cell to judge: its number, the SHA-256 it should have, its bytes
    (moved in, handed back with the verdict) and its priority."""

    var cell: UInt32
    var expected: Array[UInt8, 32]
    var bytes: List[UInt8]
    var priority: VerifyPriority

    def __init__(
        out self,
        cell: UInt32,
        var expected: Array[UInt8, 32],
        var bytes: List[UInt8],
        priority: VerifyPriority,
    ):
        self.cell = cell
        self.expected = expected^
        self.bytes = bytes^
        self.priority = priority

    def _into_bytes(deinit self) -> List[UInt8]:
        """The job's bytes; the rest of it is gone."""
        return self.bytes^


struct HashedCell(Movable):
    """A judged cell: its number, the verdict and its bytes, unchanged."""

    var cell: UInt32
    var verdict: Verdict
    var bytes: List[UInt8]

    def __init__(out self, cell: UInt32, verdict: Verdict, var bytes: List[UInt8]):
        self.cell = cell
        self.verdict = verdict
        self.bytes = bytes^


struct _Cell(Movable):
    """One admitted cell, shared by its ticket and the shared state's queue:
    what to judge, and what became of it."""

    var state: AtomicI32
    var cell: UInt32
    var expected: Array[UInt8, 32]
    var priority: VerifyPriority
    var bytes: Optional[List[UInt8]]
    var verdict: Verdict

    def __init__(out self, var job: CellJob):
        self.state = AtomicI32(_PENDING)
        self.cell = job.cell
        self.priority = job.priority
        self.expected = job.expected.copy()
        self.bytes = Optional[List[UInt8]](job^._into_bytes())
        self.verdict = Verdict.MISMATCH


struct _State(Movable):
    """The counts and the two queues the threads take from. Everything but
    `progress` is read and written with `lock` held, and no hash runs under
    it."""

    var lock: SpinMutex
    # Counts the cells whose hash is done; `drain` parks on it.
    var progress: AtomicI32
    var held_fill: Int
    var held_recheck: Int
    var high_water: Int
    var busy: Int
    var fills: List[ArcPointer[_Cell]]
    var rechecks: List[ArcPointer[_Cell]]
    var paused: ByPriority
    var verified: ByPriority
    var mismatched: ByPriority

    def __init__(out self):
        self.lock = SpinMutex()
        self.progress = AtomicI32(Int32(0))
        self.held_fill = 0
        self.held_recheck = 0
        self.high_water = 0
        self.busy = 0
        self.fills = List[ArcPointer[_Cell]]()
        self.rechecks = List[ArcPointer[_Cell]]()
        self.paused = ByPriority()
        self.verified = ByPriority()
        self.mismatched = ByPriority()

    def held(self) -> Int:
        return self.held_fill + self.held_recheck

    def refusal(self, priority: VerifyPriority) -> UInt8:
        """`_ADMITTED` when one more cell of `priority` fits the bound,
        otherwise why not."""
        if self.held() >= QUEUE_CELLS:
            return _FULL
        if priority == VerifyPriority.RECHECK and self.held_recheck >= RECHECK_CELLS:
            return _RECHECK_FULL
        return _ADMITTED

    def take_slot(mut self, priority: VerifyPriority):
        if priority == VerifyPriority.RECHECK:
            self.held_recheck += 1
        else:
            self.held_fill += 1
        if self.held() > self.high_water:
            self.high_water = self.held()

    def free_slot(mut self, priority: VerifyPriority):
        if priority == VerifyPriority.RECHECK:
            self.held_recheck -= 1
        else:
            self.held_fill -= 1

    def pop(mut self) -> Optional[ArcPointer[_Cell]]:
        """The oldest queued fill, else the oldest recheck cell; the cell
        counts as busy from here."""
        if len(self.fills) > 0:
            self.busy += 1
            return Optional[ArcPointer[_Cell]](self.fills.pop(0))
        if len(self.rechecks) > 0:
            self.busy += 1
            return Optional[ArcPointer[_Cell]](self.rechecks.pop(0))
        return Optional[ArcPointer[_Cell]]()


def _same_digest(a: Array[UInt8, 32], b: Array[UInt8, 32]) -> Bool:
    for i in range(32):
        if a[i] != b[i]:
            return False
    return True


struct _Token[H: CellHasher](IoWork):
    """The work one admitted cell posts to the I/O lane: take the next cell by
    the order of hashing and judge it."""

    var _state: ArcPointer[_State]
    var _hasher: ArcPointer[Self.H]

    def __init__(
        out self, state: ArcPointer[_State], hasher: ArcPointer[Self.H]
    ):
        self._state = ArcPointer[_State](copy=state)
        self._hasher = ArcPointer[Self.H](copy=hasher)

    def run(mut self) raises:
        self._state[].lock.lock()
        var next = self._state[].pop()
        self._state[].lock.unlock()
        if not next:
            return
        var cell = next.take()
        var bytes = cell[].bytes.take()
        # The hash runs with no lock held.
        var digest = self._hasher[].digest_of(Span(bytes))
        var same = _same_digest(digest, cell[].expected)
        cell[].bytes = Optional[List[UInt8]](bytes^)
        if same:
            cell[].verdict = Verdict.MATCH
        else:
            cell[].verdict = Verdict.MISMATCH
        var priority = cell[].priority
        # The counts are settled before the caller can see the verdict.
        self._state[].lock.lock()
        self._state[].busy -= 1
        self._state[].free_slot(priority)
        self._state[].verified.bump(priority)
        if not same:
            self._state[].mismatched.bump(priority)
        self._state[].lock.unlock()
        _ = self._state[].progress.fetch_add(Int32(1))
        _ = wake_all_by_address(self._state[].progress)
        cell[].state.store(_DONE)
        _ = wake_all_by_address(cell[].state)


struct HashTicket(Movable):
    """The claim on one admitted cell."""

    var _cell: ArcPointer[_Cell]

    def __init__(out self, var cell: ArcPointer[_Cell]):
        self._cell = cell^

    def is_done(self) -> Bool:
        """True once the cell has been judged."""
        return self._cell[].state.load() != _PENDING

    def wait(var self) -> HashedCell:
        """Parks the calling thread until the cell has been judged, then
        hands it back with its verdict and its bytes, unchanged."""
        while self._cell[].state.load() == _PENDING:
            _ = wait_on_address(
                self._cell[].state, expected=_PENDING, timeout_ns=_RECHECK_NS
            )
        return HashedCell(
            self._cell[].cell, self._cell[].verdict, self._cell[].bytes.take()
        )


struct HashSubmission(Movable):
    """The answer to one `submit`: a ticket, or the job handed back with the
    reason it was not admitted."""

    var _status: UInt8
    var _ticket: Optional[HashTicket]
    var _job: Optional[CellJob]

    def __init__(out self, var ticket: HashTicket):
        self._status = _ADMITTED
        self._ticket = Optional[HashTicket](ticket^)
        self._job = Optional[CellJob]()

    def __init__(out self, status: UInt8, var job: CellJob):
        self._status = status
        self._ticket = Optional[HashTicket]()
        self._job = Optional[CellJob](job^)

    def accepted(self) -> Bool:
        """True when the lane admitted the cell."""
        return self._status == _ADMITTED

    def lane_refused(self) -> Bool:
        """True when the cell fitted the bound but the I/O lane refused its
        token, which the sizes make impossible: an error of the caller to
        report, not a pause to wait out."""
        return self._status == _LANE_REFUSED

    def reason(self) -> String:
        """`accepted`, `full` (every slot is held), `recheck full` (a recheck
        cell with the recheck cells' share of the slots held) or `lane
        refused`."""
        if self._status == _FULL:
            return "full"
        if self._status == _RECHECK_FULL:
            return "recheck full"
        if self._status == _LANE_REFUSED:
            return "lane refused"
        return "accepted"

    def take_ticket(mut self) raises -> HashTicket:
        """The ticket of an admitted cell. Raises when it was not admitted,
        naming why."""
        if not self._ticket:
            raise Error(
                "HashLaneError: take_ticket: the lane did not admit the cell ("
                + self.reason()
                + ")"
            )
        return self._ticket.take()

    def take_job(mut self) raises -> CellJob:
        """The job handed back. Raises when the lane admitted it."""
        if not self._job:
            raise Error(
                "HashLaneError: take_job: the lane admitted the cell; wait on"
                " its ticket"
            )
        return self._job.take()


def _drain(var state: ArcPointer[_State]):
    """Parks the calling thread until every admitted cell has been hashed."""
    while True:
        state[].lock.lock()
        var held = state[].held()
        var seen = state[].progress.load()
        state[].lock.unlock()
        if held == 0:
            return
        _ = wait_on_address(
            state[].progress, expected=seen, timeout_ns=_RECHECK_NS
        )


struct HashLane[H: CellHasher = Sha256Cells](Movable):
    """The bounded hash lane: `threads` hash threads for the life of the lane,
    at most `QUEUE_CELLS` cells held at once, `RECHECK_CELLS` of them rechecks.

    Name the hasher when it is not the SHA-256 one: `HashLane[MyHasher].start(
    3, MyHasher())`."""

    var _rt: PerCoreAsyncRuntime[NoopSink]
    var _state: ArcPointer[_State]
    var _hasher: ArcPointer[Self.H]
    var _threads: Int
    var _down: Bool

    def __init__(
        out self,
        *,
        var rt: PerCoreAsyncRuntime[NoopSink],
        var state: ArcPointer[_State],
        var hasher: ArcPointer[Self.H],
        threads: Int,
    ):
        """Private (`HashLane.start` is the way in): it holds a runtime
        already started."""
        self._rt = rt^
        self._state = state^
        self._hasher = hasher^
        self._threads = threads
        self._down = False

    @staticmethod
    def start(
        threads: Int, var hasher: Self.H, backend: UInt8 = PARKING_BACKEND
    ) raises -> Self:
        """A lane of exactly `threads` hash threads, judging with `hasher`.
        Raises for `threads` below 1 or above `QUEUE_CELLS` (a thread beyond
        the bound has nothing to hash), and when the runtime cannot start its
        threads (the message names the count and the reason)."""
        if threads < 1 or threads > QUEUE_CELLS:
            raise Error(
                "HashLaneError: "
                + String(threads)
                + " hash threads asked for: a lane runs 1 to "
                + String(QUEUE_CELLS)
            )
        var rt = PerCoreAsyncRuntime[NoopSink](placement=PLACEMENT_FIXED)
        try:
            rt.attach_workers(1, _noop_sink_factory, backend)
            rt.attach_io_workers(threads, _noop_sink_factory, backend)
            rt.start()
        except e:
            raise Error(
                "HashLaneError: start hash threads (" + String(threads) + "): " + String(e)
            )
        return Self(
            rt=rt^,
            state=ArcPointer[_State](_State()),
            hasher=ArcPointer[Self.H](hasher^),
            threads=threads,
        )

    def threads(self) -> Int:
        """The number of hash threads: what `start` was given, for the life of
        the lane."""
        return self._threads

    def stats(mut self) -> LaneStats:
        """What the lane is doing and has done."""
        self._state[].lock.lock()
        var s = LaneStats()
        s.busy = self._state[].busy
        s.queued = len(self._state[].fills) + len(self._state[].rechecks)
        s.held = self._state[].held()
        s.held_recheck = self._state[].held_recheck
        s.high_water = self._state[].high_water
        s.paused = self._state[].paused
        s.verified = self._state[].verified
        s.mismatched = self._state[].mismatched
        self._state[].lock.unlock()
        return s^

    def submit(mut self, var job: CellJob) -> HashSubmission:
        """Admits `job` when a slot is free (a recheck cell also needs fewer
        than `RECHECK_CELLS` rechecks held) and returns its ticket at once; or
        hands the job back, bytes intact, with the reason, and counts the
        pause. Never waits."""
        var priority = job.priority
        self._state[].lock.lock()
        var why = self._state[].refusal(priority)
        if why != _ADMITTED:
            self._state[].paused.bump(priority)
            self._state[].lock.unlock()
            return HashSubmission(why, job^)
        var high_water = self._state[].high_water
        self._state[].take_slot(priority)
        var cell = ArcPointer[_Cell](_Cell(job^))
        if priority == VerifyPriority.RECHECK:
            self._state[].rechecks.append(ArcPointer[_Cell](copy=cell))
        else:
            self._state[].fills.append(ArcPointer[_Cell](copy=cell))
        # Posted with the lock held: a thread takes a cell only under the
        # lock, so a refused token can take its cell back out.
        var token = _Token[Self.H](self._state, self._hasher)
        var posted = submit_blocking(self._rt.dispatcher(), token^)
        if posted.accepted():
            self._state[].lock.unlock()
            return HashSubmission(HashTicket(cell^))
        # The lane refused the token: the cell is the last of its queue.
        if priority == VerifyPriority.RECHECK:
            _ = self._state[].rechecks.pop()
        else:
            _ = self._state[].fills.pop()
        self._state[].free_slot(priority)
        self._state[].high_water = high_water
        self._state[].lock.unlock()
        var expected = Array[UInt8, 32](fill=0)
        for i in range(32):
            expected[i] = cell[].expected[i]
        var back = CellJob(cell[].cell, expected^, cell[].bytes.take(), priority)
        return HashSubmission(_LANE_REFUSED, back^)

    def shutdown(mut self) raises:
        """Waits until every admitted cell has been hashed, then joins the hash
        threads. Idempotent."""
        if self._down:
            return
        self._down = True
        _drain(ArcPointer[_State](copy=self._state))
        self._rt.shutdown()

    def __del__(deinit self):
        if not self._down:
            _drain(ArcPointer[_State](copy=self._state))


def start_measured_lane[
    C: Clock
](target: BytesPerSec, clock: C, cpus: Int) raises -> HashLane[Sha256Cells]:
    """The lane a node runs: measures this core's SHA-256 rate on `clock`
    (`measure_core_sha_rate`) and starts `hash_threads(target, rate, cpus)`
    threads, at most one per CPU."""
    var core = measure_core_sha_rate(clock)
    return HashLane[Sha256Cells].start(
        hash_threads(target, core, cpus), Sha256Cells()
    )
