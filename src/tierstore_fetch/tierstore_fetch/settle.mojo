# =============================================================================
# settle.mojo: the cells a waiter or an op leaves to settle later, and the
# look at a fill's cells that finds them.
#
# A port of crates/tierstore-fetch/src/settle.rs and of `scan` and `nudge` of
# engine.rs:
#
# - `scan` looks at some cells of a fill's entry: the absent ones (to be
#   wanted), the `recheck` ones, whether one is being evicted or fetched by an
#   op, and the first one a wait fails on (`bad`, an unknown byte, or claimed
#   by no op of the engine).
# - `nudge` starts what a scan found that needs no fetch: the re-check of a
#   `recheck` cell (`ACTION_RECHECK`, answered by `rechecked`: present on a
#   match, absent on a mismatch, a failed read or a pack with no digest for
#   it), and a second look after `evicting_poll_ms` at a cell the evictor
#   owns (timer `TIMER_EVICT_POLL`).
# - a `bad` cell becomes absent again after `bad_cell_ms` (timer
#   `TIMER_BAD_CELL`, `SETTLE_EXPIRE_BAD`).
# =============================================================================

from tierstore_cache import CellState

from .action import VERDICT_MATCH, Action
from .entry import SETTLE_EXPIRE_BAD, SETTLE_RECHECK_FAILED, SETTLE_RECHECK_OK, Entry
from .engine_state import JOB_RECHECK, _Job, _State, _Timer
from .stats import TIMER_BAD_CELL, TIMER_EVICT_POLL
from .upstream import Digest


struct _Scan(Copyable, Movable):
    """What one look at some cells of a fill found (engine.rs `Scan`)."""

    var need: List[UInt32]
    var recheck: List[UInt32]
    var evicting: Bool
    var claimed: Bool
    var failed: Optional[UInt32]

    def __init__(out self):
        self.need = List[UInt32]()
        self.recheck = List[UInt32]()
        self.evicting = False
        self.claimed = False
        self.failed = None


def scan[E: Entry](st: _State[E], i: Int, cells: List[UInt32]) -> _Scan:
    """Looks at `cells` of fill `i`'s entry."""
    var s = _Scan()
    for k in range(len(cells)):
        var c = cells[k]
        var state = st.fills[i].state_of(c)
        if not state:
            if not s.failed:
                s.failed = c
            continue
        var v = state.value()
        if v == CellState.PRESENT:
            pass
        elif v == CellState.ABSENT:
            s.need.append(c)
        elif v == CellState.CLAIMED:
            var owned = UInt64(c) in st.fills[i].owner
            if owned:
                s.claimed = True
            elif not s.failed:
                s.failed = c
        elif v == CellState.RECHECK:
            s.recheck.append(c)
        elif v == CellState.EVICTING:
            s.evicting = True
        elif not s.failed:
            s.failed = c
    return s^


def nudge[E: Entry](mut st: _State[E], i: Int, s: _Scan):
    """Starts what `s` found needs no fetch: the re-check of its `recheck`
    cells, and a second look at cells the evictor owns."""
    var poll = s.evicting and not st.fills[i].evict_poll
    if poll:
        st.fills[i].evict_poll = True
        var t = st.new_timer(TIMER_EVICT_POLL, st.now + st.config.evicting_poll_ms, st.fills[i].seq)
        _ = st.arm(t^)
    for k in range(len(s.recheck)):
        var c = s.recheck[k]
        if UInt64(c) in st.fills[i].rechecking:
            continue
        st.fills[i].rechecking[UInt64(c)] = True
        _recheck(st, i, c)


def _recheck[E: Entry](mut st: _State[E], i: Int, cell: UInt32):
    var expected = Optional[Digest]()
    if st.fills[i].spec.digests:
        expected = st.fills[i].spec.digests.value().cell_digest(cell)
    var job = st.new_id()
    st.jobs.append(_Job(job, JOB_RECHECK, -1, 0, st.fills[i].seq, st.fills[i].seq, cell, not expected))
    st.emit(Action.recheck(job, st.fills[i].spec.id, cell, expected))


def rechecked[E: Entry](mut st: _State[E], job: UInt64, verdict: Optional[UInt8]):
    """The answer of a re-check: the cell is settled, and the fill requeues.
    No verdict (the read failed), a mismatch, or no digest for the cell fails
    it."""
    var j = st.job_at(job)
    if j < 0 or st.jobs[j].kind != JOB_RECHECK:
        return
    var done = st.jobs.pop(j)
    var ok = Bool(verdict) and verdict.value() == VERDICT_MATCH and not done.no_digest
    var how = SETTLE_RECHECK_OK if ok else SETTLE_RECHECK_FAILED
    var i = st.fill_at(done.seq)
    # A fill with a re-check in flight is not idle, so it is not forgotten.
    debug_assert[assert_mode="safe"](i >= 0, "a re-check of a fill that is gone")
    if st.fills[i].entry:
        _ = st.fills[i].entry.value().settle(done.cell, how)
    _ = st.fills[i].rechecking.pop(UInt64(done.cell), False)
    _ = st.refresh(done.seq)
    st.retire(done.seq)
    st.bump(done.seq)


def arm_bad_expiry[E: Entry](mut st: _State[E], seq: UInt64, entry: E, cell: UInt32):
    """After `bad_cell_ms` the bad `cell` of fill `seq` becomes absent
    again."""
    var t = st.new_timer(TIMER_BAD_CELL, st.now + st.config.bad_cell_ms, seq)
    t.cell = cell
    t.entry = entry.copy()
    _ = st.arm(t^)


def fire_bad_cell[E: Entry](mut st: _State[E], var timer: _Timer[E]):
    """A bad cell's expiry: `bad -> absent`."""
    if timer.entry:
        _ = timer.entry.value().settle(timer.cell, SETTLE_EXPIRE_BAD)
    var i = st.fill_at(timer.target)
    if i >= 0:
        _ = st.fills[i].mismatches.pop(UInt64(timer.cell), 0)
    st.retire(timer.target)
    st.bump(timer.target)


def fire_evict_poll[E: Entry](mut st: _State[E], seq: UInt64):
    """The second look at cells the evictor owned: the fill requeues what
    became absent."""
    var i = st.fill_at(seq)
    if i >= 0:
        st.fills[i].evict_poll = False
    _ = st.refresh(seq)
    st.bump(seq)
