# =============================================================================
# queue.mojo: the queue of one class (4.5).
#
# A port of crates/tierstore-fetch/src/queue.rs: deficit round robin across
# clients, quantum one part of the current `P`, oldest client first; within a
# client by `(rank, offset)` (then fill and item); and the active-pack window
# (at most `window` packs partly filled per class). Pure: the engine says
# which fill's items exist and which fills are active.
# =============================================================================

from .ids import ClientId, Rank


@fieldwise_init
struct ItemRef(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """What a queued item is, as the engine names it: a fill (older fills
    first on a tie) and an item of that fill."""

    var fill: UInt64
    var item: UInt64

    def __eq__(self, other: ItemRef) -> Bool:
        return self.fill == other.fill and self.item == other.item

    def __ne__(self, other: ItemRef) -> Bool:
        return not self == other

    def __lt__(self, other: ItemRef) -> Bool:
        if self.fill != other.fill:
            return self.fill < other.fill
        return self.item < other.item

    def write_to[W: Writer](self, mut writer: W):
        """`fill/item`."""
        writer.write(self.fill, "/", self.item)


@fieldwise_init
struct Queued(Copyable, ImplicitlyCopyable, Movable):
    """One queued item: the client whose want ranks it, the rank of its
    first needed cell, its offset in its pack, the bytes it would fetch, and
    what it is."""

    var client: ClientId
    var rank: Rank
    var offset: UInt64
    var size: UInt64
    var what: ItemRef


def _before(a: Queued, b: Queued) -> Bool:
    """Whether `a` goes before `b` within one client: by rank, offset, then
    fill and item."""
    if a.rank.value != b.rank.value:
        return a.rank.value < b.rank.value
    if a.offset != b.offset:
        return a.offset < b.offset
    return a.what < b.what


def _same_key(a: Queued, b: Queued) -> Bool:
    return a.rank.value == b.rank.value and a.offset == b.offset and a.what == b.what


struct _ClientQueue(Copyable, Movable):
    var client: ClientId
    # Sorted by `_before`; one item per key.
    var items: List[Queued]
    var deficit: UInt64

    def __init__(out self, client: ClientId):
        self.client = client
        self.items = List[Queued]()
        self.deficit = 0

    def insert(mut self, q: Queued):
        for i in range(len(self.items)):
            if _same_key(self.items[i], q):
                self.items[i] = q
                return
            if _before(q, self.items[i]):
                self.items.insert(i, q)
                return
        self.items.append(q)


struct ClassQueue(Movable, Sized):
    """The queue of one class."""

    # The clients with items, in round order (a new client joins at the back).
    var _ring: List[_ClientQueue]
    # Fills with a part of this class in flight or queued after one was
    # dispatched.
    var _active: List[UInt64]
    var _window: Int

    def __init__(out self, window: Int):
        """An empty queue with an active-pack window of `window` packs
        (`Int.MAX`: none)."""
        self._ring = List[_ClientQueue]()
        self._active = List[UInt64]()
        self._window = window

    def set_fill(mut self, fill: UInt64, items: List[Queued]):
        """Replaces every item of `fill` with `items`."""
        for c in range(len(self._ring)):
            var kept = List[Queued]()
            for i in range(len(self._ring[c].items)):
                if self._ring[c].items[i].what.fill != fill:
                    kept.append(self._ring[c].items[i])
            self._ring[c].items = kept^
        for i in range(len(items)):
            var it = items[i]
            var at = -1
            for c in range(len(self._ring)):
                if self._ring[c].client == it.client:
                    at = c
                    break
            if at < 0:
                self._ring.append(_ClientQueue(it.client))
                at = len(self._ring) - 1
            self._ring[at].insert(it)
        var ring = List[_ClientQueue]()
        for c in range(len(self._ring)):
            if len(self._ring[c].items) > 0:
                ring.append(self._ring[c].copy())
        self._ring = ring^

    def activate(mut self, fill: UInt64):
        """Marks `fill` as partly filled in this class (a part of it was
        dispatched)."""
        if not self.is_active(fill):
            self._active.append(fill)

    def deactivate(mut self, fill: UInt64):
        """`fill` has no part of this class queued or in flight any more."""
        for i in range(len(self._active)):
            if self._active[i] == fill:
                _ = self._active.pop(i)
                return

    def is_active(self, fill: UInt64) -> Bool:
        """Whether `fill` is in the active window."""
        for i in range(len(self._active)):
            if self._active[i] == fill:
                return True
        return False

    def _eligible(self, fill: UInt64) -> Bool:
        return len(self._active) < self._window or self.is_active(fill)

    def _head(self, c: Int) -> Int:
        """The index of client `c`'s first item in the window, or -1."""
        for i in range(len(self._ring[c].items)):
            if self._eligible(self._ring[c].items[i].what.fill):
                return i
        return -1

    def pick(mut self, quantum: UInt64) -> Optional[Queued]:
        """The next item by deficit round robin with `quantum` bytes,
        removed from the queue, or none when no queued item is in the
        window."""
        var some = False
        for c in range(len(self._ring)):
            if self._head(c) >= 0:
                some = True
                break
        if not some:
            return None
        var q = quantum if quantum > 0 else UInt64(1)
        while True:
            var head = self._head(0)
            if head >= 0 and self._ring[0].items[head].size <= self._ring[0].deficit:
                var picked = self._ring[0].items.pop(head)
                self._ring[0].deficit -= picked.size
                if len(self._ring[0].items) == 0:
                    _ = self._ring.pop(0)
                return picked
            if head >= 0:
                var d = self._ring[0].deficit
                self._ring[0].deficit = UInt64.MAX if q > UInt64.MAX - d else d + q
            var front = self._ring.pop(0)
            self._ring.append(front^)

    def __len__(self) -> Int:
        """The number of queued items."""
        var n = 0
        for c in range(len(self._ring)):
            n += len(self._ring[c].items)
        return n

    def is_empty(self) -> Bool:
        """Whether nothing is queued."""
        return len(self) == 0
