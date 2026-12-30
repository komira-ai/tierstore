# =============================================================================
# engine_state.mojo: the engine's state, and the bookkeeping every part of it
# shares.
#
# A port of the state of crates/tierstore-fetch/src/engine.rs (`State`,
# `Inner`) and of pool.rs. The Rust engine keeps its state under one lock and
# runs tasks around it; here one owner holds it all, and what a Rust task
# would do is a record the engine steps: the fills (`_Fill`, fill.mojo), the
# ops (`_Op`) and their attempts (`_Attempt`), the timers that replace the
# Rust sleeps (`_Timer`), the jobs the caller runs for the engine (`_Job`:
# a verify, a publish, a re-check), the waits (`_Wait`), and the FIFO of
# requests waiting for a permit of the budget (`_PermitWait`).
#
# The state never calls the budget or reads the clock: `now` is set by the
# engine before it steps the state, the observations and the permits given
# back are queued for the engine to hand to the budget, and the actions for
# the caller are queued in `actions`.
#
# The cell buffers (pool.rs): a gate of slots, one per buffer of the pool,
# taken by class, and komira's `BufferPool` of 1 MiB buffers. A slot let in by
# the gate leases one buffer; the lease is kept in `bufs` until the cell's
# bytes are dropped or published.
# =============================================================================

from std.collections import Dict

from byte_buffer.buffer_pool import BufferPool, PooledRegion
from byte_buffer.shared_aligned_buffer import SharedAlignedBuffer
from containers.slab import Slab
from tierstore_cache import CELL_BYTES, CellRun, CellState, PackId

from .action import Action
from .baseline import Baselines
from .budget import Charge, Observation, Permit
from .config import EngineConfig
from .entry import Entry
from .fill import PHASE_LOST, _Fill, _Want
from .gate import Gate
from .ids import Class, ClientId, Generation, NodeId, Rank
from .plan import cell_count
from .queue import ClassQueue, Queued
from .route import DeviceBook
from .stats import Stats
from .upstream import SOURCE_DEGRADED, DeviceRef, DriveSignals, PackSpec, Source, WaitOutcome
from .wants import WantBook

# --- events of an op (attempt.rs `Event`) ------------------------------------
comptime EV_FIRST_BYTE = UInt8(0)
comptime EV_CELL = UInt8(1)
comptime EV_ENDED = UInt8(2)
comptime EV_HEDGE_DUE = UInt8(3)
comptime EV_RETRY_DUE = UInt8(4)

# --- why an attempt ended early (attempt.rs `FailKind`) ----------------------
comptime FAIL_STALL = UInt8(0)
comptime FAIL_DRIVE_STALLED = UInt8(1)
comptime FAIL_TRANSPORT = UInt8(2)
comptime FAIL_NOT_LOAD = UInt8(3)
comptime FAIL_BUSY = UInt8(4)
comptime FAIL_OTHER_GENERATION = UInt8(5)
comptime FAIL_NOT_FOUND = UInt8(6)
comptime FAIL_CORRUPT = UInt8(7)

# --- how an op ends (op.rs `End`) --------------------------------------------
comptime END_DONE = UInt8(0)
comptime END_EIO = UInt8(1)
comptime END_STALE = UInt8(2)

# --- what an op waits on inside the handling of an event ---------------------
comptime BLOCK_NONE = UInt8(0)
comptime BLOCK_DIRTY = UInt8(1)
comptime BLOCK_RELOCATE = UInt8(2)

# --- the jobs the caller runs ------------------------------------------------
comptime JOB_VERIFY = UInt8(0)
comptime JOB_PUBLISH = UInt8(1)
comptime JOB_RECHECK = UInt8(2)

# --- an attempt's GET ---------------------------------------------------------
comptime GET_IDLE = UInt8(0)
"""Waiting for its permit, or between two runs."""
comptime GET_SENT = UInt8(1)
"""The GET is out (or waits in the upstream); no answer yet."""
comptime GET_RECEIVING = UInt8(2)
"""Answered: the body's bytes are coming."""

# --- what an attempt waits for before it reads more bytes --------------------
comptime BUF_NONE = UInt8(0)
comptime BUF_TOP = UInt8(1)
"""A buffer before the next read: the wait moves the read's deadline on."""
comptime BUF_MID = UInt8(2)
"""A buffer for the rest of a chunk."""

# --- what a held end of a GET is ---------------------------------------------
comptime HELD_NONE = UInt8(0)
comptime HELD_END = UInt8(1)
comptime HELD_FAILED = UInt8(2)


@fieldwise_init
struct _Fail(Copyable, Movable):
    """Why an attempt ended early: the kind, its argument (the retry-after of
    `FAIL_BUSY`, the offset of `FAIL_CORRUPT`), and the source."""

    var kind: UInt8
    var arg: UInt64
    var source: Source


struct _Event(Copyable, Movable):
    """An event of an op: from one of its attempts (`sender` is the attempt's
    id) or one of its timers (`sender` 0)."""

    var kind: UInt8
    var sender: UInt64
    var attempt: UInt32
    var source: Optional[Source]
    var cell: UInt32
    # The buffer slot of a cell's bytes (-1: none).
    var slot: Int
    var len: UInt64
    var verdict: Optional[UInt8]
    var failure: Optional[_Fail]
    var cells: List[UInt32]

    def __init__(out self, kind: UInt8, sender: UInt64, attempt: UInt32):
        self.kind = kind
        self.sender = sender
        self.attempt = attempt
        self.source = None
        self.cell = 0
        self.slot = -1
        self.len = 0
        self.verdict = None
        self.failure = None
        self.cells = List[UInt32]()


struct _Timer[E: Entry](Copyable, Movable):
    """A sleep of the Rust engine (`Armed`): due at `deadline` ms, of `kind`
    (a `TIMER_*`), for `target` (an op, an attempt or a fill)."""

    var id: UInt64
    var kind: UInt8
    var deadline: UInt64
    var target: UInt64
    # The fill's life of a lost-TTL timer; the send a first-byte timer runs
    # from.
    var mark: UInt64
    var cell: UInt32
    var event: Optional[_Event]
    var entry: Optional[Self.E]

    def __init__(out self, id: UInt64, kind: UInt8, deadline: UInt64, target: UInt64):
        self.id = id
        self.kind = kind
        self.deadline = deadline
        self.target = target
        self.mark = 0
        self.cell = 0
        self.event = None
        self.entry = None


@fieldwise_init
struct _Job(Copyable, Movable):
    """A job the caller runs: check a cell's bytes (`owner` the attempt),
    publish them (`owner` the op), or re-check a cell (`owner` the fill)."""

    var id: UInt64
    var kind: UInt8
    var slot: Int
    var len: UInt64
    var owner: UInt64
    var seq: UInt64
    var cell: UInt32
    # A re-check of a cell the pack has no digest for: it fails.
    var no_digest: Bool


@fieldwise_init
struct _Wait(Copyable, Movable):
    """A wait (`Engine::wait`): of `run` of fill `seq`, for `client`, seeing
    the fill's failures after event `since`."""

    var id: UInt64
    var seq: UInt64
    var run: CellRun
    var client: ClientId
    var since: UInt64
    var outcome: Optional[WaitOutcome]
    # Whether the wait counts in its fill's `waiters`.
    var counted: Bool


@fieldwise_init
struct _Dispatch(Copyable, Movable):
    """What a class pick hands to the wait for a permit (engine.rs
    `Dispatch`)."""

    var seq: UInt64
    var item: UInt64
    var class_: Class
    var client: ClientId
    var rank: Rank
    var life: UInt64
    var source: Optional[Source]
    var charge: Charge


@fieldwise_init
struct _PermitWait(Copyable, Movable):
    """A request waiting for a permit: a dispatched item, or an attempt that
    needs its own."""

    var attempt: UInt64
    var dispatch: Optional[_Dispatch]
    var charge: Charge
    # The engine's number for the request when it asks the budget
    # (`Budget.acquire`'s `asker`), the same each time it asks again.
    var asker: UInt64


@fieldwise_init
struct _Running(Copyable, Movable):
    """An attempt of an op (op.rs `Running`)."""

    var attempt: UInt32
    var id: UInt64
    var source: Source
    var cells: List[UInt32]
    var hedge: Bool
    var first_byte: Bool


struct _Op[E: Entry](Copyable, Movable):
    """One op (op.rs `Op`): the claimed cells of one dispatched item and the
    attempts that fetch them."""

    var id: UInt64
    var seq: UInt64
    var life: UInt64
    var spec: PackSpec
    var generation: Generation
    var class_: Class
    var client: ClientId
    var rank: Rank
    var entry: Self.E
    # The cells whose claim the op holds, ascending.
    var tokens: List[UInt32]
    var running: List[_Running]
    var next: UInt32
    var used: UInt32
    var hedged: Bool
    var relocations: UInt32
    var timers: List[UInt64]
    # Publishes handed to the caller and not yet returned.
    var publishes: Int
    # The op's channel: up to two events wait while the op is busy; the
    # events of senders beyond them wait in `suspended`, their senders
    # suspended.
    var inbox: List[_Event]
    var suspended: List[_Event]
    # Its drive ended: it waits for its publishes, then finishes with `end`.
    var ending: Bool
    var end: UInt8
    var blocked: UInt8
    # The cell waiting on the dirty-byte cap.
    var held: Optional[_Event]
    # The cells and source of a relocation the op waits on.
    var relocate_cells: List[UInt32]
    var relocate_avoid: Optional[Source]

    def __init__(
        out self,
        id: UInt64,
        seq: UInt64,
        life: UInt64,
        spec: PackSpec,
        generation: Generation,
        class_: Class,
        client: ClientId,
        rank: Rank,
        entry: Self.E,
        var tokens: List[UInt32],
    ):
        self.id = id
        self.seq = seq
        self.life = life
        self.spec = spec.copy()
        self.generation = generation
        self.class_ = class_
        self.client = client
        self.rank = rank
        self.entry = entry.copy()
        self.tokens = tokens^
        self.running = List[_Running]()
        self.next = 0
        self.used = 0
        self.hedged = False
        self.relocations = 0
        self.timers = List[UInt64]()
        self.publishes = 0
        self.inbox = List[_Event]()
        self.suspended = List[_Event]()
        self.ending = False
        self.end = END_DONE
        self.blocked = BLOCK_NONE
        self.held = None
        self.relocate_cells = List[UInt32]()
        self.relocate_avoid = None

    def has_token(self, cell: UInt32) -> Bool:
        """Whether the op holds the claim of `cell`."""
        return cell in self.tokens

    def take_token(mut self, cell: UInt32) -> Bool:
        """Takes the claim of `cell` out of the op; whether it held it."""
        for i in range(len(self.tokens)):
            if self.tokens[i] == cell:
                _ = self.tokens.pop(i)
                return True
        return False

    def put_token(mut self, cell: UInt32):
        """Puts the claim of `cell` back, in order."""
        var at = len(self.tokens)
        for i in range(len(self.tokens)):
            if self.tokens[i] == cell:
                return
            if self.tokens[i] > cell:
                at = i
                break
        self.tokens.insert(at, cell)

    def covered(self, cell: UInt32) -> Bool:
        """Whether a running attempt fetches `cell`."""
        for r in range(len(self.running)):
            for c in range(len(self.running[r].cells)):
                if self.running[r].cells[c] == cell:
                    return True
        return False

    def running_at(self, attempt: UInt32) -> Int:
        """The index of attempt `attempt` in `running`, or -1."""
        for r in range(len(self.running)):
            if self.running[r].attempt == attempt:
                return r
        return -1


struct _Attempt(Copyable, Movable):
    """One attempt (attempt.rs `Attempt`): GETs of the runs of `cells` from
    `source`, one after another."""

    var id: UInt64
    var op: UInt64
    var attempt: UInt32
    var spec: PackSpec
    var cells: List[UInt32]
    var source: Source
    var generation: Generation
    var kind: UInt8
    var class_: Class
    var client: ClientId
    var rank: Rank
    var permit: Optional[Permit]
    var runs: List[CellRun]
    var run: Int
    # The GET of the current run.
    var state: UInt8
    var get: UInt64
    var t0: UInt64
    var out_at: Optional[UInt64]
    # Whether the caller said the request left (`get_out`) since its send.
    var told_out: Bool
    var timer: UInt64
    var first_byte_ms: UInt64
    var stall_ms: UInt64
    var range_len: UInt64
    var signals: DriveSignals
    var deadline: UInt64
    var first_at: Optional[UInt64]
    var local: UInt64
    var local_before_first: UInt64
    # Where the part's bytes are in its cells (attempt.rs `Cells`).
    var next: UInt32
    var end: UInt32
    var cell_len: UInt64
    var left: UInt64
    var buf_slot: Int
    var buf_len: UInt64
    # The chunk being taken: its bytes not yet taken, and how far its
    # handling went (0: its first byte is being told, 1: counted, 2: copying).
    var in_chunk: Bool
    var chunk_left: UInt64
    var chunk_stage: UInt8
    var waiting_buf: UInt8
    var buf_asked: UInt64
    var verifying: UInt64
    var suspended: Bool
    var held: UInt8
    var held_error: Optional[_Fail]

    def __init__(
        out self,
        id: UInt64,
        op: UInt64,
        attempt: UInt32,
        spec: PackSpec,
        var cells: List[UInt32],
        source: Source,
        generation: Generation,
        kind: UInt8,
        class_: Class,
        client: ClientId,
        rank: Rank,
    ):
        self.id = id
        self.op = op
        self.attempt = attempt
        self.spec = spec.copy()
        self.cells = cells^
        self.source = source.copy()
        self.generation = generation
        self.kind = kind
        self.class_ = class_
        self.client = client
        self.rank = rank
        self.permit = None
        self.runs = List[CellRun]()
        self.run = 0
        self.state = GET_IDLE
        self.get = 0
        self.t0 = 0
        self.out_at = None
        self.told_out = False
        self.timer = 0
        self.first_byte_ms = 0
        self.stall_ms = 0
        self.range_len = 0
        self.signals = DriveSignals.none()
        self.deadline = 0
        self.first_at = None
        self.local = 0
        self.local_before_first = 0
        self.next = 0
        self.end = 0
        self.cell_len = 0
        self.left = 0
        self.buf_slot = -1
        self.buf_len = 0
        self.in_chunk = False
        self.chunk_left = 0
        self.chunk_stage = 0
        self.waiting_buf = BUF_NONE
        self.buf_asked = 0
        self.verifying = 0
        self.suspended = False
        self.held = HELD_NONE
        self.held_error = None

    def complete(self) -> Bool:
        """Whether every cell of the current run is received."""
        return self.next >= self.end

    def buffered(self) -> UInt64:
        """The bytes in the buffer of the current cell."""
        return self.buf_len if self.buf_slot >= 0 else UInt64(0)

    def part_left(self) -> UInt64:
        """The bytes the part can still take."""
        return self.left - self.buffered()


@fieldwise_init
struct _DeviceTime(Copyable, Movable):
    """When a device may next have a stall retry."""

    var device: DeviceRef
    var at: UInt64


@fieldwise_init
struct _Relocated(Copyable, Movable):
    """The answer of the `LOCATE` op `op` asked again."""

    var op: UInt64
    var resolved: UInt8


def cell_range_of(size: UInt64, cell: UInt32) -> Tuple[UInt64, UInt64]:
    """The offset and the length of `cell` of a pack of `size` bytes."""
    var start = UInt64(cell) * CELL_BYTES
    var end = start + CELL_BYTES
    if end > size:
        end = size
    return (start, end - start if end > start else UInt64(0))


struct _State[E: Entry](Movable):
    """Everything the engine knows, but its budget and its clock."""

    var config: EngineConfig
    # The time, in ms, the engine set before this step.
    var now: UInt64
    var q_demand: ClassQueue
    var q_prepare: ClassQueue
    var q_background: ClassQueue
    var fills: List[_Fill[Self.E]]
    var ops: List[_Op[Self.E]]
    var attempts: List[_Attempt]
    var timers: List[_Timer[Self.E]]
    var jobs: List[_Job]
    var waits: List[_Wait]
    var permits: List[_PermitWait]
    var actions: List[Action]
    var observations: List[Observation]
    var releases: List[Permit]
    var changed: List[UInt64]
    var buf_grants: List[UInt64]
    var dirty_grants: List[UInt64]
    var relocated: List[_Relocated]
    var book: DeviceBook
    var baselines: Baselines
    var stats: Stats
    var hedges: Int
    var stall_retry_at: List[_DeviceTime]
    var acquiring: List[Int]
    var next_seq: UInt64
    var next_id: UInt64
    var next_asker: UInt64
    var jitter: UInt64
    var wants: WantBook
    var dirty: Gate
    var slots: Gate
    var pool: BufferPool
    var bufs: Slab[Optional[SharedAlignedBuffer[PooledRegion]]]
    var free_bufs: List[Int]

    def __init__(out self, config: EngineConfig) raises:
        var count = config.buffer_bytes // CELL_BYTES
        if count < 1:
            count = 1
        self.config = config.copy()
        self.now = 0
        # `demand` is not held by the active-pack window.
        self.q_demand = ClassQueue(Int.MAX)
        self.q_prepare = ClassQueue(config.window_packs)
        self.q_background = ClassQueue(config.window_packs)
        self.fills = List[_Fill[Self.E]]()
        self.ops = List[_Op[Self.E]]()
        self.attempts = List[_Attempt]()
        self.timers = List[_Timer[Self.E]]()
        self.jobs = List[_Job]()
        self.waits = List[_Wait]()
        self.permits = List[_PermitWait]()
        self.actions = List[Action]()
        self.observations = List[Observation]()
        self.releases = List[Permit]()
        self.changed = List[UInt64]()
        self.buf_grants = List[UInt64]()
        self.dirty_grants = List[UInt64]()
        self.relocated = List[_Relocated]()
        self.book = DeviceBook()
        self.baselines = Baselines()
        self.stats = Stats()
        self.hedges = 0
        self.stall_retry_at = List[_DeviceTime]()
        self.acquiring = List[Int](length=3, fill=0)
        self.next_seq = 0
        self.next_id = 0
        self.next_asker = 0
        self.jitter = config.jitter_seed
        self.wants = WantBook(config.most_wants)
        self.dirty = Gate(config.dirty_cap_bytes)
        self.slots = Gate(count)
        self.pool = BufferPool(buffer_size=Int(CELL_BYTES), count=Int(count))
        self.bufs = Slab[Optional[SharedAlignedBuffer[PooledRegion]]]()
        self.free_bufs = List[Int]()

    # --- ids, actions, changes ---------------------------------------------

    def new_asker(mut self) -> UInt64:
        """A fresh number for a request that waits for a permit."""
        self.next_asker += 1
        return self.next_asker

    def new_id(mut self) -> UInt64:
        """A fresh id for a GET, a job, a timer, a wait or a `LOCATE`."""
        self.next_id += 1
        return self.next_id

    def emit(mut self, var action: Action):
        """Queues an action for the caller."""
        self.actions.append(action^)

    def bump(mut self, seq: UInt64):
        """Fill `seq` changed: its waits look again."""
        for i in range(len(self.changed)):
            if self.changed[i] == seq:
                return
        self.changed.append(seq)

    def jittered(mut self, ms: UInt64) -> UInt64:
        """The next jitter in `[0.5, 1.5)` of `ms` (splitmix64 from the
        configured seed)."""
        self.jitter = self.jitter + UInt64(0x9E3779B97F4A7C15)
        var z = self.jitter
        z = (z ^ (z >> 30)) * UInt64(0xBF58476D1CE4E5B9)
        z = (z ^ (z >> 27)) * UInt64(0x94D049BB133111EB)
        z ^= z >> 31
        var half = ms // 2
        return half + z % (ms if ms > 0 else UInt64(1))

    # --- lookups ------------------------------------------------------------

    def fill_at(self, seq: UInt64) -> Int:
        """The index of fill `seq`, or -1."""
        for i in range(len(self.fills)):
            if self.fills[i].seq == seq:
                return i
        return -1

    def op_at(self, id: UInt64) -> Int:
        """The index of op `id`, or -1."""
        for i in range(len(self.ops)):
            if self.ops[i].id == id:
                return i
        return -1

    def attempt_at(self, id: UInt64) -> Int:
        """The index of attempt `id`, or -1."""
        for i in range(len(self.attempts)):
            if self.attempts[i].id == id:
                return i
        return -1

    def attempt_of_get(self, get: UInt64) -> Int:
        """The index of the attempt whose GET is `get`, or -1."""
        if get == 0:
            return -1
        for i in range(len(self.attempts)):
            if self.attempts[i].get == get:
                return i
        return -1

    def job_at(self, id: UInt64) -> Int:
        """The index of job `id`, or -1."""
        for i in range(len(self.jobs)):
            if self.jobs[i].id == id:
                return i
        return -1

    # --- timers (engine.rs `Armed`) -------------------------------------------

    def arm(mut self, var timer: _Timer[Self.E]) -> UInt64:
        """Arms `timer`, counted in `Stats.armed` until it fires or is
        dropped; its id."""
        var id = timer.id
        self.stats.arm(timer.kind)
        self.timers.append(timer^)
        return id

    def new_timer(mut self, kind: UInt8, deadline: UInt64, target: UInt64) -> _Timer[Self.E]:
        """A timer of `kind` due at `deadline` for `target`, not yet armed."""
        return _Timer[Self.E](self.new_id(), kind, deadline, target)

    def disarm(mut self, id: UInt64):
        """Drops timer `id`, if it is armed."""
        if id == 0:
            return
        for i in range(len(self.timers)):
            if self.timers[i].id == id:
                var t = self.timers.pop(i)
                self.stats.disarm(t.kind)
                return

    # --- the fills (engine.rs `State`) ----------------------------------------

    def attach(mut self, spec: PackSpec) -> Int:
        """The index of the fill of `spec`'s pack, made (idle) if there is
        none; -1 for a pack of more than `UInt32.MAX` cells."""
        var cells = cell_count(spec.size)
        if not cells:
            return -1
        for i in range(len(self.fills)):
            if self.fills[i].spec.id == spec.id:
                return i
        self.next_seq += 1
        self.fills.append(_Fill[Self.E](self.next_seq, spec, cells.value()))
        return len(self.fills) - 1

    def want(mut self, i: Int, first: UInt32, count: UInt32, w: _Want) -> Bool:
        """`_Fill.want` of fill `i` against the engine's count of wants."""
        var book = self.wants.copy()
        var changed = self.fills[i].want(first, count, w, book)
        self.wants = book^
        return changed

    def drop_want(mut self, i: Int, cell: UInt32):
        """`_Fill.drop_want` of fill `i`."""
        var book = self.wants.copy()
        self.fills[i].drop_want(cell, book)
        self.wants = book^

    def clear_wants(mut self, i: Int):
        """`_Fill.clear_wants` of fill `i`."""
        var book = self.wants.copy()
        self.fills[i].clear_wants(book)
        self.wants = book^

    def fail_cells(mut self, i: Int, first: UInt32, end: UInt32):
        """`_Fill.fail` of fill `i`."""
        var book = self.wants.copy()
        self.fills[i].fail(first, end, book)
        self.wants = book^

    def _set_queue(mut self, c: Int, seq: UInt64, items: List[Queued], deactivate: Bool):
        if c == 0:
            self.q_demand.set_fill(seq, items)
            if deactivate:
                self.q_demand.deactivate(seq)
        elif c == 1:
            self.q_prepare.set_fill(seq, items)
            if deactivate:
                self.q_prepare.deactivate(seq)
        else:
            self.q_background.set_fill(seq, items)
            if deactivate:
                self.q_background.deactivate(seq)

    def pick_queue(mut self, c: Int, quantum: UInt64) -> Optional[Queued]:
        """The next item of class index `c`'s queue."""
        if c == 0:
            return self.q_demand.pick(quantum)
        if c == 1:
            return self.q_prepare.pick(quantum)
        return self.q_background.pick(quantum)

    def activate(mut self, c: Int, seq: UInt64):
        """Marks fill `seq` as partly filled in class index `c`'s queue."""
        if c == 0:
            self.q_demand.activate(seq)
        elif c == 1:
            self.q_prepare.activate(seq)
        else:
            self.q_background.activate(seq)

    def refresh(mut self, seq: UInt64) -> UInt8:
        """Requeues the items of fill `seq` (none once it is forgotten); the
        classes that gained items, as a mask."""
        var by_class = List[List[Queued]]()
        for _ in range(3):
            by_class.append(List[Queued]())
        var busy = List[Bool](length=3, fill=False)
        var i = self.fill_at(seq)
        if i >= 0:
            var book = self.wants.copy()
            var items = self.fills[i].items(self.config.sub_range_max_cells, book)
            self.wants = book^
            for k in range(len(items)):
                by_class[items[k][0].index()].append(items[k][1])
            for k in range(len(self.fills[i].ops)):
                busy[self.fills[i].ops[k].class_.index()] = True
            for k in range(len(self.fills[i].dispatching)):
                busy[self.fills[i].dispatching[k].class_.index()] = True
        var mask = UInt8(0)
        for c in range(3):
            var empty = len(by_class[c]) == 0
            self._set_queue(c, seq, by_class[c], empty and not busy[c])
            if not empty:
                mask |= UInt8(1) << UInt8(c)
        return mask

    def retire(mut self, seq: UInt64):
        """Ends the hold of fill `seq` on its entry when nothing of it is in
        progress or wanted, and forgets it then unless it is lost."""
        var i = self.fill_at(seq)
        if i < 0 or not self.fills[i].idle():
            return
        self.fills[i].set_hold(False)
        if self.fills[i].phase == PHASE_LOST:
            return
        _ = self.fills.pop(i)
        var none = List[Queued]()
        for c in range(3):
            self._set_queue(c, seq, none, True)

    # --- the budget's side ------------------------------------------------------

    def charge(self, class_: Class, source: Source) -> Charge:
        """The charge of a part from `source` at `class_`."""
        var devices = List[DeviceRef]()
        if source.kind == SOURCE_DEGRADED:
            devices = source.sources.copy()
        else:
            devices.append(source.device)
        return Charge(class_, source.charge(), devices^, Optional[NodeId](source.device.node_id()))

    def observe(mut self, var o: Observation):
        """Queues an observation for the budget."""
        self.observations.append(o^)

    def give_back(mut self, permit: Permit):
        """Queues a permit to give back to the budget."""
        self.releases.append(permit)

    # --- the cell buffers (pool.rs) -------------------------------------------

    def take_buffer(mut self, waiter: UInt64, class_: Class) -> Int:
        """A buffer for attempt `waiter`: its slot, or -1 while every buffer
        is in use (the attempt is let in later: `buf_grants`)."""
        if not self.slots.request(waiter, class_, 1):
            return -1
        return self.lease()

    def lease(mut self) -> Int:
        """Leases a buffer for a slot the gate let in. The gate's bound is the
        pool's count of buffers, so a buffer is free."""
        var leased = self.pool.lease()
        var slot: Int
        if len(self.free_bufs) > 0:
            slot = self.free_bufs.pop()
            _ = self.bufs.replace(slot, leased^)
        else:
            slot = len(self.bufs)
            self.bufs.append(leased^)
        return slot

    def release_slot(mut self, slot: Int):
        """Gives back the buffer of `slot` and its slot of the gate; the
        attempts the gate lets in are queued in `buf_grants`."""
        if slot < 0:
            return
        var none = Optional[SharedAlignedBuffer[PooledRegion]]()
        _ = self.bufs.replace(slot, none^)
        self.free_bufs.append(slot)
        var granted = self.slots.release(1)
        for k in range(len(granted)):
            self.buf_grants.append(granted[k])

    def release_unleased(mut self):
        """Gives back a slot the gate let in for an attempt that is gone
        before it took its buffer."""
        var granted = self.slots.release(1)
        for k in range(len(granted)):
            self.buf_grants.append(granted[k])

    def cancel_buffer(mut self, waiter: UInt64):
        """Takes back the queued request of attempt `waiter` for a buffer."""
        var granted = self.slots.cancel(waiter)
        for k in range(len(granted)):
            self.buf_grants.append(granted[k])

    def write_buffer(mut self, slot: Int, offset: UInt64, bytes: Span[UInt8, _]):
        """Copies `bytes` into the buffer of `slot` at `offset`."""
        if self.bufs[slot]:
            self.bufs[slot].value().copy_from_span_at(Int(offset), bytes)

    def release_dirty(mut self, n: UInt64):
        """Gives back `n` bytes of the dirty-byte cap; the ops it lets in are
        queued in `dirty_grants`."""
        var granted = self.dirty.release(n)
        for k in range(len(granted)):
            self.dirty_grants.append(granted[k])

    # --- an op's channel ------------------------------------------------------

    def deliver(mut self, op: UInt64, var event: _Event) -> Bool:
        """Sends `event` to op `op`: false when the op's channel is full, so
        its sender is suspended until the op takes it. The op is there and not
        ending: an op that ends aborts its attempts first and disarms its
        timers, the only senders (in Rust a send to an ended op fails and is
        ignored)."""
        var o = self.op_at(op)
        debug_assert[assert_mode="safe"](o >= 0 and not self.ops[o].ending, "an event for an op that ended")
        if len(self.ops[o].inbox) < 2 and len(self.ops[o].suspended) == 0:
            self.ops[o].inbox.append(event^)
            return True
        self.ops[o].suspended.append(event^)
        return False

    def drop_event(mut self, event: _Event):
        """Drops an event no op takes: a cell's buffer goes back."""
        if event.kind == EV_CELL:
            self.release_slot(event.slot)
