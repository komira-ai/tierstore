# =============================================================================
# copier_index.mojo: the two ordered indexes of the copier's queue, each taking
# a number out in O(log n) amortized (the Rust queue's BTreeSet and BTreeMap
# pop_first and remove, crates/tierstore/src/outbox_copier/queue.rs).
#
#   - `CopyRun`: numbers added in ascending order and taken out in any order.
#     A taken number stays in its place, marked, until the marks outnumber the
#     numbers still held; then the list is rebuilt without them. So an add is
#     O(1), a find or a take O(log n) and a rebuild O(n) paid for by the takes
#     before it, where a list that closes the gap shifts every number behind
#     the one it takes.
#   - `CopyDueHeap`: pairs of a time and a number, the least first, with the
#     place of each number kept so that a number can be taken out from the
#     middle.
# =============================================================================

from .outbox_seq import OutboxSeq

comptime _SLACK = 16
"""How many marked numbers a `CopyRun` carries before it considers rebuilding
itself."""


struct CopyRun(Copyable, Movable):
    """Numbers in ascending order, each added after every number held before
    it (module header)."""

    var _items: List[OutboxSeq]
    var _held: List[Bool]
    var _head: Int
    """The place of the first number still held (the length when none)."""
    var _count: Int

    def __init__(out self):
        self._items = List[OutboxSeq]()
        self._held = List[Bool]()
        self._head = 0
        self._count = 0

    def count(self) -> Int:
        """How many numbers it holds."""
        return self._count

    def first(self) -> Optional[OutboxSeq]:
        """The least number held, or none."""
        if self._count == 0:
            return Optional[OutboxSeq]()
        return Optional[OutboxSeq](self._items[self._head])

    def append(mut self, seq: OutboxSeq):
        """Adds `seq`, which is above every number added before."""
        self._items.append(seq)
        self._held.append(True)
        self._count += 1

    def begin(self) -> Int:
        """The place of the least number held; the end when none."""
        return self._head

    def lower(self, seq: OutboxSeq) -> Int:
        """The place of the first number not before `seq`, taken out or not;
        the end when none."""
        return self._bound(seq, False)

    def upper(self, seq: OutboxSeq) -> Int:
        """The place of the first number after `seq`, taken out or not; the
        end when none."""
        return self._bound(seq, True)

    def _bound(self, seq: OutboxSeq, past: Bool) -> Int:
        var lo = self._head
        var hi = len(self._items)
        while lo < hi:
            var mid = (lo + hi) // 2
            if self._items[mid] < seq or (past and self._items[mid] == seq):
                lo = mid + 1
            else:
                hi = mid
        return lo

    def end(self) -> Int:
        """The place after the last number."""
        return len(self._items)

    def next_held(self, at: Int) -> Int:
        """The place of the first number still held at `at` or after it; the
        end when none."""
        var place = at
        while place < len(self._items) and not self._held[place]:
            place += 1
        return place

    def at(self, place: Int) -> OutboxSeq:
        """The number at `place`, a place that `next_held` gave."""
        return self._items[place]

    def upto(self, seq: OutboxSeq) -> List[OutboxSeq]:
        """The numbers held up to and including `seq`, in order."""
        var out = List[OutboxSeq]()
        var place = self.next_held(self._head)
        while place < len(self._items) and self._items[place] <= seq:
            out.append(self._items[place])
            place = self.next_held(place + 1)
        return out^

    def remove(mut self, seq: OutboxSeq):
        """Takes `seq` out if it is held."""
        var place = self.lower(seq)
        if place >= len(self._items) or self._items[place] != seq or not self._held[place]:
            return
        self._held[place] = False
        self._count -= 1
        if self._count == 0:
            self._items.clear()
            self._held.clear()
            self._head = 0
            return
        self._head = self.next_held(self._head)
        var gone = len(self._items) - self._count
        if gone > _SLACK and gone > self._count:
            self._rebuild()

    def _rebuild(mut self):
        var items = List[OutboxSeq]()
        for place in range(self._head, len(self._items)):
            if self._held[place]:
                items.append(self._items[place])
        self._items = items^
        self._held = List[Bool](length=len(self._items), fill=True)
        self._head = 0


@fieldwise_init
struct CopyDue(Copyable, ImplicitlyCopyable, Movable):
    """A time and the number of the record that waits for it."""

    var due: UInt64
    var seq: OutboxSeq

    def before(self, other: CopyDue) -> Bool:
        """Whether this is earlier than `other`: by time, then by number."""
        if self.due != other.due:
            return self.due < other.due
        return self.seq < other.seq


struct CopyDueHeap(Movable):
    """`CopyDue` pairs, the earliest first, one for each number."""

    var _items: List[CopyDue]
    var _place: Dict[UInt64, Int]

    def __init__(out self):
        self._items = List[CopyDue]()
        self._place = Dict[UInt64, Int]()

    def count(self) -> Int:
        """How many pairs it holds."""
        return len(self._items)

    def contains(self, seq: OutboxSeq) -> Bool:
        """Whether it holds a pair for `seq`."""
        return self._place.get(seq.value, -1) >= 0

    def peek(self) -> Optional[CopyDue]:
        """The earliest pair, or none."""
        if len(self._items) == 0:
            return Optional[CopyDue]()
        return Optional[CopyDue](self._items[0])

    def push(mut self, due: UInt64, seq: OutboxSeq):
        """Adds the pair, unless it holds one for `seq` already."""
        if self.contains(seq):
            return
        self._items.append(CopyDue(due, seq))
        self._place[seq.value] = len(self._items) - 1
        self._up(len(self._items) - 1)

    def pop(mut self) -> Optional[CopyDue]:
        """Takes out and gives the earliest pair, or none."""
        var top = self.peek()
        if Bool(top):
            self.remove(top.value().seq)
        return top

    def remove(mut self, seq: OutboxSeq):
        """Takes out the pair of `seq` if it holds one."""
        var at = self._place.get(seq.value, -1)
        if at < 0:
            return
        var last = len(self._items) - 1
        self._swap(at, last)
        _ = self._items.pop()
        _ = self._place.pop(seq.value, -1)
        if at < last:
            self._up(at)
            self._down(at)

    def _swap(mut self, a: Int, b: Int):
        if a == b:
            return
        var held = self._items[a]
        self._items[a] = self._items[b]
        self._items[b] = held
        self._place[self._items[a].seq.value] = a
        self._place[self._items[b].seq.value] = b

    def _up(mut self, from_at: Int):
        var at = from_at
        while at > 0:
            var parent = (at - 1) // 2
            if not self._items[at].before(self._items[parent]):
                return
            self._swap(at, parent)
            at = parent

    def _down(mut self, from_at: Int):
        var at = from_at
        while True:
            var least = at
            var left = 2 * at + 1
            var right = left + 1
            if left < len(self._items) and self._items[left].before(self._items[least]):
                least = left
            if right < len(self._items) and self._items[right].before(self._items[least]):
                least = right
            if least == at:
                return
            self._swap(at, least)
            at = least
