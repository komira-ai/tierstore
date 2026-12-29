# =============================================================================
# op.mojo: one op, the claimed cells of one dispatched item and the attempts
# that fetch them (4.2, 4.6).
#
# A port of crates/tierstore-fetch/src/op.rs. The op holds the claims of its
# cells: whichever attempt first delivers a verifying cell publishes it, and
# the other's bytes are dropped, never written. Attempts report to the op on
# its channel of two events (`_State.deliver`); the op takes one event at a
# time (`op_step`) unless it waits inside the handling of one (on the
# dirty-byte cap, or on a `LOCATE` it asked again), and a sender whose event
# finds the channel full is suspended until the op takes it.
#
# - Dirty-byte cap (4.8): a cell whose claim the op still holds waits on the
#   cap before its publish (`ACTION_PUBLISH`, answered by `op_published`),
#   demand first; its share of the cap, its buffer and its slot of the pool
#   come back when the publish returns. The op ends only after its publishes
#   have returned.
# - Retries: up to `max_attempts`; a `503` waits its `Retry-After` (and a
#   jittered backoff), a transport error or a `stalled`/`indexing` answer
#   retries at once; a stall retries at most once per drive per window. A copy
#   of another generation, or one that answered 404, is excluded from the
#   fill. A 404 from a durable copy asks `LOCATE` again; so do exhausted
#   attempts, for up to `unavailable_wait_ms`, then the cells fail with EIO.
#   The first retry after an op's `LOCATE` goes at once; after a second one
#   every retry backs off.
# - Hedge: only for `demand`, when no first byte came within the hedge
#   trigger and the rules of route.mojo allow it, with `hedge_permits` hedges
#   in flight per engine.
# - Verification failure: the cell is refetched once, at `demand`, from the
#   alternative source; a second failure marks it `bad` for `bad_cell_ms`.
#   The serving node is told each time (`ACTION_REPORT`).
# =============================================================================

from tierstore_cache import CELL_BYTES, runs_of

from .action import VERDICT_MISMATCH, Action
from .attempt import attempt_abort, attempt_begin, unsuspended
from .baseline import timeout
from .budget import Permit
from .engine_state import (
    BLOCK_DIRTY,
    BLOCK_NONE,
    BLOCK_RELOCATE,
    END_DONE,
    END_EIO,
    END_STALE,
    EV_CELL,
    EV_ENDED,
    EV_FIRST_BYTE,
    EV_HEDGE_DUE,
    EV_RETRY_DUE,
    FAIL_BUSY,
    FAIL_CORRUPT,
    FAIL_DRIVE_STALLED,
    FAIL_NOT_FOUND,
    FAIL_OTHER_GENERATION,
    FAIL_STALL,
    FAIL_TRANSPORT,
    JOB_PUBLISH,
    _Attempt,
    _DeviceTime,
    _Dispatch,
    _Event,
    _Fail,
    _Job,
    _Op,
    _PermitWait,
    _Running,
    _State,
    _Timer,
    cell_range_of,
)
from .entry import Entry
from .fill import PHASE_READY, RESOLVED_FOUND, SUB_ITEM, _IdClass
from .ids import ByteRange, Class, Generation
from .plan import size_class
from .resolve import fail_life, resolving
from .route import alternative, first_choice, hedge_target
from .settle import arm_bad_expiry
from .stats import GET_DEMAND_SUB, GET_GRID_PART, GET_HEDGE, GET_RETRY, TIMER_BACKOFF, TIMER_HEDGE
from .upstream import REPORT_BITROT, SOURCE_HOT_CLEAN, DeviceRef, Source

# What a handler leaves: the op goes on (`_GO_ON`), waits inside the handler
# (`_WAITS`), or ends (an `END_*`).
comptime _GO_ON = -1
comptime _WAITS = -2


def _add(a: UInt64, b: UInt64) -> UInt64:
    return a + b if b <= UInt64.MAX - a else UInt64.MAX


def _drop_id(mut ids: List[UInt64], id: UInt64):
    var k = 0
    while k < len(ids):
        if ids[k] == id:
            _ = ids.pop(k)
        else:
            k += 1


def _has_id(ids: List[UInt64], id: UInt64) -> Bool:
    return id in ids


# --- start ----------------------------------------------------------------------


def op_run[E: Entry](
    mut st: _State[E],
    d: _Dispatch,
    id: UInt64,
    var tokens: List[UInt32],
    entry: E,
    generation: Generation,
    permit: Permit,
):
    """Runs op `id` of dispatched item `d`, whose cells `tokens` were claimed,
    under `permit`."""
    var i = st.fill_at(d.seq)
    var spec = st.fills[i].spec.copy()
    var kind = GET_DEMAND_SUB if d.item & SUB_ITEM != 0 else GET_GRID_PART
    var op = _Op[E](id, d.seq, d.life, spec, generation, d.class_, d.client, d.rank, entry, tokens^)
    st.ops.append(op^)
    var o = len(st.ops) - 1
    var offset = cell_range_of(st.ops[o].spec.size, st.ops[o].tokens[0])[0]
    var source = Optional[Source]()
    if d.source and not _excluded(st, o, d.source.value()):
        source = d.source.value().copy()
    else:
        source = _route_first(st, o, offset)
    if not source:
        st.give_back(permit)
        var end = _no_copy(st, o)
        _end_op(st, o, end)
        return
    st.ops[o].used = 1
    var cells = st.ops[o].tokens.copy()
    var class_ = st.ops[o].class_
    _launch(st, o, cells^, source.value(), kind, class_, Optional[Permit](permit), False)
    if class_ == Class.DEMAND:
        _arm_hedge(st, o)
    _after_event(st, o)


def _excluded[E: Entry](st: _State[E], o: Int, s: Source) -> Bool:
    var i = st.fill_at(st.ops[o].seq)
    return i < 0 or st.fills[i].is_excluded(s)


def _route_ok[E: Entry](st: _State[E], o: Int) -> Int:
    """The index of the op's fill when it is still this op's life and has a
    location, else -1."""
    var i = st.fill_at(st.ops[o].seq)
    if i < 0 or st.fills[i].life != st.ops[o].life or not st.fills[i].location:
        return -1
    return i


def _route_first[E: Entry](st: _State[E], o: Int, offset: UInt64) -> Optional[Source]:
    var i = _route_ok(st, o)
    if i < 0:
        return None
    var ex = st.fills[i].excluded_indexes()
    ref loc = st.fills[i].location.value()
    var k = first_choice(loc, ex, st.book, st.now, offset)
    if not k:
        return None
    return loc.sources[k.value()].copy()


def _route_alt[E: Entry](st: _State[E], o: Int, offset: UInt64, failed: DeviceRef) -> Optional[Source]:
    var i = _route_ok(st, o)
    if i < 0:
        return None
    var ex = st.fills[i].excluded_indexes()
    ref loc = st.fills[i].location.value()
    var k = alternative(loc, ex, st.book, st.now, offset, failed)
    if not k:
        return None
    return loc.sources[k.value()].copy()


def _current[E: Entry](st: _State[E], o: Int) -> Bool:
    var i = st.fill_at(st.ops[o].seq)
    return i >= 0 and st.fills[i].life == st.ops[o].life and st.fills[i].phase == PHASE_READY


def _launch[E: Entry](
    mut st: _State[E],
    o: Int,
    var cells: List[UInt32],
    source: Source,
    kind: UInt8,
    class_: Class,
    permit: Optional[Permit],
    hedge: Bool,
):
    """Starts an attempt of op `o`: at once on `permit`, else once the
    budget gives it one."""
    var number = st.ops[o].next
    st.ops[o].next += 1
    var id = st.new_id()
    st.ops[o].running.append(_Running(number, id, source.copy(), cells.copy(), hedge, False))
    ref op = st.ops[o]
    var at = _Attempt(id, op.id, number, op.spec, cells^, source, op.generation, kind, class_, op.client, op.rank)
    st.attempts.append(at^)
    var a = len(st.attempts) - 1
    if permit:
        st.attempts[a].permit = permit.value()
        attempt_begin(st, a)
        return
    var charge = st.charge(class_, source)
    st.permits.append(_PermitWait(id, None, charge^, st.new_asker()))


def _arm_hedge[E: Entry](mut st: _State[E], o: Int):
    var p50 = st.baselines.first_byte_p50(size_class(st.ops[o].spec.size))
    var after = timeout(st.config.hedge_floor_ms, st.config.hedge_factor, p50)
    _timer(st, o, TIMER_HEDGE, after, _Event(EV_HEDGE_DUE, 0, 0))


def _timer[E: Entry](mut st: _State[E], o: Int, kind: UInt8, after: UInt64, var event: _Event):
    var t = st.new_timer(kind, _add(st.now, after), st.ops[o].id)
    t.event = event^
    var id = st.arm(t^)
    st.ops[o].timers.append(id)


def fire_op_timer[E: Entry](mut st: _State[E], var timer: _Timer[E]):
    """A hedge or backoff timer of an op fired: its event goes to the op."""
    var o = st.op_at(timer.target)
    # An op that ends disarms its timers, and each carries its event.
    debug_assert[assert_mode="safe"](
        o >= 0 and not st.ops[o].ending and Bool(timer.event),
        "a timer of an op that ended fired",
    )
    _drop_id(st.ops[o].timers, timer.id)
    _ = st.deliver(timer.target, timer.event.take())


# --- the drive ----------------------------------------------------------------


def op_step[E: Entry](mut st: _State[E]) -> Bool:
    """Lets one op that is free take its next event; whether one did."""
    for o in range(len(st.ops)):
        if st.ops[o].ending or st.ops[o].blocked != BLOCK_NONE or len(st.ops[o].inbox) == 0:
            continue
        var ev = st.ops[o].inbox.pop(0)
        # The event's place frees: the first suspended sender's event takes it.
        if len(st.ops[o].suspended) > 0:
            var moved = st.ops[o].suspended.pop(0)
            var sender = moved.sender
            st.ops[o].inbox.append(moved^)
            if sender != 0:
                unsuspended(st, sender)
        var code = _handle(st, o, ev^)
        if code >= 0:
            _end_op(st, o, UInt8(code))
        elif code == _GO_ON:
            _after_event(st, o)
        return True
    return False


def _after_event[E: Entry](mut st: _State[E], o: Int):
    """The top of the op's loop: it ends when every cell is done, or when its
    fill is no longer its."""
    if len(st.ops[o].tokens) == 0:
        _end_op(st, o, END_DONE)
    elif not _current(st, o):
        _end_op(st, o, END_STALE)


def _handle[E: Entry](mut st: _State[E], o: Int, var ev: _Event) -> Int:
    if ev.kind == EV_FIRST_BYTE:
        var r = st.ops[o].running_at(ev.attempt)
        if r >= 0:
            st.ops[o].running[r].first_byte = True
        return _GO_ON
    if ev.kind == EV_CELL:
        return _cell(st, o, ev^)
    if ev.kind == EV_ENDED:
        return _ended(st, o, ev^)
    if ev.kind == EV_HEDGE_DUE:
        _hedge(st, o)
        return _GO_ON
    var avoid = ev.source.value().copy() if ev.source else Source.hot(0, 0)
    return _retry(st, o, ev.cells, avoid)


# --- cells and publishes -----------------------------------------------------


def _cell[E: Entry](mut st: _State[E], o: Int, var ev: _Event) -> Int:
    var cell = ev.cell
    var token = st.ops[o].take_token(cell)
    if token and ev.verdict and ev.verdict.value() == VERDICT_MISMATCH:
        var source = ev.source.value().copy()
        if _mismatch(st, o, cell, source):
            _refetch(st, o, cell, source)
        token = False
    if not token:
        st.stats.bytes_wasted += ev.len
        st.release_slot(ev.slot)
        return _GO_ON
    var id = st.ops[o].id
    var class_ = st.ops[o].class_
    if st.dirty.request(id, class_, ev.len):
        _publish(st, o, cell, ev.slot, ev.len)
        return _GO_ON
    st.ops[o].blocked = BLOCK_DIRTY
    st.ops[o].held = ev^
    return _WAITS


def _publish[E: Entry](mut st: _State[E], o: Int, cell: UInt32, slot: Int, len: UInt64):
    var job = st.new_id()
    st.jobs.append(_Job(job, JOB_PUBLISH, slot, len, st.ops[o].id, st.ops[o].seq, cell, False))
    st.ops[o].publishes += 1
    st.emit(Action.publish(job, st.ops[o].spec.id, cell, len))


def dirty_granted[E: Entry](mut st: _State[E], id: UInt64):
    """The dirty-byte cap let op `id`'s held cell in: its publish goes."""
    var o = st.op_at(id)
    # An op blocked on the cap holds its cell and takes no event, so it is
    # still there when the cap lets it in (Rust: the op's task waits on the
    # gate itself).
    debug_assert[assert_mode="safe"](
        o >= 0 and st.ops[o].blocked == BLOCK_DIRTY and Bool(st.ops[o].held),
        "a grant of the cap to an op not waiting",
    )
    var ev = st.ops[o].held.take()
    st.ops[o].blocked = BLOCK_NONE
    _publish(st, o, ev.cell, ev.slot, ev.len)
    _after_event(st, o)


def op_published[E: Entry](mut st: _State[E], job: UInt64, ok: Bool):
    """A publish returned: its share of the cap and its buffer come back; the
    cell is no longer the op's, and is published (`ok`) or fails for its
    waiters."""
    var j = st.job_at(job)
    if j < 0 or st.jobs[j].kind != JOB_PUBLISH:
        return
    var done = st.jobs.pop(j)
    st.release_dirty(done.len)
    st.release_slot(done.slot)
    var i = st.fill_at(done.seq)
    if i >= 0:
        _ = st.fills[i].owner.pop(UInt64(done.cell), 0)
        _ = st.fills[i].mismatches.pop(UInt64(done.cell), 0)
        st.drop_want(i, done.cell)
        st.fills[i].unavailable_since = None
        # A cell whose publish failed fails for its waiters (EIO).
        if not ok:
            st.fail_cells(i, done.cell, done.cell + 1)
    if ok:
        st.stats.cells_published += 1
        st.stats.bytes_published += done.len
    else:
        st.stats.bytes_wasted += done.len
    st.bump(done.seq)
    var o = st.op_at(done.owner)
    # An op finishes only once its publishes have returned (`_end_op`).
    debug_assert[assert_mode="safe"](o >= 0, "a publish of an op that finished")
    st.ops[o].publishes -= 1
    if st.ops[o].ending and st.ops[o].publishes == 0:
        _finish(st, o)


def _mismatch[E: Entry](mut st: _State[E], o: Int, cell: UInt32, source: Source) -> Bool:
    """A verification failure of `cell` from `source`: reported, counted, and
    the claim kept for a refetch (true) or the cell marked bad on its second
    failure (false)."""
    var r = cell_range_of(st.ops[o].spec.size, cell)
    st.emit(Action.report_range(st.ops[o].spec.id.key, source.copy(), ByteRange(r[0], r[1]), REPORT_BITROT))
    st.stats.cells_mismatched += 1
    var seq = st.ops[o].seq
    var i = st.fill_at(seq)
    var count = UInt32(2)
    if i >= 0:
        count = st.fills[i].mismatches.get(UInt64(cell), UInt32(0)) + 1
        st.fills[i].mismatches[UInt64(cell)] = count
    if count >= 2:
        st.stats.cells_bad += 1
        if i >= 0:
            _ = st.fills[i].owner.pop(UInt64(cell), 0)
        st.ops[o].entry.mark_bad(cell)
        var entry = st.ops[o].entry.copy()
        arm_bad_expiry(st, seq, entry, cell)
        st.bump(seq)
        return False
    st.ops[o].put_token(cell)
    return True


def _refetch[E: Entry](mut st: _State[E], o: Int, cell: UInt32, failed: Source):
    """The refetch of a cell that failed verification once: from the
    alternative source, at `demand`."""
    var offset = cell_range_of(st.ops[o].spec.size, cell)[0]
    var source = _route_alt(st, o, offset, failed.device)
    if source:
        var cells = List[UInt32]()
        cells.append(cell)
        _launch(st, o, cells^, source.value(), GET_RETRY, Class.DEMAND, None, False)


# --- failures and retries -------------------------------------------------------


def _ended[E: Entry](mut st: _State[E], o: Int, var ev: _Event) -> Int:
    var r = st.ops[o].running_at(ev.attempt)
    var hedge = False
    if r >= 0:
        hedge = st.ops[o].running[r].hedge
        _ = st.ops[o].running.pop(r)
    if hedge:
        st.hedges -= 1
    # An attempt that ended without a failure but left cells undelivered is a
    # transport failure for them.
    var f: _Fail
    if ev.failure:
        f = ev.failure.take()
    else:
        f = _Fail(FAIL_TRANSPORT, 0, ev.source.value().copy())
    _note(st, o, f)
    var uncovered = List[UInt32]()
    for k in range(len(st.ops[o].tokens)):
        var c = st.ops[o].tokens[k]
        if not st.ops[o].covered(c):
            uncovered.append(c)
    if len(uncovered) == 0:
        return _GO_ON
    return _recover(st, o, uncovered^, f)


def _note[E: Entry](mut st: _State[E], o: Int, f: _Fail):
    """What a failure says about the copy and the device, before any
    retry."""
    var exclude = False
    if f.kind == FAIL_OTHER_GENERATION:
        st.stats.copy_generation_mismatch += 1
        exclude = True
    elif f.kind == FAIL_NOT_FOUND:
        exclude = True
    elif f.kind == FAIL_BUSY:
        st.book.busy(f.source.device, _add(st.now, st.config.busy_window_ms))
    var i = st.fill_at(st.ops[o].seq)
    if i >= 0 and exclude and not st.fills[i].is_excluded(f.source):
        st.fills[i].excluded.append(f.source.copy())
    if f.kind == FAIL_CORRUPT:
        # The serving node found the cell bad: a verification failure of it.
        var q = f.arg // CELL_BYTES
        var cell = UInt32(q) if q <= UInt64(UInt32.MAX) else UInt32.MAX
        if st.ops[o].take_token(cell):
            _ = _mismatch(st, o, cell, f.source)


def _recover[E: Entry](mut st: _State[E], o: Int, var cells: List[UInt32], f: _Fail) -> Int:
    var gone = f.kind == FAIL_NOT_FOUND and f.source.kind != SOURCE_HOT_CLEAN
    if gone:
        return _relocate(st, o, cells^, f.source)
    if st.ops[o].used >= st.config.max_attempts:
        return _exhausted(st, o, cells^, f.source)
    var delay = _delay(st, o, f)
    if delay == 0:
        return _retry(st, o, cells, f.source)
    var ev = _Event(EV_RETRY_DUE, 0, 0)
    ev.cells = cells^
    ev.source = f.source.copy()
    _timer(st, o, TIMER_BACKOFF, delay, ev^)
    return _GO_ON


def _exp[E: Entry](st: _State[E], n: UInt32) -> UInt64:
    var shift = n if n < 16 else UInt32(16)
    var mul = UInt64(1) << UInt64(shift)
    var base = st.config.backoff_base_ms
    var v = base * mul if base <= UInt64.MAX // mul else UInt64.MAX
    return v if v < st.config.backoff_max_ms else st.config.backoff_max_ms


def _delay[E: Entry](mut st: _State[E], o: Int, f: _Fail) -> UInt64:
    """How long a retry after `f` waits."""
    var exp = _exp(st, st.ops[o].used)
    if f.kind == FAIL_BUSY:
        var j = st.jittered(exp)
        return f.arg if f.arg > j else j
    if f.kind == FAIL_DRIVE_STALLED:
        st.stats.stall_retries += 1
        return _again(st, o, exp)
    if f.kind == FAIL_STALL:
        st.stats.stall_retries += 1
        # At most one stall retry per drive per window; while the drive is in
        # a decrease state a stall waits for the state to clear.
        var window = st.config.stall_retry_window_ms
        var next = st.now
        var at = -1
        for k in range(len(st.stall_retry_at)):
            if st.stall_retry_at[k].device == f.source.device:
                at = k
                var last = _add(st.stall_retry_at[k].at, window)
                next = last if last > st.now else st.now
        var busy = st.book.get(f.source.device).busy_until
        if busy > next:
            next = busy
        if at >= 0:
            st.stall_retry_at[at].at = next
        else:
            st.stall_retry_at.append(_DeviceTime(f.source.device, next))
        return next - st.now
    return _again(st, o, exp)


def _again[E: Entry](mut st: _State[E], o: Int, exp: UInt64) -> UInt64:
    """The wait of a retry the failure allows at once: none, unless this op
    already asked `LOCATE` again."""
    var backoff = st.jittered(exp)
    return backoff if st.ops[o].relocations > 0 else UInt64(0)


def _retry[E: Entry](mut st: _State[E], o: Int, cells: List[UInt32], avoid: Source) -> Int:
    """A retry of `cells` (those still claimed and not being fetched) on the
    alternative to `avoid`."""
    var kept = List[UInt32]()
    for k in range(len(cells)):
        if st.ops[o].has_token(cells[k]) and not st.ops[o].covered(cells[k]):
            kept.append(cells[k])
    var offset = cell_range_of(st.ops[o].spec.size, kept[0])[0] if len(kept) > 0 else UInt64(0)
    var source = _route_alt(st, o, offset, avoid.device)
    if not source:
        return Int(_no_copy(st, o))
    st.ops[o].used += 1
    var class_ = st.ops[o].class_
    _launch(st, o, kept^, source.value(), GET_RETRY, class_, None, False)
    return _GO_ON


def _no_copy[E: Entry](mut st: _State[E], o: Int) -> UInt8:
    """No source of the pinned generation is left: the fill fails (EIO),
    resumable."""
    var seq = st.ops[o].seq
    var i = st.fill_at(seq)
    if i >= 0:
        # It fetches nothing more: a waiter's answer waits for its end.
        if not _has_id(st.fills[i].ending, st.ops[o].id):
            st.fills[i].ending.append(st.ops[o].id)
        if st.fills[i].life == st.ops[o].life:
            fail_life(st, i)
            st.stats.fills_failed += 1
    st.bump(seq)
    return END_STALE


def _exhausted[E: Entry](mut st: _State[E], o: Int, var cells: List[UInt32], failed: Source) -> Int:
    var i = st.fill_at(st.ops[o].seq)
    var expired = True
    if i >= 0:
        if not st.fills[i].unavailable_since:
            st.fills[i].unavailable_since = st.now
        var since = st.fills[i].unavailable_since.value()
        expired = st.now - since >= st.config.unavailable_wait_ms
    if expired:
        return Int(END_EIO)
    return _relocate(st, o, cells^, failed)


def _relocate[E: Entry](mut st: _State[E], o: Int, var cells: List[UInt32], failed: Source) -> Int:
    """Asks `LOCATE` again (single flight per fill); the op waits for the
    answer (`op_relocated`)."""
    # A fill lost or failed by another op's resolve is not asked about again.
    if not _current(st, o):
        return Int(END_STALE)
    var i = st.fill_at(st.ops[o].seq)
    if not _has_id(st.fills[i].relocating, st.ops[o].id):
        st.fills[i].relocating.append(st.ops[o].id)
    resolving(st, i)
    st.ops[o].blocked = BLOCK_RELOCATE
    st.ops[o].relocate_cells = cells^
    st.ops[o].relocate_avoid = failed.copy()
    return _WAITS


def op_relocated[E: Entry](mut st: _State[E], id: UInt64, resolved: UInt8):
    """The `LOCATE` op `id` asked again ended with `resolved`."""
    var o = st.op_at(id)
    # Only an op blocked on its `LOCATE` is among the fill's askers, and it
    # takes no event until the answer: it is there and still blocked.
    debug_assert[assert_mode="safe"](
        o >= 0 and st.ops[o].blocked == BLOCK_RELOCATE,
        "an answer of LOCATE to an op not asking",
    )
    st.ops[o].blocked = BLOCK_NONE
    var cells = st.ops[o].relocate_cells.copy()
    var avoid = st.ops[o].relocate_avoid.value().copy()
    if resolved != RESOLVED_FOUND:
        _end_op(st, o, END_STALE)
        return
    st.ops[o].used = 0
    st.ops[o].relocations += 1
    var code = _GO_ON
    if st.ops[o].relocations == 1:
        code = _retry(st, o, cells, avoid)
    else:
        # A location that keeps being found while its copies keep failing:
        # retry at the pace of a backoff, until `unavailable_wait` ends it.
        var exp = _exp(st, st.ops[o].relocations)
        var delay = st.jittered(exp)
        var ev = _Event(EV_RETRY_DUE, 0, 0)
        ev.cells = cells^
        ev.source = avoid^
        _timer(st, o, TIMER_BACKOFF, delay, ev^)
    if code >= 0:
        _end_op(st, o, UInt8(code))
    else:
        _after_event(st, o)


def _hedge[E: Entry](mut st: _State[E], o: Int):
    var started = st.ops[o].hedged
    for r in range(len(st.ops[o].running)):
        if st.ops[o].running[r].first_byte:
            started = True
    if started or len(st.ops[o].running) == 0 or len(st.ops[o].tokens) == 0:
        return
    var current = st.ops[o].running[0].source.copy()
    var cells = st.ops[o].tokens.copy()
    var size = st.ops[o].spec.size
    var offset = cell_range_of(size, cells[0])[0]
    var total = UInt64(0)
    for k in range(len(cells)):
        total += cell_range_of(size, cells[k])[1]
    var i = _route_ok(st, o)
    if i < 0:
        return
    var ex = st.fills[i].excluded_indexes()
    var k = hedge_target(
        st.fills[i].location.value(), ex, st.book, st.now, offset, total, current, st.config.degraded_hedge_max
    )
    if not k:
        return
    var source = st.fills[i].location.value().sources[k.value()].copy()
    if st.hedges >= st.config.hedge_permits:
        return
    st.hedges += 1
    st.ops[o].hedged = True
    _launch(st, o, cells^, source, GET_HEDGE, Class.DEMAND, None, True)


# --- the end ----------------------------------------------------------------


def _end_op[E: Entry](mut st: _State[E], o: Int, end: UInt8):
    """The op's drive ended with `end`: its attempts and timers stop, its
    channel is dropped, and it finishes once its publishes have returned."""
    st.ops[o].ending = True
    st.ops[o].end = end
    for r in range(len(st.ops[o].running)):
        var attempt = st.ops[o].running[r].id
        attempt_abort(st, attempt)
    for t in range(len(st.ops[o].timers)):
        var timer = st.ops[o].timers[t]
        st.disarm(timer)
    st.ops[o].timers = List[UInt64]()
    var dropped = st.ops[o].inbox.copy()
    for k in range(len(st.ops[o].suspended)):
        dropped.append(st.ops[o].suspended[k].copy())
    st.ops[o].inbox = List[_Event]()
    st.ops[o].suspended = List[_Event]()
    for k in range(len(dropped)):
        st.drop_event(dropped[k])
    if st.ops[o].publishes == 0:
        _finish(st, o)


def _finish[E: Entry](mut st: _State[E], o: Int):
    var op = st.ops.pop(o)
    var hedges = 0
    for r in range(len(op.running)):
        if op.running[r].hedge:
            hedges += 1
    for k in range(len(op.tokens)):
        op.entry.abandon(op.tokens[k])
    st.hedges -= hedges
    var i = st.fill_at(op.seq)
    if i >= 0:
        for k in range(len(op.tokens)):
            _ = st.fills[i].owner.pop(UInt64(op.tokens[k]), 0)
        if op.end == END_EIO:
            var runs = runs_of(op.tokens)
            for k in range(len(runs)):
                st.fail_cells(i, runs[k].first, runs[k].first + runs[k].count)
        st.fills[i].remove_op(op.id)
        _drop_id(st.fills[i].relocating, op.id)
        _drop_id(st.fills[i].ending, op.id)
    _ = st.refresh(op.seq)
    st.retire(op.seq)
    st.bump(op.seq)
