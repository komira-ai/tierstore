# =============================================================================
# engine_pump.mojo: the class picks and the claims of dispatched items.
#
# A port of `class_loop`, `pick`, `acquire_and_run` and `claim` of
# crates/tierstore-fetch/src/engine.rs. Each class picks its next item by
# deficit round robin while fewer than `acquire_slots` of its items wait for a
# permit (`pick`); a picked item joins the engine's FIFO of requests waiting
# for a permit (`_State.permits`), for each of which the engine asks the
# budget, in order, until it is granted (engine.mojo). A granted item claims
# the cells it can still claim, and the op that owns them runs
# (`granted_dispatch`); an item that claims nothing gives its permit back.
# =============================================================================

from tierstore_cache import runs_of

from .budget import Charge, Permit
from .engine_state import _Dispatch, _PermitWait, _State
from .entry import Entry
from .fill import _IdClass
from .ids import Class, NodeId
from .op import op_run
from .route import first_choice
from .upstream import DeviceRef, Source


def pick[E: Entry](mut st: _State[E], c: Int, quantum: UInt64) -> Bool:
    """Picks the next item of class index `c` into the FIFO of permits;
    whether one was picked."""
    if st.acquiring[c] >= st.config.acquire_slots:
        return False
    var q = st.pick_queue(c, quantum)
    if not q:
        return False
    var item = q.value()
    var i = st.fill_at(item.what.fill)
    # A fill is forgotten only with its items (`retire`).
    debug_assert[assert_mode="safe"](i >= 0, "a queued item of a fill that is gone")
    var class_ = Class.of_index(c)
    st.fills[i].dispatching.append(_IdClass(item.what.item, class_))
    st.acquiring[c] += 1
    st.activate(c, item.what.fill)
    var source = Optional[Source]()
    if st.fills[i].location:
        var ex = st.fills[i].excluded_indexes()
        ref loc = st.fills[i].location.value()
        var k = first_choice(loc, ex, st.book, st.now, item.offset)
        if k:
            source = loc.sources[k.value()].copy()
    var charge: Charge
    if source:
        charge = st.charge(class_, source.value())
    else:
        charge = Charge(class_, 1, List[DeviceRef](), Optional[NodeId]())
    var d = _Dispatch(item.what.fill, item.what.item, class_, item.client, item.rank, st.fills[i].life, source^, charge.copy())
    # The queue was made before this item was picked: what the fill queues
    # now may differ.
    _ = st.refresh(item.what.fill)
    st.permits.append(_PermitWait(0, Optional(d^), charge^, st.new_asker()))
    return True


def granted_dispatch[E: Entry](mut st: _State[E], d: _Dispatch, permit: Permit):
    """A dispatched item has its permit: it claims its still-pending cells,
    and the op that owns them runs; with nothing claimed the permit goes
    back."""
    var c = d.class_.index()
    st.acquiring[c] -= 1
    st.next_seq += 1
    var op = st.next_seq
    var tokens = List[UInt32]()
    var i = st.fill_at(d.seq)
    if i >= 0:
        var k = 0
        while k < len(st.fills[i].dispatching):
            if st.fills[i].dispatching[k].id == d.item and st.fills[i].dispatching[k].class_ == d.class_:
                _ = st.fills[i].dispatching.pop(k)
            else:
                k += 1
        # A fill leaves `ready` only into a new life: an item of an older life
        # claims nothing.
        var cells = List[UInt32]()
        if st.fills[i].life == d.life:
            cells = st.fills[i].claimable(d.item)
        if st.fills[i].entry and st.fills[i].pinned:
            var runs = runs_of(cells)
            for r in range(len(runs)):
                var cell = UInt64(runs[r].first)
                while cell < runs[r].end():
                    if st.fills[i].entry.value().claim(UInt32(cell)):
                        st.fills[i].owner[cell] = op
                        tokens.append(UInt32(cell))
                    cell += 1
            if len(tokens) > 0:
                st.fills[i].ops.append(_IdClass(op, d.class_))
    _ = st.refresh(d.seq)
    st.retire(d.seq)
    if len(tokens) == 0:
        st.give_back(permit)
        return
    # The fill holds an op now, so it was not forgotten.
    i = st.fill_at(d.seq)
    var entry = st.fills[i].entry.value().copy()
    var generation = st.fills[i].pinned.value()
    op_run(st, d, op, tokens^, entry, generation, permit)
