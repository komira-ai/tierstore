# =============================================================================
# engine.mojo: `FetchEngine`, the fetch engine of a cache node.
#
# A port of crates/tierstore-fetch/src/engine.rs (`FetchEngine`, `Engine`)
# as a state machine that does no I/O and never waits: it hands its caller
# an `Action` for each piece of I/O (`poll`), and takes each result back as
# an event (`opened`, `located`, `get_chunk`, `published`, ...) under the
# action's id. An event for an id the engine no longer knows is ignored.
#
# Time is the injected clock, read in ms. Every sleep of the Rust engine is a
# timer of the engine's table, fired by `poll` once its deadline has come.
#
# `poll` does, in this order: fire the due timers (by deadline, then in the
# order they were armed), let the waits of every changed fill look again,
# then pick items by class and ask the budget for a permit for each waiting
# request, in FIFO order, until nothing more starts; then it returns the first queued action. Every
# event method does its work at once (the ops take their events, buffers and
# room on the dirty-byte cap go to their waiters, the waits look again) and
# queues actions; it never calls back into the caller.
# =============================================================================

from clock import Clock

from .action import Action, WaitId
from .attempt import (
    attempt_granted,
    buffer_granted,
    fire_attempt_timer,
    get_answer as _get_answer,
    get_chunk as _get_chunk,
    get_end as _get_end,
    get_failed as _get_failed,
    get_out as _get_out,
    get_waiting as _get_waiting,
    verified as _verified,
    wants_bytes as _wants_bytes,
)
from .budget import Budget
from .config import EngineConfig
from .engine_pump import granted_dispatch, pick
from .engine_state import _State
from .engine_waits import end_wait as _end_wait
from .engine_waits import ensure as _ensure
from .engine_waits import settle_waits, wait_outcome, wait_start
from .entry import Entry
from .ids import ByteRange, Class, ClientId, Generation, Rank
from .op import dirty_granted, fire_op_timer, op_published, op_relocated, op_step
from .resolve import fire_locate, fire_lost_ttl, locating
from .resolve import located as _located
from .resolve import locate_failed as _locate_failed
from .resolve import open_failed as _open_failed
from .resolve import opened as _opened
from .settle import fire_bad_cell, fire_evict_poll
from .settle import rechecked as _rechecked
from .stats import (
    TIMER_BACKOFF,
    TIMER_BAD_CELL,
    TIMER_EVICT_POLL,
    TIMER_FIRST_BYTE,
    TIMER_HEDGE,
    TIMER_LOCATE,
    TIMER_LOST_TTL,
    TIMER_STALL,
    Stats,
)
from tierstore_cache import CellRun
from .upstream import DeviceRef, DriveSignals, Located, PackSpec, UpstreamError, WaitOutcome


trait JobReader(Movable):
    """What reads the bytes of a job of the engine (`FetchEngine.read_job`):
    the caller's hash or write of a cell, over the engine's pooled buffer."""

    def read[o: Origin](mut self, bytes: Span[UInt8, o]):
        """Takes the job's bytes, all in one span."""
        ...


struct FetchEngine[B: Budget, C: Clock, E: Entry](Movable):
    """The fetch engine of a cache node (module header): fills packs' cells
    from the upstream, driven by its caller through `poll` and the event
    methods."""

    var _budget: Self.B
    var _clock: Self.C
    var _st: _State[Self.E]

    def __init__(out self, var budget: Self.B, var clock: Self.C, config: EngineConfig) raises:
        """An engine on `budget` and `clock`, with a pool of
        `max(config.buffer_bytes // CELL_BYTES, 1)` cell buffers. Raises
        `FetchError: ...` when the pool cannot be mapped."""
        self._budget = budget^
        self._clock = clock^
        self._st = _State[Self.E](config)

    # --- what the engine is asked -------------------------------------------

    def ensure(mut self, pack: PackSpec, runs: List[CellRun], class_: Class, client: ClientId, rank: Rank):
        """Wants `runs` of `pack` filled at `class_` for `client` at `rank`
        (`Engine::ensure`)."""
        self._tick()
        _ensure(self._st, pack, runs, class_, client, rank)
        self._settle()

    def wait(mut self, pack: PackSpec, range: ByteRange, client: ClientId) -> WaitId:
        """Starts a wait for `range` of `pack` for `client` (`Engine::wait`):
        its ticket; `outcome` gives its answer once it has one."""
        self._tick()
        var id = wait_start(self._st, pack, range, client)
        self._settle()
        return WaitId(id)

    def outcome(self, id: WaitId) -> Optional[WaitOutcome]:
        """The answer of wait `id`: none while it waits, or for a wait that
        was ended."""
        return wait_outcome(self._st, id.value)

    def end_wait(mut self, id: WaitId):
        """Ends wait `id`, answered or not (the Rust wait's drop)."""
        self._tick()
        _end_wait(self._st, id.value)
        self._settle()

    def observe_signals(mut self, device: DeviceRef, signals: DriveSignals):
        """Takes in what a storage node said about one of its devices outside
        a part: the queue waits and drive states the copy choice and the
        hedge read."""
        self._st.book.signals(device, signals)

    def stats(self) -> Stats:
        """The counters now."""
        var s = self._st.stats.copy()
        s.wants(self._st.wants.held(), self._st.wants.limit(), self._st.wants.declined(), UInt64(len(self._st.fills)))
        s.memory(self._st.slots.level(), self._st.dirty.level())
        return s^

    def budget(ref self) -> ref [self._budget] Self.B:
        """The engine's budget."""
        return self._budget

    # --- driving --------------------------------------------------------------

    def poll(mut self) -> Optional[Action]:
        """Fires the due timers, lets the waits look again, starts what can
        start; then the next action for the caller, if any."""
        self._tick()
        self._fire_timers()
        self._settle()
        while self._pump():
            self._settle()
        self._flush()
        if len(self._st.actions) == 0:
            return None
        return self._st.actions.pop(0)

    def busy(self) -> Bool:
        """Whether actions are queued for the caller."""
        return len(self._st.actions) > 0

    # --- events ---------------------------------------------------------------

    def opened(mut self, fill: UInt64, var entry: Self.E):
        """The entry of `ACTION_OPEN` `fill` is open."""
        self._tick()
        _opened(self._st, fill, entry^)
        self._settle()

    def open_failed(mut self, fill: UInt64):
        """The entry of `ACTION_OPEN` `fill` did not open."""
        self._tick()
        _open_failed(self._st, fill)
        self._settle()

    def located(mut self, id: UInt64, answer: Located):
        """The answer of `ACTION_LOCATE` `id`."""
        self._tick()
        var i = locating(self._st, id)
        if i >= 0:
            var part_size = self._budget.part_size(self._st.fills[i].spec.size)
            _located(self._st, i, answer, part_size)
        self._settle()

    def locate_failed(mut self, id: UInt64, error: UpstreamError):
        """`ACTION_LOCATE` `id` failed."""
        self._tick()
        _locate_failed(self._st, id)
        self._settle()

    def get_waiting(mut self, get: UInt64):
        """The request of `ACTION_GET` `get` waits in the caller's process
        (for a connection): no pre-first-byte timer runs for it now."""
        self._tick()
        _get_waiting(self._st, get)
        self._settle()

    def get_out(mut self, get: UInt64):
        """The request of `ACTION_GET` `get` left the caller's process now (a
        GET is out from its `ACTION_GET` until told otherwise)."""
        self._tick()
        _get_out(self._st, get)
        self._settle()

    def get_answer(mut self, get: UInt64, generation: Generation, signals: DriveSignals):
        """`ACTION_GET` `get` answered: its copy's generation and the drive's
        signals; its body follows (`get_chunk`, then `get_end` or
        `get_failed`)."""
        self._tick()
        _get_answer(self._st, get, generation, signals)
        self._settle()

    def get_failed(mut self, get: UInt64, error: UpstreamError):
        """`ACTION_GET` `get` failed, before its answer or in its body."""
        self._tick()
        _get_failed(self._st, get, error)
        self._settle()

    def get_chunk(mut self, get: UInt64, bytes: Span[UInt8, _]) -> Int:
        """Bytes of `get`'s body: how many were taken. Fewer than offered
        while the part waits for a buffer, a verdict or its op's room; the
        caller offers the rest when `wants_bytes(get)`."""
        self._tick()
        var n = _get_chunk(self._st, get, bytes)
        self._settle()
        return n

    def wants_bytes(self, get: UInt64) -> Bool:
        """Whether a chunk of `get` offered now would be taken."""
        return _wants_bytes(self._st, get)

    def get_end(mut self, get: UInt64):
        """The body of `get` ended."""
        self._tick()
        _get_end(self._st, get)
        self._settle()

    def read_job[R: JobReader](self, job: UInt64, mut reader: R):
        """Hands `reader` the bytes of `ACTION_VERIFY` or `ACTION_PUBLISH` job
        `job`, in one span (nothing for a job the engine no longer knows)."""
        var j = self._st.job_at(job)
        if j < 0 or self._st.jobs[j].slot < 0:
            return
        var slot = self._st.jobs[j].slot
        var n = Int(self._st.jobs[j].len)
        reader.read(self._st.bufs[slot].value().view_range_ro(0, n).into_span())

    def verified(mut self, job: UInt64, verdict: UInt8):
        """The verdict (`VERDICT_*`) of `ACTION_VERIFY` `job`."""
        self._tick()
        _verified(self._st, job, verdict)
        self._settle()

    def published(mut self, job: UInt64, ok: Bool):
        """`ACTION_PUBLISH` `job` returned: published (`ok`) or failed."""
        self._tick()
        op_published(self._st, job, ok)
        self._settle()

    def rechecked(mut self, job: UInt64, verdict: Optional[UInt8]):
        """The verdict of `ACTION_RECHECK` `job` (none: the read failed)."""
        self._tick()
        _rechecked(self._st, job, verdict)
        self._settle()

    # --- the work -----------------------------------------------------------

    def _tick(mut self):
        self._st.now = self._clock.now_ns() // 1_000_000

    def _flush(mut self):
        """Hands the queued observations and permits to the budget."""
        for k in range(len(self._st.observations)):
            self._budget.observe(self._st.observations[k])
        self._st.observations.clear()
        for k in range(len(self._st.releases)):
            self._budget.release(self._st.releases[k])
        self._st.releases.clear()

    def _work(mut self):
        """Grants the permits given back, hands out buffers and room on the
        cap, tells ops the answers of their `LOCATE`s, and lets the ops take
        their events, until none of it is left."""
        while True:
            var progress = False
            # A permit given back goes to a waiting request before the ops
            # take their events, as in Rust the budget wakes its waiting
            # askers before the op whose attempt ended hears it.
            if len(self._st.releases) > 0:
                while self._grant_one():
                    progress = True
            while len(self._st.buf_grants) > 0:
                var id = self._st.buf_grants.pop(0)
                buffer_granted(self._st, id)
                progress = True
            while len(self._st.dirty_grants) > 0:
                var id = self._st.dirty_grants.pop(0)
                dirty_granted(self._st, id)
                progress = True
            while len(self._st.relocated) > 0:
                var r = self._st.relocated.pop(0)
                op_relocated(self._st, r.op, r.resolved)
                progress = True
            if op_step(self._st):
                progress = True
            if not progress:
                break
        self._flush()

    def _settle(mut self):
        """The work, then the waits of the changed fills, until both rest."""
        while True:
            self._work()
            if not settle_waits(self._st):
                break
        self._flush()

    def _fire_timers(mut self):
        """Fires every timer due now, by deadline then arming order."""
        while True:
            var at = -1
            for k in range(len(self._st.timers)):
                ref t = self._st.timers[k]
                if t.deadline > self._st.now:
                    continue
                if at < 0:
                    at = k
                    continue
                ref best = self._st.timers[at]
                if t.deadline < best.deadline or (t.deadline == best.deadline and t.id < best.id):
                    at = k
            if at < 0:
                return
            var timer = self._st.timers.pop(at)
            self._st.stats.disarm(timer.kind)
            var kind = timer.kind
            if kind == TIMER_FIRST_BYTE or kind == TIMER_STALL:
                fire_attempt_timer(self._st, timer^)
            elif kind == TIMER_HEDGE or kind == TIMER_BACKOFF:
                fire_op_timer(self._st, timer^)
            elif kind == TIMER_LOCATE:
                fire_locate(self._st, timer.target)
            elif kind == TIMER_BAD_CELL:
                fire_bad_cell(self._st, timer^)
            elif kind == TIMER_LOST_TTL:
                fire_lost_ttl(self._st, timer.target, timer.mark)
            elif kind == TIMER_EVICT_POLL:
                fire_evict_poll(self._st, timer.target)
            self._settle()

    def _pump(mut self) -> Bool:
        """Picks items by class, then grants permits to the requests waiting
        for one while the budget gives any; whether anything started."""
        var progress = False
        var quantum = self._budget.part_size(UInt64.MAX)
        for c in range(3):
            while pick(self._st, c, quantum):
                progress = True
        while self._grant_one():
            progress = True
            self._work()
        return progress

    def _grant_one(mut self) -> Bool:
        """Asks the budget for a permit for each request waiting for one, in
        order (the permits given back are handed to the budget first), and
        grants the first it gives one; whether it did."""
        self._flush()
        for k in range(len(self._st.permits)):
            var permit = self._budget.acquire(self._st.permits[k].asker, self._st.permits[k].charge)
            if not permit:
                continue
            var w = self._st.permits.pop(k)
            if w.dispatch:
                granted_dispatch(self._st, w.dispatch.value(), permit.value())
            else:
                attempt_granted(self._st, w.attempt, permit.value())
            return True
        return False
