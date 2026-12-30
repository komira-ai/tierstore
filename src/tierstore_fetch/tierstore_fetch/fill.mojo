# =============================================================================
# fill.mojo: one pack's fill (4.1).
#
# A port of crates/tierstore-fetch/src/fill.rs. The Rust release keeps a fill
# in two parts, the part every task holds (`Fill`) and the scheduling state
# under the engine's lock (`FillSched`); the engine here has one owner, so
# both are one record, `_Fill`: who wants which cells at which class and
# rank, the plan, which op owns which claimed cell, the location and the
# pinned generation, failures for waiters, the fill's phase, the state of its
# resolve (the open of its entry and its `LOCATE`), and its hold of its entry.
#
# A fill holds its pack's entry under `FILL_HOLDER` from the open of the entry
# until the engine forgets the fill, or, for a lost pack, until no part of the
# fill is in flight, and again from each new life's resolve, so no removal of
# the cache takes the entry of a pack being filled.
# =============================================================================

from std.collections import Dict

from tierstore_cache import CELL_BYTES, CellState
from tierstore_cache.cells import CELL_SHIFT

from .entry import Entry, FILL_HOLDER
from .ids import Class, ClientId, Generation, Rank
from .plan import Piece
from .queue import ItemRef, Queued
from .upstream import Location, PackSpec, Source
from .wants import WantBook

comptime SUB_ITEM = UInt64(1) << 32
"""The bit of an item id that marks a demand sub-range (the low 32 bits are
its first cell); without it, the id is a piece index."""

comptime PHASE_IDLE = UInt8(0)
"""Nothing in progress: the next want opens the entry and asks `LOCATE`."""
comptime PHASE_STARTING = UInt8(1)
"""Opening the entry and asking `LOCATE`."""
comptime PHASE_READY = UInt8(2)
"""The location is known and parts can go."""
comptime PHASE_LOST = UInt8(3)
"""Lost (4.6): every waiter of an unsatisfied cell gets `lost`."""

comptime RESOLVE_NONE = UInt8(0)
comptime RESOLVE_OPENING = UInt8(1)
comptime RESOLVE_LOCATING = UInt8(2)
comptime RESOLVE_BACKOFF = UInt8(3)

comptime RESOLVED_FOUND = UInt8(0)
comptime RESOLVED_LOST = UInt8(1)
comptime RESOLVED_FAILED = UInt8(2)

comptime _FAILURES_KEPT = 64


@fieldwise_init
struct _Want(Copyable, ImplicitlyCopyable, Movable):
    """Who wants a cell, at which class and rank (the best want wins: lower
    class, then lower rank)."""

    var class_: Class
    var client: ClientId
    var rank: Rank

    def before(self, other: _Want) -> Bool:
        """Whether `(class, rank)` of this want is below the other's."""
        if self.class_ != other.class_:
            return self.class_ < other.class_
        return self.rank.value < other.rank.value


@fieldwise_init
struct _Failure(Copyable, ImplicitlyCopyable, Movable):
    """Cells `first..end` failed with EIO for the waiters waiting at event
    `seq`."""

    var seq: UInt64
    var first: UInt32
    var end: UInt32


@fieldwise_init
struct _IdClass(Copyable, ImplicitlyCopyable, Movable):
    """An op (or an item being dispatched) and its class."""

    var id: UInt64
    var class_: Class


def _has(ids: List[UInt64], id: UInt64) -> Bool:
    return id in ids


def _remove(mut ids: List[UInt64], id: UInt64):
    for i in range(len(ids)):
        if ids[i] == id:
            _ = ids.pop(i)
            return


struct _Fill[E: Entry](Copyable, Movable):
    """One pack's fill: its shared part and its scheduling state."""

    var seq: UInt64
    var spec: PackSpec
    var cells: UInt32
    var entry: Optional[Self.E]
    # Whether the fill holds its entry under `FILL_HOLDER`.
    var held: Bool
    var phase: UInt8
    # Incremented when the fill fails or is lost: an op of an older life stops.
    var life: UInt64
    var location: Optional[Location]
    var pinned: Optional[Generation]
    var excluded: List[Source]
    var pieces: List[Piece]
    # The first cell anyone asked for, and the cells of that request.
    var touched: Bool
    var touch_first: UInt32
    var touch_cells: UInt32
    var wants: Dict[UInt64, _Want]
    var owner: Dict[UInt64, UInt64]
    var ops: List[_IdClass]
    var relocating: List[UInt64]
    var ending: List[UInt64]
    var dispatching: List[_IdClass]
    var subs: Dict[UInt64, UInt32]
    var failures: List[_Failure]
    # The fill's event counter (a waiter sees only failures after it started).
    var events: UInt64
    var waiters: Int
    # The resolve in flight: `RESOLVE_NONE` when none.
    var resolve: UInt8
    var resolve_class: Class
    var resolve_deadline: UInt64
    var resolve_backoff: UInt64
    var resolve_call: UInt64
    var unavailable_since: Optional[UInt64]
    var mismatches: Dict[UInt64, UInt32]
    var rechecking: Dict[UInt64, Bool]
    var evict_poll: Bool

    def __init__(out self, seq: UInt64, spec: PackSpec, cells: UInt32):
        self.seq = seq
        self.spec = spec.copy()
        self.cells = cells
        self.entry = None
        self.held = False
        self.phase = PHASE_IDLE
        self.life = 0
        self.location = None
        self.pinned = _id_generation(spec)
        self.excluded = List[Source]()
        self.pieces = List[Piece]()
        self.touched = False
        self.touch_first = 0
        self.touch_cells = 0
        self.wants = Dict[UInt64, _Want]()
        self.owner = Dict[UInt64, UInt64]()
        self.ops = List[_IdClass]()
        self.relocating = List[UInt64]()
        self.ending = List[UInt64]()
        self.dispatching = List[_IdClass]()
        self.subs = Dict[UInt64, UInt32]()
        self.failures = List[_Failure]()
        self.events = 0
        self.waiters = 0
        self.resolve = RESOLVE_NONE
        self.resolve_class = Class.BACKGROUND
        self.resolve_deadline = 0
        self.resolve_backoff = 0
        self.resolve_call = 0
        self.unavailable_since = None
        self.mismatches = Dict[UInt64, UInt32]()
        self.rechecking = Dict[UInt64, Bool]()
        self.evict_poll = False

    # --- the entry and its hold ---------------------------------------------

    def state_of(self, cell: UInt32) -> Optional[CellState]:
        """The state of `cell` in the entry; none with no entry open."""
        if not self.entry:
            return None
        return self.entry.value().cell_state(cell)

    def set_hold(mut self, hold: Bool):
        """Holds the entry (`True`, once) or lets go of the fill's hold."""
        if not self.entry or hold == self.held:
            return
        var e = self.entry.value().copy()
        if hold:
            e.hold(FILL_HOLDER)
        else:
            _ = e.release(FILL_HOLDER)
        self.held = hold

    # --- geometry -------------------------------------------------------------

    def cell_range(self, cell: UInt32) -> Tuple[UInt64, UInt64]:
        """The offset and the length of `cell` (the last cell may be short)."""
        var start = UInt64(cell) << UInt64(CELL_SHIFT)
        var end = start + CELL_BYTES
        if end > self.spec.size:
            end = self.spec.size
        var len = end - start if end > start else UInt64(0)
        return (start, len)

    def bytes_of(self, cells: List[UInt32]) -> UInt64:
        """The bytes of `cells`."""
        var n = UInt64(0)
        for i in range(len(cells)):
            n += self.cell_range(cells[i])[1]
        return n

    # --- wants ------------------------------------------------------------------

    def want(mut self, first: UInt32, count: UInt32, w: _Want, mut book: WantBook) -> Bool:
        """Records that `w.client` wants `count` cells from `first` at
        `w.class_` and `w.rank`; whether any want changed. A cell nobody wants
        yet is left unwanted when the engine's count of wants is at its bound
        and the want is not `demand`."""
        var changed = False
        var n = UInt64(count)
        var c = UInt64(first)
        var stop = c + n
        while c < stop and c < UInt64(self.cells):
            if not self.touched:
                self.touched = True
                self.touch_first = UInt32(c)
                self.touch_cells = 0
            var old = self.wants.get(c)
            if old:
                if w.before(old.value()):
                    self.wants[c] = w
                    changed = True
            elif book.admit(w.class_):
                self.wants[c] = w
                changed = True
            c += 1
        return changed

    def drop_want(mut self, cell: UInt32, mut book: WantBook):
        """Drops the want of `cell`, if any."""
        var key = UInt64(cell)
        if key in self.wants:
            _ = self.wants.pop(key, _Want(Class.BACKGROUND, ClientId(0), Rank(0)))
            book.release(1)

    def clear_wants(mut self, mut book: WantBook):
        """Drops every want of the fill."""
        book.release(UInt64(len(self.wants)))
        self.wants = Dict[UInt64, _Want]()

    def best_class(self) -> Optional[Class]:
        """The best class the fill is wanted at now."""
        var best = Optional[Class]()
        for item in self.wants.items():
            if not best or item.value.class_ < best.value():
                best = item.value.class_
        return best

    def touch_len(mut self, first: UInt32, count: UInt32):
        """Records the size of the first request, for the plan's first
        piece."""
        if self.touched and self.touch_first == first and self.touch_cells == 0:
            self.touch_cells = count

    def fail(mut self, first: UInt32, end: UInt32, mut book: WantBook):
        """Fails `first..end` with EIO for every waiter waiting now; their
        wants are dropped."""
        self.events += 1
        self.failures.append(_Failure(self.events, first, end))
        while len(self.failures) > _FAILURES_KEPT:
            _ = self.failures.pop(0)
        var failed = List[UInt32]()
        for item in self.wants.items():
            if item.key >= UInt64(first) and item.key < UInt64(end):
                failed.append(UInt32(item.key))
        for i in range(len(failed)):
            self.drop_want(failed[i], book)

    def failed_since(self, since: UInt64, first: UInt32, end: UInt32) -> Optional[UInt32]:
        """The first cell of `first..end` that failed after event `since`."""
        var found = Optional[UInt32]()
        for i in range(len(self.failures)):
            var f = self.failures[i]
            if f.seq > since and f.first < end and first < f.end:
                var c = f.first if f.first > first else first
                if not found or c < found.value():
                    found = c
        return found

    def pending(self, c: UInt32) -> Bool:
        """Whether `c` is wanted, owned by no op and absent."""
        if UInt64(c) not in self.wants or UInt64(c) in self.owner:
            return False
        var s = self.state_of(c)
        return Bool(s) and s.value() == CellState.ABSENT

    def prune(mut self, mut book: WantBook):
        """Drops the wants of cells that no longer need a fetch (present,
        bad, or out of the entry)."""
        var done = List[UInt32]()
        for item in self.wants.items():
            var s = self.state_of(UInt32(item.key))
            if not s or s.value() == CellState.PRESENT or s.value() == CellState.BAD:
                done.append(UInt32(item.key))
        for i in range(len(done)):
            self.drop_want(done[i], book)

    def _item(self, class_: Class, id: UInt64, cells: List[UInt32]) -> Queued:
        # `cells` ascend (`items` gathers them in cell order): the first is
        # the lowest.
        var first = cells[0]
        var w = _Want(class_, ClientId(0), Rank(0))
        for i in range(len(cells)):
            var got = self.wants.get(UInt64(cells[i]))
            if got and got.value().class_ == class_:
                w = got.value()
                break
        return Queued(w.client, w.rank, self.cell_range(first)[0], self.bytes_of(cells), ItemRef(self.seq, id))

    def items(mut self, sub_range_max_cells: UInt32, mut book: WantBook) -> List[Tuple[Class, Queued]]:
        """The items this fill would queue now, by class (4.5): for each piece
        with pending cells, a demand sub-range of its demanded cells when they
        span at most `sub_range_max_cells` and less than the whole piece, and
        the piece's other pending cells at their best class. Items being
        dispatched at the same or a better class are left out. Nothing while
        the fill is not ready."""
        self.subs = Dict[UInt64, UInt32]()
        var out = List[Tuple[Class, Queued]]()
        if not self.entry:
            return out^
        self.prune(book)
        if self.phase != PHASE_READY:
            return out^
        for p in range(len(self.pieces)):
            var piece = self.pieces[p]
            var pend = List[UInt32]()
            var c = piece.first
            while c < piece.end:
                if self.pending(c):
                    pend.append(c)
                c += 1
            var lo = UInt32(0)
            var hi = UInt32(0)
            var any_demand = False
            for i in range(len(pend)):
                var w = self.wants.get(UInt64(pend[i]))
                if w and w.value().class_ == Class.DEMAND:
                    if not any_demand:
                        lo = pend[i]
                        any_demand = True
                    hi = pend[i]
            var rest = List[UInt32]()
            if any_demand and hi - lo < sub_range_max_cells and hi - lo + 1 < piece.cells():
                var sub = List[UInt32]()
                for i in range(len(pend)):
                    if pend[i] >= lo and pend[i] <= hi:
                        sub.append(pend[i])
                    else:
                        rest.append(pend[i])
                self.subs[UInt64(lo)] = hi + 1
                out.append((Class.DEMAND, self._item(Class.DEMAND, SUB_ITEM | UInt64(lo), sub)))
            else:
                rest = pend.copy()
            var best = Optional[Class]()
            for i in range(len(rest)):
                var w = self.wants.get(UInt64(rest[i]))
                if w and (not best or w.value().class_ < best.value()):
                    best = w.value().class_
            if best:
                out.append((best.value(), self._item(best.value(), UInt64(p), rest)))
        var kept = List[Tuple[Class, Queued]]()
        for i in range(len(out)):
            var skip = False
            for d in range(len(self.dispatching)):
                if self.dispatching[d].id == out[i][1].what.item and self.dispatching[d].class_ <= out[i][0]:
                    skip = True
                    break
            if not skip:
                kept.append(out[i])
        return kept^

    def claimable(self, item: UInt64) -> List[UInt32]:
        """The cells an item would claim now: the pending cells of its piece,
        or of its sub-range."""
        var first = UInt32(0)
        var end = UInt32(0)
        if item & SUB_ITEM != 0:
            first = UInt32(item & ~SUB_ITEM)
            end = self.subs.get(UInt64(first), first + 1)
        elif Int(item) < len(self.pieces):
            first = self.pieces[Int(item)].first
            end = self.pieces[Int(item)].end
        var out = List[UInt32]()
        var c = first
        while c < end:
            if self.pending(c):
                out.append(c)
            c += 1
        return out^

    # --- ops ------------------------------------------------------------------

    def has_op(self, op: UInt64) -> Bool:
        for i in range(len(self.ops)):
            if self.ops[i].id == op:
                return True
        return False

    def remove_op(mut self, op: UInt64):
        for i in range(len(self.ops)):
            if self.ops[i].id == op:
                _ = self.ops.pop(i)
                return

    def op_ending(self) -> Bool:
        """Whether an op of the fill is ending: it owns no cell, or it fetches
        nothing more (`ending`), and it has not yet left `ops`."""
        for i in range(len(self.ops)):
            var op = self.ops[i].id
            if _has(self.ending, op):
                return True
            var owning = False
            for item in self.owner.items():
                if item.value == op:
                    owning = True
                    break
            if not owning:
                return True
        return False

    def owns_any(self, first: UInt32, count: UInt32) -> Bool:
        """Whether an op still owns a cell of `first..first+count`."""
        for item in self.owner.items():
            if item.key >= UInt64(first) and item.key < UInt64(first) + UInt64(count):
                return True
        return False

    def idle(self) -> Bool:
        """Whether nothing of the fill is in progress or wanted, so the engine
        may forget it."""
        return (
            self.waiters == 0
            and len(self.ops) == 0
            and len(self.dispatching) == 0
            and self.resolve == RESOLVE_NONE
            and len(self.wants) == 0
            and len(self.rechecking) == 0
            and self.phase != PHASE_STARTING
        )

    def excluded_indexes(self) -> List[Int]:
        """The location's copies the fill excluded, as indexes."""
        var out = List[Int]()
        # Asked only by routing, which reads a fill with a location.
        debug_assert[assert_mode="safe"](
            Bool(self.location),
            "the excluded copies of a fill with no location",
        )
        ref loc = self.location.value()
        for i in range(len(loc.sources)):
            for j in range(len(self.excluded)):
                if loc.sources[i] == self.excluded[j]:
                    out.append(i)
                    break
        return out^

    def is_excluded(self, s: Source) -> Bool:
        return s in self.excluded

    def reset(mut self):
        """The fill's state as a new life starts: no location, no plan, the
        generation from the pack id."""
        self.life += 1
        self.phase = PHASE_IDLE
        self.location = None
        self.pieces = List[Piece]()
        self.touched = False
        self.touch_first = 0
        self.touch_cells = 0
        self.excluded = List[Source]()
        self.unavailable_since = None
        self.pinned = _id_generation(self.spec)


def _id_generation(spec: PackSpec) -> Optional[Generation]:
    """The generation the pack id pins (an S3-front object), if any."""
    if not spec.id.root.is_etag():
        return None
    # An etag root is 16 bytes (`PackRoot.etag` refuses any other length).
    var b = spec.id.root.bytes()
    var hi = UInt64(0)
    var lo = UInt64(0)
    for i in range(8):
        hi = (hi << 8) | UInt64(b[i])
        lo = (lo << 8) | UInt64(b[8 + i])
    return Generation(hi, lo)

