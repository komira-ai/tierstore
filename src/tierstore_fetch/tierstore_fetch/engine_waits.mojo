# =============================================================================
# engine_waits.mojo: the engine's `ensure` and its waits.
#
# A port of `Engine::ensure`, `Engine::wait`, `look` and `check` of
# crates/tierstore-fetch/src/engine.rs. A wait is a ticket (`_Wait`): it is
# looked at when it starts and again whenever its fill changed (the Rust
# fill's `bump`), until it has its answer:
#
# - `ready` once every cell of its run is present, but not while an op still
#   owns a cell of the run (its publish made the cell present before the op
#   heard it returned);
# - `eio(cell)` for a `bad` cell, an unknown byte, a claimed cell no op of the
#   engine owns, or a cell that failed since the wait started;
# - `lost` while the fill is lost;
# - any answer waits while an op of the fill is ending.
#
# Until then the cells it needs are wanted at `demand` for its client (at the
# rank they were wanted at), and an idle fill starts. A wait counts in its
# fill's waiters, which keeps the fill, until it has its answer or is ended.
# =============================================================================

from tierstore_cache import CellRun
from tierstore_cache.cells import CELL_SHIFT

from .entry import Entry
from .engine_state import _State, _Wait
from .fill import PHASE_IDLE, PHASE_LOST, _Want
from .ids import ByteRange, Class, ClientId, Rank
from .plan import cell_count
from .resolve import start
from .settle import _Scan, nudge, scan
from .upstream import PackSpec, WaitOutcome


def ensure[E: Entry](mut st: _State[E], pack: PackSpec, runs: List[CellRun], class_: Class, client: ClientId, rank: Rank):
    """Wants `runs` of `pack` at `class_` for `client` at `rank`, and starts
    the fill if it is idle."""
    var declined_before = st.wants.declined()
    var i = st.attach(pack)
    if i < 0:
        return
    var seq = st.fills[i].seq
    var go = False
    if st.fills[i].phase != PHASE_LOST:
        var w = _Want(class_, client, rank)
        for r in range(len(runs)):
            _ = st.want(i, runs[r].first, runs[r].count, w)
        if len(runs) > 0:
            st.fills[i].touch_len(runs[0].first, runs[0].count)
        # Prepare of a pack whose cells are `recheck` or being evicted settles
        # them too, as a waiter would.
        if st.fills[i].entry:
            var cells = List[UInt32]()
            for r in range(len(runs)):
                var c = UInt64(runs[r].first)
                while c < runs[r].end():
                    cells.append(UInt32(c))
                    c += 1
            var s = scan(st, i, cells)
            nudge(st, i, s)
        # A hint the bound declined whole leaves nothing to look up.
        var all_declined = st.wants.declined() > declined_before and len(st.fills[i].wants) == 0
        go = st.fills[i].phase == PHASE_IDLE and not all_declined
    if go:
        start(st, seq)
    else:
        _ = st.refresh(seq)
    st.retire(seq)


def wait_start[E: Entry](mut st: _State[E], pack: PackSpec, range: ByteRange, client: ClientId) -> UInt64:
    """Starts a wait for `range` of `pack`; its id."""
    var id = st.new_id()
    if range.len == 0:
        st.waits.append(_Wait(id, 0, CellRun(0, 0), client, 0, Optional(WaitOutcome.ready()), False))
        return id
    var q = range.offset >> UInt64(CELL_SHIFT)
    var first_cell = UInt32(q) if q <= UInt64(UInt32.MAX) else UInt32.MAX
    var run = range.cells()
    var cells = cell_count(pack.size)
    var i = -1
    if run and cells and run.value().first < cells.value():
        i = st.attach(pack)
    if i < 0:
        st.waits.append(_Wait(id, 0, CellRun(0, 0), client, 0, Optional(WaitOutcome.eio(first_cell)), False))
        return id
    var r = run.value()
    var left = cells.value() - r.first
    var clipped = CellRun(r.first, r.count if r.count < left else left)
    st.fills[i].waiters += 1
    var since = st.fills[i].events
    st.waits.append(_Wait(id, st.fills[i].seq, clipped, client, since, None, True))
    check(st, len(st.waits) - 1)
    return id


def wait_outcome[E: Entry](st: _State[E], id: UInt64) -> Optional[WaitOutcome]:
    """The answer of wait `id`, once it has one."""
    for w in range(len(st.waits)):
        if st.waits[w].id == id:
            return st.waits[w].outcome
    return None


def end_wait[E: Entry](mut st: _State[E], id: UInt64):
    """Drops wait `id` (answered or not)."""
    for w in range(len(st.waits)):
        if st.waits[w].id == id:
            var done = st.waits.pop(w)
            if done.counted:
                _uncount(st, done.seq)
            return


def _uncount[E: Entry](mut st: _State[E], seq: UInt64):
    var i = st.fill_at(seq)
    if i >= 0 and st.fills[i].waiters > 0:
        st.fills[i].waiters -= 1
    st.retire(seq)


def _decide[E: Entry](mut st: _State[E], w: Int, outcome: WaitOutcome):
    st.waits[w].outcome = outcome
    if st.waits[w].counted:
        st.waits[w].counted = False
        _uncount(st, st.waits[w].seq)


def settle_waits[E: Entry](mut st: _State[E]) -> Bool:
    """Looks again at the waits of every fill that changed; whether any
    fill had."""
    var any = False
    while len(st.changed) > 0:
        any = True
        var changed = st.changed.copy()
        st.changed = List[UInt64]()
        for k in range(len(changed)):
            var w = 0
            while w < len(st.waits):
                if not st.waits[w].outcome and st.waits[w].seq == changed[k]:
                    check(st, w)
                w += 1
    return any


def check[E: Entry](mut st: _State[E], w: Int):
    """One look at the cells wait `w` is for: its answer, or (the cells it
    needs wanted at `demand`) none, to look again at the next change."""
    var seq = st.waits[w].seq
    var i = st.fill_at(seq)
    # A wait not yet answered counts among its fill's waiters, so the fill is
    # not idle and is not forgotten (`retire`).
    debug_assert[assert_mode="safe"](i >= 0, "a wait whose fill is gone")
    var run = st.waits[w].run
    var client = st.waits[w].client
    var since = st.waits[w].since
    var cells = List[UInt32]()
    var c = UInt64(run.first)
    while c < run.end():
        cells.append(UInt32(c))
        c += 1
    var has_entry = Bool(st.fills[i].entry)
    var s = scan(st, i, cells) if has_entry else _need_all(cells)
    var done = Optional[WaitOutcome]()
    if has_entry and len(s.need) == 0 and len(s.recheck) == 0 and not s.evicting and not s.claimed and not s.failed:
        done = WaitOutcome.ready()
    elif s.failed:
        done = WaitOutcome.eio(s.failed.value())
    elif st.fills[i].phase == PHASE_LOST:
        done = WaitOutcome.lost()
    else:
        var failed = st.fills[i].failed_since(since, run.first, run.first + run.count)
        if failed:
            done = WaitOutcome.eio(failed.value())
    if done:
        # A waiter's answer waits for an op that is ending, and a `ready` one
        # for an op that still owns a cell of the run.
        var held = st.fills[i].op_ending()
        if done.value() == WaitOutcome.ready() and st.fills[i].owns_any(run.first, run.count):
            held = True
        if not held:
            _decide(st, w, done.value())
        return
    var changed = False
    for k in range(len(s.need)):
        var cell = s.need[k]
        var rank = Rank(0)
        var old = st.fills[i].wants.get(UInt64(cell))
        if old:
            rank = old.value().rank
        if st.want(i, cell, 1, _Want(Class.DEMAND, client, rank)):
            changed = True
    st.fills[i].touch_len(run.first, run.count)
    if has_entry:
        nudge(st, i, s)
    if st.fills[i].phase == PHASE_IDLE:
        start(st, seq)
    elif changed or len(s.need) > 0:
        _ = st.refresh(seq)


def _need_all(cells: List[UInt32]) -> _Scan:
    """The scan of cells of a fill whose entry is not open yet: every cell
    is needed."""
    var s = _Scan()
    s.need = cells.copy()
    return s^
