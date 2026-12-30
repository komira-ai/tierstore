# =============================================================================
# resolve.mojo: the `LOCATE` step and the lost path (4.1, 4.6, 10.6).
#
# A port of crates/tierstore-fetch/src/resolve.rs. A fill resolves once when
# it starts (open the entry, `LOCATE`, pin the generation, plan the parts)
# and again, single flight, when a part finds its copy gone (404) or runs out
# of attempts. The resolve is a state of the fill: `RESOLVE_OPENING` while
# its `ACTION_OPEN` is out (answered by `opened` or `open_failed`),
# `RESOLVE_LOCATING` while its `ACTION_LOCATE` is out (answered by `located`
# or `locate_failed`), and `RESOLVE_BACKOFF` while it waits (timer
# `TIMER_LOCATE`) to ask again.
#
# A hit is served. A miss that is not definitive, or an error, waits and asks
# again with a jittered backoff (doubling from `locate_backoff_ms` up to
# `backoff_max_ms`) for up to `unavailable_wait_ms`. A definitive miss, or one
# still not definitive when the wait ends, loses the fill: every waiter of an
# unsatisfied cell gets `lost`, and after `lost_ttl_ms` (timer
# `TIMER_LOST_TTL`) the fill starts a new life or is forgotten. A location
# with no copy of the pinned generation (or of another size) fails the fill:
# its waiters get EIO, and the next request starts a new life.
#
# The ops that asked again (`relocating`) are told the answer through
# `_State.relocated` once the resolve ends.
# =============================================================================

from tierstore_cache import CELL_BYTES

from .action import Action
from .entry import Entry
from .engine_state import _Relocated, _State
from .fill import (
    PHASE_LOST,
    PHASE_READY,
    PHASE_STARTING,
    RESOLVE_BACKOFF,
    RESOLVE_LOCATING,
    RESOLVE_NONE,
    RESOLVE_OPENING,
    RESOLVED_FAILED,
    RESOLVED_FOUND,
    RESOLVED_LOST,
)
from .ids import Class
from .plan import PlanInput, plan
from .settle import nudge, scan
from .stats import TIMER_LOCATE, TIMER_LOST_TTL
from .upstream import LOCATED_DEFINITIVE_MISS, LOCATED_FOUND, Located, Location


def start[E: Entry](mut st: _State[E], seq: UInt64):
    """Starts fill `seq`: `idle -> starting`, and its first resolve."""
    var i = st.fill_at(seq)
    if i >= 0:
        st.fills[i].phase = PHASE_STARTING
        resolving(st, i)
    st.stats.fills += 1


def resolving[E: Entry](mut st: _State[E], i: Int):
    """Starts the resolve of fill `i` unless one is in flight."""
    if st.fills[i].resolve != RESOLVE_NONE:
        return
    # `LOCATE` is asked as of the best class the fill is wanted at now,
    # `background` if nothing is wanted of it.
    var best = st.fills[i].best_class()
    st.fills[i].resolve_class = best.value() if best else Class.BACKGROUND
    # A new life of a lost fill holds its entry again from here.
    st.fills[i].set_hold(True)
    if not st.fills[i].entry:
        st.fills[i].resolve = RESOLVE_OPENING
        st.emit(Action.open(st.fills[i].seq, st.fills[i].spec.id, st.fills[i].spec.size))
        return
    _locate_start(st, i)


def _locate_start[E: Entry](mut st: _State[E], i: Int):
    var wait = st.config.unavailable_wait_ms
    st.fills[i].resolve_deadline = st.now + wait if wait <= UInt64.MAX - st.now else UInt64.MAX
    st.fills[i].resolve_backoff = st.config.locate_backoff_ms
    _ask(st, i)


def _ask[E: Entry](mut st: _State[E], i: Int):
    st.stats.locates += 1
    var id = st.new_id()
    st.fills[i].resolve = RESOLVE_LOCATING
    st.fills[i].resolve_call = id
    st.emit(Action.locate(id, st.fills[i].spec.id.key, st.fills[i].resolve_class))


def opened[E: Entry](mut st: _State[E], seq: UInt64, var entry: E):
    """The entry of fill `seq` is open: the fill holds it, and asks
    `LOCATE`."""
    var i = st.fill_at(seq)
    if i < 0 or st.fills[i].resolve != RESOLVE_OPENING:
        return
    st.fills[i].entry = entry^
    st.fills[i].held = False
    st.fills[i].set_hold(True)
    _locate_start(st, i)


def open_failed[E: Entry](mut st: _State[E], seq: UInt64):
    """The entry of fill `seq` did not open: the fill fails."""
    var i = st.fill_at(seq)
    if i < 0 or st.fills[i].resolve != RESOLVE_OPENING:
        return
    _done(st, i, RESOLVED_FAILED, None, 0)


def locating[E: Entry](st: _State[E], id: UInt64) -> Int:
    """The index of the fill whose `LOCATE` is `id`, or -1."""
    for i in range(len(st.fills)):
        if st.fills[i].resolve == RESOLVE_LOCATING and st.fills[i].resolve_call == id:
            return i
    return -1


def located[E: Entry](mut st: _State[E], i: Int, answer: Located, part_size: UInt64):
    """The answer of fill `i`'s `LOCATE` (`locating`); `part_size` is the
    budget's part size of the fill's pack."""
    if answer.kind == LOCATED_FOUND and answer.location:
        _done(st, i, RESOLVED_FOUND, answer.location.value().copy(), part_size)
    elif answer.kind == LOCATED_DEFINITIVE_MISS:
        _done(st, i, RESOLVED_LOST, None, 0)
    else:
        _again(st, i)


def locate_failed[E: Entry](mut st: _State[E], id: UInt64):
    """`LOCATE` `id` failed: asked again after a backoff."""
    var i = locating(st, id)
    if i >= 0:
        _again(st, i)


def _again[E: Entry](mut st: _State[E], i: Int):
    var deadline = st.fills[i].resolve_deadline
    if st.now >= deadline:
        _done(st, i, RESOLVED_LOST, None, 0)
        return
    var wait = st.jittered(st.fills[i].resolve_backoff)
    if wait > deadline - st.now:
        wait = deadline - st.now
    st.fills[i].resolve = RESOLVE_BACKOFF
    var t = st.new_timer(TIMER_LOCATE, st.now + wait, st.fills[i].seq)
    _ = st.arm(t^)
    var b = st.fills[i].resolve_backoff
    var doubled = b * 2 if b <= UInt64.MAX // 2 else UInt64.MAX
    st.fills[i].resolve_backoff = doubled if doubled < st.config.backoff_max_ms else st.config.backoff_max_ms


def fire_locate[E: Entry](mut st: _State[E], seq: UInt64):
    """The backoff of fill `seq`'s resolve ended: `LOCATE` again."""
    var i = st.fill_at(seq)
    if i >= 0 and st.fills[i].resolve == RESOLVE_BACKOFF:
        _ask(st, i)


def _extent_cuts(location: Location) -> List[UInt32]:
    """The cells at which a source's extent begins or ends inside the object,
    ascending, each once."""
    var cuts = List[UInt32]()
    for k in range(len(location.sources)):
        var ext = location.sources[k].extent
        var ends = List[UInt64]()
        ends.append(ext.offset)
        var e = ext.end()
        if e:
            ends.append(e.value())
        for b in range(len(ends)):
            if ends[b] % CELL_BYTES != 0:
                continue
            var q = ends[b] // CELL_BYTES
            var c = UInt32(q) if q <= UInt64(UInt32.MAX) else UInt32.MAX
            var seen = False
            for x in range(len(cuts)):
                if cuts[x] == c:
                    seen = True
                    break
            if not seen:
                cuts.append(c)
    sort(cuts)
    return cuts^


def _accept[E: Entry](mut st: _State[E], i: Int, var location: Location, part_size: UInt64) -> UInt8:
    """Takes a found location into fill `i`: the pinned generation, the
    copies, the plan."""
    var size_ok = not location.size or location.size.value() == st.fills[i].spec.size
    var pinned = st.fills[i].pinned.value() if st.fills[i].pinned else location.generation
    var held = pinned == location.generation
    for k in range(len(location.conflicts)):
        if location.conflicts[k] == pinned:
            held = True
    if not (size_ok and held):
        return RESOLVED_FAILED
    st.fills[i].pinned = pinned
    if len(st.fills[i].pieces) == 0:
        var cuts = _extent_cuts(location)
        var input = PlanInput(st.fills[i].spec.size, part_size, st.fills[i].touch_first, st.fills[i].touch_cells)
        if not st.fills[i].touched:
            input = PlanInput(st.fills[i].spec.size, part_size, 0, 0)
        st.fills[i].pieces = plan(st.config, input, cuts)
    st.fills[i].location = location^
    return RESOLVED_FOUND


def _done[E: Entry](mut st: _State[E], i: Int, found: UInt8, var location: Optional[Location], part_size: UInt64):
    """The resolve of fill `i` ended with `found` (`RESOLVED_*`; the location
    with `RESOLVED_FOUND`)."""
    var seq = st.fills[i].seq
    st.fills[i].resolve = RESOLVE_NONE
    var asked = st.fills[i].relocating.copy()
    st.fills[i].relocating = List[UInt64]()
    var resolved = found
    if found == RESOLVED_FOUND:
        resolved = _accept(st, i, location.take(), part_size)
    if resolved != RESOLVED_FOUND:
        for k in range(len(asked)):
            if asked[k] not in st.fills[i].ending:
                st.fills[i].ending.append(asked[k])
    if resolved == RESOLVED_FOUND:
        st.fills[i].phase = PHASE_READY
        # Wants taken before the entry was open may be on `recheck` or
        # evicting cells.
        if st.fills[i].entry:
            var wanted = List[UInt32]()
            for item in st.fills[i].wants.items():
                wanted.append(UInt32(item.key))
            sort(wanted)
            var s = scan(st, i, wanted)
            nudge(st, i, s)
    elif resolved == RESOLVED_LOST:
        lose(st, i)
        # With no op in flight nothing more is fetched into the entry: the
        # fill holds it no longer (else `retire` lets go once the last op
        # ends).
        if len(st.fills[i].ops) == 0:
            st.fills[i].set_hold(False)
        st.stats.packs_lost += 1
        var ttl = st.config.lost_ttl_ms
        var t = st.new_timer(TIMER_LOST_TTL, st.now + ttl if ttl <= UInt64.MAX - st.now else UInt64.MAX, seq)
        t.mark = st.fills[i].life
        _ = st.arm(t^)
    else:
        fail_life(st, i)
        st.stats.fills_failed += 1
    _ = st.refresh(seq)
    st.retire(seq)
    st.bump(seq)
    for k in range(len(asked)):
        st.relocated.append(_Relocated(asked[k], resolved))


def reset[E: Entry](mut st: _State[E], i: Int):
    """The fill's state as a new life starts."""
    st.fills[i].reset()


def lose[E: Entry](mut st: _State[E], i: Int):
    """Fill `i` is lost: every op of it stops, and every waiter of an
    unsatisfied cell gets `lost`."""
    reset(st, i)
    st.fills[i].phase = PHASE_LOST
    st.clear_wants(i)


def fail_life[E: Entry](mut st: _State[E], i: Int):
    """Fill `i` failed for its waiters (EIO), and the next request starts a
    new life."""
    var cells = st.fills[i].cells
    st.fail_cells(i, 0, cells)
    reset(st, i)


def fire_lost_ttl[E: Entry](mut st: _State[E], seq: UInt64, life: UInt64):
    """After `lost_ttl_ms` a lost fill is forgotten (or starts a new life if
    someone asks again)."""
    var i = st.fill_at(seq)
    if i >= 0 and st.fills[i].phase == PHASE_LOST and st.fills[i].life == life:
        reset(st, i)
    st.retire(seq)
    st.bump(seq)
