# =============================================================================
# testing_rig.mojo: the engine on the doubles of its tests, and the loop that
# drives it.
#
# A port of `Rig` of crates/tierstore-fetch/tests/support/mod.rs. The Rust
# rig runs the engine's tasks on a runtime; this engine does no I/O, so the
# rig is its caller: `run()` takes every action the engine hands out and
# answers it from the doubles, then delivers every event the scripts allow,
# and does so again until a whole pass changes nothing.
#
# - OPEN opens the entry in the `MemEntryStore` (`opened`), or answers
#   `open_failed` when the store refuses it.
# - LOCATE asks the `TestUpstream` (`located` or `locate_failed`).
# - GET takes the part's send steps, then its answer (testing_upstream.mojo):
#   `get_waiting`, `get_out`, `get_failed`, `get_answer`, then the chunks of
#   the body, each as far as the engine takes it (`get_chunk` may take part
#   of one, or none while the part waits for a buffer or room: the rest is
#   offered again on a later pass), then `get_failed` or `get_end`. A step or
#   a body held on a `TestGate` waits until the test adds a permit; a part
#   whose headers never come, or whose body stalls, stays as it is.
# - CANCEL drops the part: nothing more of it is delivered.
# - VERIFY hashes the job's bytes (`job_bytes`) with SHA-256 and answers
#   `verified` with whether they match the expected digest.
# - PUBLISH writes the job's bytes into the entry (`MemEntry.publish`), as
#   the `PublishGate` lets it (testing_entry.mojo), and answers `published`.
# - RECHECK reads the cell back and answers `rechecked`: none when the read
#   fails, a mismatch when there is no digest, else whether the bytes match.
# - REPORT is logged by the upstream.
#
# Time moves only by `advance(ms)`, which moves the shared `ManualClock` and
# runs. Nothing here sleeps or reads a wall clock.
# =============================================================================

from clock import ManualClock
from crypto import sha256
from tierstore_cache import CellRun, CellState, PackId

from .action import (
    ACTION_CANCEL,
    ACTION_GET,
    ACTION_LOCATE,
    ACTION_OPEN,
    ACTION_PUBLISH,
    ACTION_RECHECK,
    ACTION_REPORT,
    ACTION_VERIFY,
    Action,
    VERDICT_MATCH,
    VERDICT_MISMATCH,
    WaitId,
)
from .config import EngineConfig
from .engine import FetchEngine, JobReader
from .ids import ByteRange, Class, ClientId, Rank
from .stats import Stats
from .testing_budget import Pack, Response, TestBudget, generation, hot, location, responses_of, same_digest
from .testing_entry import MemEntry, MemEntryStore, PublishGate
from .testing_upstream import SEND_OUT, SEND_WAITING, Part, SendStep, TestUpstream
from .upstream import DeviceRef, Digest, GetRequest, Source, WaitOutcome

comptime TestEngine = FetchEngine[TestBudget, ManualClock, MemEntry]
"""The engine of the tests: on `TestBudget`, `ManualClock` and `MemEntry`."""

# The passes `run()` makes before it gives up on an engine that never
# settles (a fault of the engine: every pass that changes something moves
# a part, a job or a step on).
comptime _MOST_PASSES = 1_000_000

# The phases of a part the rig is answering.
comptime _STEPS = UInt8(0)
comptime _BODY = UInt8(1)
comptime _STILL = UInt8(2)
comptime _DONE = UInt8(3)


struct _Digester(JobReader):
    """Takes a job's SHA-256."""

    var digest: Digest

    def __init__(out self):
        self.digest = Digest(fill=0)

    def read[o: Origin](mut self, bytes: Span[UInt8, o]):
        self.digest = sha256(bytes)


struct _Copier(JobReader):
    """Copies a job's bytes."""

    var bytes: List[UInt8]

    def __init__(out self):
        self.bytes = List[UInt8]()

    def read[o: Origin](mut self, bytes: Span[UInt8, o]):
        self.bytes.extend(bytes)


struct _Get(Copyable, Movable):
    var id: UInt64
    var request: GetRequest
    var steps: List[SendStep]
    var step: Int
    var hold_begun: Bool
    var phase: UInt8
    var part: Optional[Part]
    var chunk: Int
    var at: Int
    var body_open: Bool

    def __init__(out self, id: UInt64, var request: GetRequest, var steps: List[SendStep]):
        self.id = id
        self.request = request^
        self.steps = steps^
        self.step = 0
        self.hold_begun = False
        self.phase = _STEPS
        self.part = None
        self.chunk = 0
        self.at = 0
        self.body_open = False


@fieldwise_init
struct _HeldPublish(Copyable, Movable):
    var job: UInt64
    var pack: PackId
    var cell: UInt32
    var bytes: List[UInt8]
    var written: Bool
    var ok: Bool


struct Rig(Movable):
    """An engine on fakes (module header). The test reaches the doubles
    through its fields, which share their state with the engine's."""

    var clock: ManualClock
    """The engine's clock; `advance` moves it."""
    var store: MemEntryStore
    """The entries the engine opens."""
    var upstream: TestUpstream
    """The upstream the rig answers from."""
    var budget: TestBudget
    """A handle on the engine's budget, to read its logs."""
    var publishes: PublishGate
    """When publishes return; off unless `gate_publishes()`."""
    var engine: TestEngine
    """The engine under test."""
    var _gets: List[_Get]
    var _held: List[_HeldPublish]

    def __init__(out self, permits: Int, config: EngineConfig) raises:
        """A rig with `permits` budget permits and `config`, at time 0."""
        self.clock = ManualClock(start_ns=0)
        self.store = MemEntryStore()
        self.upstream = TestUpstream()
        self.budget = TestBudget(permits)
        self.publishes = PublishGate()
        self.engine = TestEngine(self.budget.copy(), self.clock.copy(), config)
        self._gets = List[_Get]()
        self._held = List[_HeldPublish]()

    @staticmethod
    def default_rig() raises -> Rig:
        """A rig of 64 permits and the default config."""
        return Rig(64, EngineConfig())

    @staticmethod
    def for_pack(pack: Pack, permits: Int, config: EngineConfig) raises -> Rig:
        """A rig whose upstream holds `pack` at generation 1 in one hot copy
        on node 1 (the Rust tests' `rig_for`)."""
        var rig = Rig(permits, config)
        rig.add_hot(pack)
        return rig^

    def add_hot(self, pack: Pack) raises:
        """The upstream holds `pack` at generation 1 in one hot copy on
        node 1."""
        var sources = List[Source]()
        sources.append(hot(1, pack.size()))
        self.upstream.add(pack, location(generation(1), pack.size(), sources^))

    def gate_publishes(self):
        """From now on a publish is held until the test lets it return
        (`publishes.release`, `.open`, `.pass_key`): the Rust tests'
        `GatedStore`."""
        self.publishes.turn_on()

    # ---- What the tests ask of the engine ----

    def ensure(mut self, pack: Pack, runs: List[CellRun], class_: Class, client: ClientId, rank: Rank):
        """Asks the engine to fill `runs` of `pack`; `run()` does the
        work."""
        self.engine.ensure(pack.spec, runs, class_, client, rank)

    def ensure_all(mut self, pack: Pack, class_: Class, client: ClientId):
        """Asks the engine to fill every cell of `pack` at rank 0."""
        self.engine.ensure(pack.spec, all_cells(pack), class_, client, Rank(0))

    def wait(mut self, pack: Pack, range: ByteRange, client: ClientId) -> WaitId:
        """Starts a wait for `range` of `pack`; `run()` does the work."""
        return self.engine.wait(pack.spec, range, client)

    def outcome(self, id: WaitId) -> Optional[WaitOutcome]:
        """The outcome of wait `id`, once it has one."""
        return self.engine.outcome(id)

    def read(mut self, pack: Pack, range: ByteRange, client: ClientId) raises -> WaitOutcome:
        """Waits for `range` of `pack`, runs, and returns the wait's outcome
        (ending the wait). A wait that has no outcome once nothing more
        happens is refused."""
        var id = self.wait(pack, range, client)
        self.run()
        var got = self.outcome(id)
        if not got:
            raise Error(String("FetchError: the wait for ", range, " of `", pack.key(), "` did not end"))
        self.engine.end_wait(id)
        return got.value()

    def advance(mut self, ms: UInt64) raises:
        """Moves the clock on by `ms` and runs."""
        self.clock.advance_ns(ms * 1_000_000)
        self.run()

    # ---- The loop ----

    def run(mut self) raises:
        """Takes every action, delivers every event the scripts allow, and
        does so again until a whole pass changes nothing (module header)."""
        for _ in range(_MOST_PASSES):
            var changed = False
            while True:
                var a = self.engine.poll()
                if not a:
                    break
                self._do(a.value())
                changed = True
            if self._drive_gets():
                changed = True
            if self._drive_publishes():
                changed = True
            if not changed:
                return
        raise Error("FetchError: the engine did not settle")

    def _do(mut self, a: Action) raises:
        if a.kind == ACTION_OPEN:
            try:
                var entry = self.store.open(a.pack.value(), a.size)
                self.engine.opened(a.id, entry^)
            except:
                self.engine.open_failed(a.id)
        elif a.kind == ACTION_LOCATE:
            var answer = self.upstream.locate_as(a.key, a.class_)
            if answer.error:
                self.engine.locate_failed(a.id, answer.error.value())
            else:
                self.engine.located(a.id, answer.located.value())
        elif a.kind == ACTION_GET:
            var request = a.request.value().copy()
            var steps = self.upstream.sends_of(request.source.device)
            self._gets.append(_Get(a.id, request^, steps^))
        elif a.kind == ACTION_CANCEL:
            for i in range(len(self._gets)):
                if self._gets[i].id == a.id:
                    self._gets[i].phase = _DONE
        elif a.kind == ACTION_VERIFY:
            var digester = _Digester()
            self.engine.read_job(a.id, digester)
            var digest = digester.digest.copy()
            var verdict = VERDICT_MATCH if same_digest(digest, a.expected.value()) else VERDICT_MISMATCH
            self.engine.verified(a.id, verdict)
        elif a.kind == ACTION_PUBLISH:
            self._publish(a)
        elif a.kind == ACTION_RECHECK:
            self.engine.rechecked(a.id, self._recheck(a))
        elif a.kind == ACTION_REPORT:
            self.upstream.report(a.key, a.source.value(), a.range, a.report)

    def _recheck(self, a: Action) -> Optional[UInt8]:
        var entry = self.store.get(a.pack.value())
        if not entry:
            return None
        try:
            var bytes = entry.value().read_cell(a.cell)
            if not a.expected:
                return VERDICT_MISMATCH
            if same_digest(sha256(bytes), a.expected.value()):
                return VERDICT_MATCH
            return VERDICT_MISMATCH
        except:
            return None

    def _publish(mut self, a: Action) raises:
        var pack = a.pack.value().copy()
        var bytes = List[UInt8](capacity=Int(a.len))
        var copier = _Copier()
        self.engine.read_job(a.id, copier)
        bytes = copier.bytes.copy()
        var how = self.publishes.start(pack.key, a.cell)
        if how[0]:
            var entry = self.store.get(pack)
            if entry:
                var e = entry.value().copy()
                e.abandon(a.cell)
            self.publishes.returned()
            self.engine.published(a.id, False)
            return
        var held = _HeldPublish(a.id, pack^, a.cell, bytes^, False, False)
        if how[2]:
            held.ok = self._write(held)
            held.written = True
        if not how[1]:
            if not held.written:
                held.ok = self._write(held)
            self.publishes.returned()
            self.engine.published(a.id, held.ok)
            return
        self._held.append(held^)

    def _write(self, held: _HeldPublish) -> Bool:
        var entry = self.store.get(held.pack)
        if not entry:
            return False
        try:
            entry.value().publish(held.cell, held.bytes)
            return True
        except:
            return False

    def _drive_publishes(mut self) -> Bool:
        var changed = False
        while len(self._held) > 0 and self.publishes.may_return():
            var held = self._held.pop(0)
            if not held.written:
                held.ok = self._write(held)
            self.publishes.returned()
            self.engine.published(held.job, held.ok)
            changed = True
        return changed

    def _drive_gets(mut self) -> Bool:
        var changed = False
        var i = 0
        while i < len(self._gets):
            if self._drive_get(i):
                changed = True
            i += 1
        var live = List[_Get]()
        for j in range(len(self._gets)):
            if self._gets[j].phase != _DONE:
                live.append(self._gets[j].copy())
        self._gets = live^
        return changed

    def _drive_get(mut self, i: Int) -> Bool:
        """Moves part `i` on as far as its script and the engine let it;
        whether anything was delivered."""
        var changed = False
        var id = self._gets[i].id
        if self._gets[i].phase == _STEPS:
            while self._gets[i].step < len(self._gets[i].steps):
                var step = self._gets[i].steps[self._gets[i].step].copy()
                if step.kind == SEND_WAITING:
                    self.engine.get_waiting(id)
                elif step.kind == SEND_OUT:
                    self.engine.get_out(id)
                else:
                    if not self._gets[i].hold_begun:
                        self.upstream.begin_hold()
                        self._gets[i].hold_begun = True
                        changed = True
                    if not step.gate.value().take():
                        return changed
                    self._gets[i].hold_begun = False
                self._gets[i].step += 1
                changed = True
                if self._gets[i].phase == _DONE:
                    return changed
            var part = self.upstream.answer(self._gets[i].request)
            changed = True
            if part.failure:
                self._gets[i].phase = _DONE
                self.engine.get_failed(id, part.failure.value())
                return changed
            if not part.answers:
                self._gets[i].phase = _STILL
                return changed
            self._gets[i].phase = _BODY
            var g = part.generation
            var signals = part.signals
            self._gets[i].part = part^
            self.engine.get_answer(id, g, signals)
        if self._gets[i].phase != _BODY:
            return changed
        # The part is taken out while its body is delivered, so the engine
        # is called with no borrow of the rig's parts held.
        var body = self._gets[i].part.take()
        if self._drive_body(i, id, body):
            changed = True
        self._gets[i].part = body^
        return changed

    def _drive_body(mut self, i: Int, id: UInt64, part: Part) -> Bool:
        var changed = False
        if part.gate and not self._gets[i].body_open:
            if not part.gate.value().take():
                return False
            self._gets[i].body_open = True
            changed = True
        while self._gets[i].chunk < len(part.chunks):
            var c = self._gets[i].chunk
            var at = self._gets[i].at
            if at >= len(part.chunks[c]):
                self._gets[i].chunk += 1
                self._gets[i].at = 0
                continue
            if not self.engine.wants_bytes(id):
                return changed
            var took = self.engine.get_chunk(id, Span(part.chunks[c])[at:])
            if took == 0:
                return changed
            self._gets[i].at += took
            changed = True
        if part.end_error:
            self._gets[i].phase = _DONE
            self.engine.get_failed(id, part.end_error.value())
            return True
        if part.ends:
            self._gets[i].phase = _DONE
            self.engine.get_end(id)
            return True
        self._gets[i].phase = _STILL
        return changed

    # ---- What the tests read ----

    def stats(self) -> Stats:
        """The engine's counters now."""
        return self.engine.stats()

    def entry(self, pack: Pack) raises -> MemEntry:
        """The entry of `pack`; refused when there is none."""
        var e = self.store.get(pack.spec.id)
        if not e:
            raise Error(String("FetchError: no entry of `", pack.key(), "`"))
        return e.value().copy()

    def entry_bytes(self, pack: Pack, offset: UInt64, len: UInt64) raises -> List[UInt8]:
        """The bytes of `pack` the entry holds in `offset` to
        `offset + len - 1`."""
        return self.entry(pack).bytes(offset, offset + len)

    def cells(self, pack: Pack) raises -> List[CellState]:
        """The state of every cell of `pack`'s entry."""
        return self.entry(pack).states()

    def present(self, pack: Pack) raises -> Int:
        """The present cells of `pack`'s entry."""
        var states = self.cells(pack)
        var n = 0
        for i in range(len(states)):
            if states[i] == CellState.PRESENT:
                n += 1
        return n

    def get_ranges(self, pack: Pack) -> List[ByteRange]:
        """The ranges of the GETs of `pack` answered so far, in order."""
        var out = List[ByteRange]()
        var gets = self.upstream.gets()
        for i in range(len(gets)):
            if gets[i].key == pack.key():
                out.append(gets[i].range)
        return out^

    def gets_open(self) -> Int:
        """The parts the rig is still answering (held, silent, stalled or
        waiting for the engine to take bytes)."""
        var n = 0
        for i in range(len(self._gets)):
            if self._gets[i].phase != _DONE:
                n += 1
        return n

    def publishes_held(self) -> Int:
        """The publishes the gate holds now."""
        return len(self._held)

    def dirty_gauge(self) -> UInt64:
        """The bytes handed to publish whose publish has not returned (the
        Rust rig's `dirty_bytes` gauge)."""
        return self.engine.stats().dirty_bytes

    def writeback_stalls(self) -> UInt64:
        """The cells that waited for the dirty-byte cap (the samples of
        the Rust rig's `writeback_stall_seconds`)."""
        return self.engine.stats().dirty_stalls

    def responses(self, device: DeviceRef) -> List[Response]:
        """The responses of `device` the budget was told of, in order."""
        return responses_of(self.budget, device)


# ---- What the tests check GET ranges with ----


def all_cells(pack: Pack) -> List[CellRun]:
    """Every cell of `pack`, as one run."""
    var cells = UInt32((pack.size() + (UInt64(1) << 20) - 1) >> 20)
    return [CellRun(UInt32(0), cells)]


def sorted_ranges(ranges: List[ByteRange]) -> List[ByteRange]:
    """`ranges`, ascending by offset, then length."""
    var out = ranges.copy()
    for i in range(1, len(out)):
        var j = i
        while j > 0 and (
            out[j - 1].offset > out[j].offset
            or (out[j - 1].offset == out[j].offset and out[j - 1].len > out[j].len)
        ):
            var t = out[j - 1]
            out[j - 1] = out[j]
            out[j] = t
            j -= 1
    return out^


def disjoint(ranges: List[ByteRange]) -> Bool:
    """Whether no range of the ascending `ranges` overlaps the next."""
    for i in range(1, len(ranges)):
        if ranges[i - 1].offset + ranges[i - 1].len > ranges[i].offset:
            return False
    return True


def total_len(ranges: List[ByteRange]) -> UInt64:
    """The bytes of `ranges`, summed."""
    var n = UInt64(0)
    for i in range(len(ranges)):
        n += ranges[i].len
    return n
