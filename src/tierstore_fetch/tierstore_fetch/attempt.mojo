# =============================================================================
# attempt.mojo: one attempt of an op (4.6).
#
# A port of crates/tierstore-fetch/src/attempt.rs. An attempt sends the GETs
# of the runs of its cells from one source, one after another
# (`ACTION_GET`), receives each body into the pool's cell buffers (4.8) as
# its bytes arrive (`get_chunk`), and has each full cell checked
# (`ACTION_VERIFY`, answered by `verified`) before it hands it to its op
# (`EV_CELL`). It never publishes.
#
# - Before the answer: the pre-first-byte timer (`TIMER_FIRST_BYTE`) runs
#   only while the request is out of the caller's process: it is armed at the
#   send (`out + first_byte`); when it fires it is a timeout only if the
#   request is still out from that same send, else it runs again from the
#   last send (`get_out`), or not at all while the request waits
#   (`get_waiting`).
# - After the answer: a drive that says `stalled`, or a copy of another
#   generation, ends the attempt. The read timer runs from the send (from the
#   answer when the headers say the request queued), `TIMER_FIRST_BYTE` until
#   the first byte and `TIMER_STALL` after it, from the end of the last chunk.
#   The wait for a buffer before a read moves the deadline on by its length;
#   no timer runs while the attempt waits for a buffer, a verdict or room in
#   its op's channel, and every buffer wait is left out of the first-byte and
#   network times the budget is told.
# - A chunk the attempt cannot take whole (no buffer, a cell being checked,
#   its op's channel full) is taken in part: `get_chunk` says how many bytes
#   it took, and the caller offers the rest later (`wants_bytes`). The end or
#   failure of a body (`get_end`, `get_failed`) that comes while a chunk is
#   being taken is held until the attempt reads again, as the Rust attempt
#   sees it only at its next read.
# - An attempt that needs its own permit (a retry, a hedge) waits in the
#   engine's FIFO of permits; the first attempt of an op runs on the op's.
#   The permit goes back when the attempt ends, before its op hears it.
# =============================================================================

from tierstore_cache import CELL_BYTES, runs_of

from .action import VERDICT_MISMATCH, Action
from .baseline import timeout
from .budget import OUTCOME_BUSY, OUTCOME_NOT_LOAD, OUTCOME_SERVED, OUTCOME_TRANSPORT, Observation, Permit
from .engine_state import (
    BUF_MID,
    BUF_NONE,
    BUF_TOP,
    EV_CELL,
    EV_ENDED,
    EV_FIRST_BYTE,
    FAIL_BUSY,
    FAIL_CORRUPT,
    FAIL_DRIVE_STALLED,
    FAIL_NOT_FOUND,
    FAIL_NOT_LOAD,
    FAIL_OTHER_GENERATION,
    FAIL_STALL,
    FAIL_TRANSPORT,
    GET_IDLE,
    GET_RECEIVING,
    GET_SENT,
    HELD_END,
    HELD_FAILED,
    HELD_NONE,
    JOB_VERIFY,
    _Event,
    _Fail,
    _Job,
    _State,
    _Timer,
    cell_range_of,
)
from .entry import Entry
from .ids import ByteRange, Generation, NodeId
from .plan import size_class
from .stats import TIMER_FIRST_BYTE, TIMER_STALL
from .upstream import (
    DRIVE_STALLED,
    UPSTREAM_CORRUPT,
    UPSTREAM_NOT_FOUND,
    UPSTREAM_PRECONDITION_FAILED,
    UPSTREAM_UNAVAILABLE,
    Digest,
    DriveSignals,
    GetRequest,
    UpstreamError,
    is_load_signal,
)


def _sat_sub(a: UInt64, b: UInt64) -> UInt64:
    return a - b if a > b else UInt64(0)


def _u32(v: UInt64) -> UInt32:
    return UInt32(v) if v <= UInt64(UInt32.MAX) else UInt32.MAX


def _classify(e: UpstreamError) -> Tuple[UInt8, UInt64, DriveSignals]:
    """The failure kind of an upstream error, its argument, and the drive's
    signals it carried."""
    if e.kind == UPSTREAM_NOT_FOUND:
        return (FAIL_NOT_FOUND, UInt64(0), DriveSignals.none())
    if e.kind == UPSTREAM_PRECONDITION_FAILED:
        return (FAIL_OTHER_GENERATION, UInt64(0), DriveSignals.none())
    if e.kind == UPSTREAM_UNAVAILABLE:
        var s = e.signals
        if s.drive_state and not is_load_signal(s.drive_state.value()):
            return (FAIL_NOT_LOAD, UInt64(0), s)
        return (FAIL_BUSY, e.retry_after_ms, s)
    if e.kind == UPSTREAM_CORRUPT:
        return (FAIL_CORRUPT, e.offset, DriveSignals.none())
    return (FAIL_TRANSPORT, UInt64(0), DriveSignals.none())


def _fail[E: Entry](st: _State[E], a: Int, kind: UInt8, arg: UInt64) -> _Fail:
    return _Fail(kind, arg, st.attempts[a].source.copy())


def _observe[E: Entry](mut st: _State[E], a: Int, first_byte_ms: Optional[UInt32], signals: DriveSignals, outcome: UInt8):
    var sc = size_class(st.attempts[a].spec.size)
    st.observe(Observation.response(st.attempts[a].source.device, sc, first_byte_ms, signals, outcome))


def _refused[E: Entry](mut st: _State[E], a: Int, kind: UInt8, arg: UInt64, signals: DriveSignals) -> _Fail:
    """A failure before any byte: told to the budget, then returned."""
    var outcome = OUTCOME_NOT_LOAD
    if kind == FAIL_BUSY:
        outcome = OUTCOME_BUSY
    elif kind == FAIL_STALL or kind == FAIL_TRANSPORT:
        outcome = OUTCOME_TRANSPORT
    _observe(st, a, None, signals, outcome)
    return _fail(st, a, kind, arg)


# --- start, runs, end ---------------------------------------------------------


def attempt_granted[E: Entry](mut st: _State[E], id: UInt64, permit: Permit):
    """Attempt `id` has its permit: its first GET goes."""
    var a = st.attempt_at(id)
    # An attempt waits for its permit only in the FIFO, which it leaves when
    # it is aborted (`attempt_abort`), and it cannot end before its first
    # GET: the attempt is still there (in Rust its `acquire` is dropped with
    # its task).
    debug_assert[assert_mode="safe"](a >= 0, "a permit granted to an attempt that is gone")
    st.attempts[a].permit = permit
    attempt_begin(st, a)


def attempt_begin[E: Entry](mut st: _State[E], a: Int):
    """Starts attempt `a`, which holds its permit."""
    st.attempts[a].runs = runs_of(st.attempts[a].cells)
    st.attempts[a].run = 0
    _next_run(st, a)


def _next_run[E: Entry](mut st: _State[E], a: Int):
    if st.attempts[a].run >= len(st.attempts[a].runs):
        _finish(st, a, None)
        return
    _send(st, a)


def _send[E: Entry](mut st: _State[E], a: Int):
    var run = st.attempts[a].runs[st.attempts[a].run]
    var size = st.attempts[a].spec.size
    var start = cell_range_of(size, run.first)[0]
    var last = cell_range_of(size, run.first + run.count - 1)
    var end = last[0] + last[1]
    var ext_end = st.attempts[a].source.extent.end()
    if ext_end and ext_end.value() < end:
        end = ext_end.value()
    var range = ByteRange(start, _sat_sub(end, start))
    var sc = size_class(size)
    st.stats.count_get(st.attempts[a].kind)
    var fb = timeout(st.config.first_byte_floor_ms, st.config.first_byte_factor, st.baselines.first_byte_p99(sc))
    var stall = timeout(st.config.stall_floor_ms, st.config.stall_factor, st.baselines.ms_per_mib_p50(sc))
    var get = st.new_id()
    ref at = st.attempts[a]
    at.get = get
    at.first_byte_ms = fb
    at.stall_ms = stall
    at.range_len = range.len
    at.state = GET_SENT
    at.t0 = st.now
    at.out_at = st.now
    at.told_out = False
    at.signals = DriveSignals.none()
    at.first_at = None
    at.local = 0
    at.local_before_first = 0
    at.in_chunk = False
    at.chunk_left = 0
    at.held = HELD_NONE
    at.held_error = None
    # Where the part's bytes are in its cells.
    at.next = run.first
    at.end = run.first + run.count
    at.left = last[0] + last[1] - start
    at.cell_len = cell_range_of(size, run.first)[1]
    var req = GetRequest(
        at.spec.id.key, at.source.copy(), range, at.generation, at.class_, at.client, at.rank
    )
    st.emit(Action.get(get, req^))
    var t = st.new_timer(TIMER_FIRST_BYTE, _add(st.now, fb), st.attempts[a].id)
    t.mark = st.now
    st.attempts[a].timer = st.arm(t^)


def _add(a: UInt64, b: UInt64) -> UInt64:
    return a + b if b <= UInt64.MAX - a else UInt64.MAX


def _finish[E: Entry](mut st: _State[E], a: Int, var failure: Optional[_Fail]):
    """Attempt `a` ends (its permit and buffer go back), and its op hears
    it."""
    var at = st.attempts.pop(a)
    st.disarm(at.timer)
    if at.permit:
        st.give_back(at.permit.value())
    st.release_slot(at.buf_slot if at.buf_slot >= 0 else -1)
    # An attempt ends only at a read, at its answer or by its timer, none of
    # which comes while it waits for a buffer (Rust: only the drop of its
    # task ends a wait in `pool.take`); `attempt_abort` takes such a wait
    # back.
    debug_assert[assert_mode="safe"](
        at.waiting_buf == BUF_NONE,
        "an attempt ended while it waits for a buffer",
    )
    var ev = _Event(EV_ENDED, at.id, at.attempt)
    ev.source = at.source.copy()
    ev.failure = failure^
    _ = st.deliver(at.op, ev^)


def attempt_abort[E: Entry](mut st: _State[E], id: UInt64):
    """Stops attempt `id` where it is (its op ended): its GET is cancelled,
    its permit, buffer and checks dropped. Its op hears nothing."""
    for k in range(len(st.permits)):
        if st.permits[k].attempt == id and not st.permits[k].dispatch:
            _ = st.permits.pop(k)
            break
    var a = st.attempt_at(id)
    if a < 0:
        return
    var at = st.attempts.pop(a)
    if at.get != 0 and at.state != GET_IDLE:
        st.emit(Action.cancel(at.get))
    st.disarm(at.timer)
    if at.permit:
        st.give_back(at.permit.value())
    if at.buf_slot >= 0:
        st.release_slot(at.buf_slot)
    if at.waiting_buf != BUF_NONE:
        st.cancel_buffer(at.id)
    if at.verifying != 0:
        var j = st.job_at(at.verifying)
        if j >= 0:
            var job = st.jobs.pop(j)
            st.release_slot(job.slot)


def _cancel_get[E: Entry](mut st: _State[E], a: Int):
    """The attempt drops its GET's answer: the caller stops it."""
    if st.attempts[a].get != 0:
        st.emit(Action.cancel(st.attempts[a].get))
    st.attempts[a].get = 0


def _drop_buffer[E: Entry](mut st: _State[E], a: Int, wasted: Bool):
    """Drops the buffer of the current cell (its bytes counted wasted)."""
    if wasted:
        st.stats.bytes_wasted += st.attempts[a].buffered()
    if st.attempts[a].buf_slot >= 0:
        var slot = st.attempts[a].buf_slot
        st.attempts[a].buf_slot = -1
        st.attempts[a].buf_len = 0
        st.release_slot(slot)


# --- before the answer ---------------------------------------------------------


def get_waiting[E: Entry](mut st: _State[E], get: UInt64):
    """The request of `get` waits in the caller's process."""
    var a = st.attempt_of_get(get)
    if a >= 0 and st.attempts[a].state == GET_SENT:
        st.attempts[a].out_at = None
        # Waiting from the send on (no `get_out` yet): the request never
        # left, and no pre-first-byte timer runs until it does, as the Rust
        # attempt arms none while `Sent` says the request waits. A timer of a
        # request that did leave runs on, and is no timeout when it fires.
        if not st.attempts[a].told_out and st.attempts[a].timer != 0:
            st.disarm(st.attempts[a].timer)
            st.attempts[a].timer = 0


def get_out[E: Entry](mut st: _State[E], get: UInt64):
    """The request of `get` left the caller's process now."""
    var a = st.attempt_of_get(get)
    if a < 0 or st.attempts[a].state != GET_SENT:
        return
    st.attempts[a].out_at = st.now
    st.attempts[a].told_out = True
    if st.attempts[a].timer == 0:
        var t = st.new_timer(TIMER_FIRST_BYTE, _add(st.now, st.attempts[a].first_byte_ms), st.attempts[a].id)
        t.mark = st.now
        st.attempts[a].timer = st.arm(t^)


def get_answer[E: Entry](mut st: _State[E], get: UInt64, generation: Generation, signals: DriveSignals):
    """`get` answered: its copy's generation and the drive's signals."""
    var a = st.attempt_of_get(get)
    if a < 0 or st.attempts[a].state != GET_SENT:
        return
    st.disarm(st.attempts[a].timer)
    st.attempts[a].timer = 0
    # When the request left: the drive's time runs from there.
    var out = st.attempts[a].out_at.value() if st.attempts[a].out_at else st.attempts[a].t0
    st.attempts[a].t0 = out
    st.attempts[a].signals = signals
    st.book.signals(st.attempts[a].source.device, signals)
    if signals.drive_state and signals.drive_state.value() == DRIVE_STALLED:
        _cancel_get(st, a)
        var f = _refused(st, a, FAIL_DRIVE_STALLED, 0, signals)
        _finish(st, a, f^)
        return
    if generation != st.attempts[a].generation:
        _cancel_get(st, a)
        var f = _refused(st, a, FAIL_OTHER_GENERATION, 0, signals)
        _finish(st, a, f^)
        return
    # Headers that say the request queued: the pre-first-byte clock starts
    # again.
    var fb = st.attempts[a].first_byte_ms
    st.attempts[a].deadline = _add(st.now, fb) if signals.queue_wait_ms else _add(out, fb)
    st.attempts[a].state = GET_RECEIVING
    _at_top(st, a)


def get_failed[E: Entry](mut st: _State[E], get: UInt64, error: UpstreamError):
    """`get` failed: before its answer, or in its body."""
    var a = st.attempt_of_get(get)
    if a < 0 or (st.attempts[a].state != GET_SENT and st.attempts[a].state != GET_RECEIVING):
        return
    var c = _classify(error)
    if st.attempts[a].state == GET_SENT:
        st.disarm(st.attempts[a].timer)
        st.attempts[a].timer = 0
        st.attempts[a].get = 0
        st.book.signals(st.attempts[a].source.device, c[2])
        var f = _refused(st, a, c[0], c[1], c[2])
        _finish(st, a, f^)
        return
    if not _at_read(st, a):
        var held = _fail(st, a, c[0], c[1])
        st.attempts[a].held = HELD_FAILED
        st.attempts[a].held_error = held^
        return
    st.attempts[a].get = 0
    _body_failed(st, a, c[0], c[1])


def _body_failed[E: Entry](mut st: _State[E], a: Int, kind: UInt8, arg: UInt64):
    st.disarm(st.attempts[a].timer)
    st.attempts[a].timer = 0
    _drop_buffer(st, a, True)
    var f: _Fail
    if st.attempts[a].first_at:
        f = _fail(st, a, kind, arg)
    else:
        var sig = st.attempts[a].signals.copy()
        f = _refused(st, a, kind, arg, sig)
    _finish(st, a, f^)


# --- the body ----------------------------------------------------------------


def _at_read[E: Entry](st: _State[E], a: Int) -> Bool:
    """Whether attempt `a` waits at its next read (no chunk being taken, no
    wait for a buffer, a verdict or its op's channel)."""
    ref at = st.attempts[a]
    return (
        at.state == GET_RECEIVING
        and not at.in_chunk
        and at.waiting_buf == BUF_NONE
        and at.verifying == 0
        and not at.suspended
    )


def wants_bytes[E: Entry](st: _State[E], get: UInt64) -> Bool:
    """Whether a chunk of `get` offered now would be taken."""
    var a = st.attempt_of_get(get)
    if a < 0:
        return False
    ref at = st.attempts[a]
    return (
        at.state == GET_RECEIVING
        and at.held == HELD_NONE
        and at.waiting_buf == BUF_NONE
        and at.verifying == 0
        and not at.suspended
    )


def _at_top[E: Entry](mut st: _State[E], a: Int):
    """The attempt is at its next read: the buffer of the next cell first,
    then an end that came meanwhile, else the read's timer."""
    if st.attempts[a].buf_slot < 0 and not st.attempts[a].complete():
        var cls = st.attempts[a].class_
        var slot = st.take_buffer(st.attempts[a].id, cls)
        if slot < 0:
            st.attempts[a].waiting_buf = BUF_TOP
            st.attempts[a].buf_asked = st.now
            return
        st.attempts[a].buf_slot = slot
        st.attempts[a].buf_len = 0
    if st.attempts[a].held == HELD_END:
        _end(st, a)
        return
    if st.attempts[a].held == HELD_FAILED:
        var f = st.attempts[a].held_error.value().copy()
        st.attempts[a].get = 0
        _body_failed(st, a, f.kind, f.arg)
        return
    if st.attempts[a].timer == 0:
        var kind = TIMER_STALL if st.attempts[a].first_at else TIMER_FIRST_BYTE
        var t = st.new_timer(kind, st.attempts[a].deadline, st.attempts[a].id)
        st.attempts[a].timer = st.arm(t^)


def buffer_granted[E: Entry](mut st: _State[E], id: UInt64):
    """The pool let attempt `id` in: its buffer is leased."""
    var a = st.attempt_at(id)
    if a < 0 or st.attempts[a].waiting_buf == BUF_NONE:
        st.release_unleased()
        return
    var slot = st.lease()
    var waited = _sat_sub(st.now, st.attempts[a].buf_asked)
    var top = st.attempts[a].waiting_buf == BUF_TOP
    st.attempts[a].local += waited
    st.attempts[a].waiting_buf = BUF_NONE
    st.attempts[a].buf_slot = slot
    st.attempts[a].buf_len = 0
    if top:
        st.attempts[a].deadline = _add(st.attempts[a].deadline, waited)
        _at_top(st, a)


def get_chunk[E: Entry](mut st: _State[E], get: UInt64, bytes: Span[UInt8, _]) -> Int:
    """Takes bytes of `get`'s body; how many it took."""
    var a = st.attempt_of_get(get)
    if a < 0 or not wants_bytes(st, get):
        return 0
    if not st.attempts[a].in_chunk:
        st.attempts[a].in_chunk = True
        st.attempts[a].chunk_left = UInt64(len(bytes))
        st.attempts[a].chunk_stage = 0
        st.disarm(st.attempts[a].timer)
        st.attempts[a].timer = 0
        st.attempts[a].chunk_stage = 1
        if not st.attempts[a].first_at:
            st.attempts[a].first_at = st.now
            st.attempts[a].local_before_first = st.attempts[a].local
            var ms = _sat_sub(_sat_sub(st.now, st.attempts[a].t0), st.attempts[a].local)
            var sig = st.attempts[a].signals.copy()
            _observe(st, a, Optional[UInt32](_u32(ms)), sig, OUTCOME_SERVED)
            st.baselines.first_byte(size_class(st.attempts[a].spec.size), _u32(ms))
            var ev = _Event(EV_FIRST_BYTE, st.attempts[a].id, st.attempts[a].attempt)
            if not st.deliver(st.attempts[a].op, ev^):
                st.attempts[a].suspended = True
                return 0
    return _take(st, a, bytes)


def _take[E: Entry](mut st: _State[E], a: Int, bytes: Span[UInt8, _]) -> Int:
    if st.attempts[a].chunk_stage == 1:
        var n = st.attempts[a].chunk_left
        st.stats.bytes_fetched += n
        if n > st.attempts[a].part_left():
            # A body longer than its part: nothing of this chunk is used.
            st.stats.bytes_wasted += n
            _drop_buffer(st, a, True)
            _cancel_get(st, a)
            st.attempts[a].in_chunk = False
            var f = _fail(st, a, FAIL_TRANSPORT, 0)
            _finish(st, a, f^)
            return len(bytes)
        st.attempts[a].chunk_stage = 2
    var avail = Int(st.attempts[a].chunk_left)
    if len(bytes) < avail:
        avail = len(bytes)
    var taken = 0
    while taken < avail:
        if st.attempts[a].buf_slot < 0:
            var cls = st.attempts[a].class_
            var slot = st.take_buffer(st.attempts[a].id, cls)
            if slot < 0:
                st.attempts[a].waiting_buf = BUF_MID
                st.attempts[a].buf_asked = st.now
                return taken
            st.attempts[a].buf_slot = slot
            st.attempts[a].buf_len = 0
        var room = Int(st.attempts[a].cell_len - st.attempts[a].buf_len)
        var take = room if room < avail - taken else avail - taken
        st.write_buffer(st.attempts[a].buf_slot, st.attempts[a].buf_len, bytes[taken : taken + take])
        st.attempts[a].buf_len += UInt64(take)
        st.attempts[a].chunk_left -= UInt64(take)
        taken += take
        if st.attempts[a].buf_len < st.attempts[a].cell_len:
            continue
        if not _cell_full(st, a):
            return taken
    if st.attempts[a].chunk_left == 0:
        _chunk_end(st, a)
    return taken


def _chunk_end[E: Entry](mut st: _State[E], a: Int):
    st.attempts[a].in_chunk = False
    st.attempts[a].deadline = _add(st.now, st.attempts[a].stall_ms)
    _at_top(st, a)


def _cell_full[E: Entry](mut st: _State[E], a: Int) -> Bool:
    """The current cell is full: it is checked and handed to the op; false
    when the attempt now waits (for the verdict or its op's channel)."""
    var cell = st.attempts[a].next
    var size = st.attempts[a].spec.size
    st.attempts[a].left -= st.attempts[a].cell_len
    st.attempts[a].next += 1
    st.attempts[a].cell_len = cell_range_of(size, st.attempts[a].next)[1]
    var slot = st.attempts[a].buf_slot
    var len = st.attempts[a].buf_len
    st.attempts[a].buf_slot = -1
    st.attempts[a].buf_len = 0
    if not st.attempts[a].spec.digests:
        return _hand(st, a, cell, slot, len, None)
    var expected = st.attempts[a].spec.digests.value().cell_digest(cell)
    if not expected:
        return _hand(st, a, cell, slot, len, Optional[UInt8](VERDICT_MISMATCH))
    var job = st.new_id()
    st.jobs.append(_Job(job, JOB_VERIFY, slot, len, st.attempts[a].id, 0, cell, False))
    st.attempts[a].verifying = job
    st.emit(Action.verify(job, st.attempts[a].spec.id, cell, expected.value()))
    return False


def _hand[E: Entry](mut st: _State[E], a: Int, cell: UInt32, slot: Int, len: UInt64, verdict: Optional[UInt8]) -> Bool:
    var ev = _Event(EV_CELL, st.attempts[a].id, st.attempts[a].attempt)
    ev.source = st.attempts[a].source.copy()
    ev.cell = cell
    ev.slot = slot
    ev.len = len
    ev.verdict = verdict
    if not st.deliver(st.attempts[a].op, ev^):
        st.attempts[a].suspended = True
        return False
    return True


def verified[E: Entry](mut st: _State[E], job: UInt64, verdict: UInt8):
    """The verdict on a cell's bytes (`VERDICT_*`): the cell goes to the
    op."""
    var j = st.job_at(job)
    if j < 0 or st.jobs[j].kind != JOB_VERIFY:
        return
    var done = st.jobs.pop(j)
    var a = st.attempt_at(done.owner)
    # An attempt waiting for a verdict takes no event and runs no timer, so
    # only an abort ends it, and the abort drops its job (`attempt_abort`).
    # In Rust the verdict is awaited inside the attempt's task.
    debug_assert[assert_mode="safe"](a >= 0, "a verdict for an attempt that is gone")
    st.attempts[a].verifying = 0
    if _hand(st, a, done.cell, done.slot, done.len, Optional[UInt8](verdict)):
        _resume(st, a)


def unsuspended[E: Entry](mut st: _State[E], id: UInt64):
    """The op took the event attempt `id` was suspended on."""
    var a = st.attempt_at(id)
    if a < 0:
        return
    st.attempts[a].suspended = False
    _resume(st, a)


def _resume[E: Entry](mut st: _State[E], a: Int):
    """Attempt `a` waits no more: a chunk all taken ends."""
    if not st.attempts[a].in_chunk or st.attempts[a].chunk_left != 0:
        return
    if st.attempts[a].chunk_stage == 1:
        # An empty chunk whose first byte was told.
        st.attempts[a].chunk_stage = 2
    _chunk_end(st, a)


def get_end[E: Entry](mut st: _State[E], get: UInt64):
    """The body of `get` ended."""
    var a = st.attempt_of_get(get)
    if a < 0 or st.attempts[a].state != GET_RECEIVING:
        return
    if not _at_read(st, a):
        st.attempts[a].held = HELD_END
        return
    _end(st, a)


def _end[E: Entry](mut st: _State[E], a: Int):
    st.disarm(st.attempts[a].timer)
    st.attempts[a].timer = 0
    st.attempts[a].get = 0
    st.attempts[a].held = HELD_NONE
    if not st.attempts[a].complete():
        _drop_buffer(st, a, True)
        var f = _fail(st, a, FAIL_TRANSPORT, 0)
        _finish(st, a, f^)
        return
    _drop_buffer(st, a, False)
    ref at = st.attempts[a]
    var from_ = at.first_at.value() if at.first_at else at.t0
    var elapsed = _sat_sub(_sat_sub(st.now, from_), _sat_sub(at.local, at.local_before_first))
    var len = at.range_len if at.range_len > 0 else UInt64(1)
    var scaled = elapsed * CELL_BYTES if elapsed <= UInt64.MAX // CELL_BYTES else UInt64.MAX
    var ms_per_mib = scaled // len
    var node = Optional[NodeId](at.source.device.node_id())
    var sc = size_class(at.spec.size)
    st.observe(Observation.network(node, _u32(ms_per_mib)))
    st.baselines.ms_per_mib(sc, _u32(ms_per_mib))
    st.attempts[a].state = GET_IDLE
    st.attempts[a].run += 1
    _next_run(st, a)


def fire_attempt_timer[E: Entry](mut st: _State[E], var timer: _Timer[E]):
    """A first-byte or stall timer of an attempt fired."""
    var a = st.attempt_at(timer.target)
    # Every end of an attempt and every change of its timer disarms the
    # timer it replaces, so a timer that fires is its attempt's current one
    # (in Rust the timer is a future of the attempt's own task).
    debug_assert[assert_mode="safe"](
        a >= 0 and st.attempts[a].timer == timer.id,
        "a timer of an attempt that is gone fired",
    )
    st.attempts[a].timer = 0
    if st.attempts[a].state == GET_SENT:
        var out = st.attempts[a].out_at
        if out and out.value() == timer.mark:
            _cancel_get(st, a)
            var f = _refused(st, a, FAIL_STALL, 0, DriveSignals.none())
            _finish(st, a, f^)
        elif out:
            # Sent again since: the timeout runs from the last send.
            var t = st.new_timer(TIMER_FIRST_BYTE, _add(out.value(), st.attempts[a].first_byte_ms), st.attempts[a].id)
            t.mark = out.value()
            st.attempts[a].timer = st.arm(t^)
        return
    # A timer runs only while the GET is sent or its body comes.
    debug_assert[assert_mode="safe"](
        st.attempts[a].state == GET_RECEIVING,
        "a timer of an idle attempt fired",
    )
    _cancel_get(st, a)
    _drop_buffer(st, a, True)
    var f: _Fail
    if st.attempts[a].first_at:
        f = _fail(st, a, FAIL_STALL, 0)
    else:
        var sig = st.attempts[a].signals.copy()
        f = _refused(st, a, FAIL_STALL, 0, sig)
    _finish(st, a, f^)
