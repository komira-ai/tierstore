# =============================================================================
# outbox_index_lanes.mojo: the lanes the index knows of, and the sorted lists
# its maps are made of (the Rust release's
# crates/tierstore-outbox-index/src/lanes.rs; the rule that says which sealed
# lane is compacted is `_wants_compaction` of outbox_index.mojo, beside
# `COMPACT_LIVE_DIVISOR`).
#
# The Rust index holds `BTreeMap`s and `BTreeSet`s. Here each is one flat
# sorted list found by binary search (`index_lower_bound`, `index_keyed_bound`,
# `index_laned_bound`), so every walk is in the Rust order, and no key and no
# lane owns a list of its own: the records of a key are the run of
# `IndexKeyed` entries of that key, those of a lane the run of `IndexLaned`
# entries of that lane. Every list holds one entry per record (a list of
# lanes, one per lane), so the index reserves `max_records` entries of each at
# start and grows only when `restore` takes records past that.
# =============================================================================

from .outbox_index_types import LaneId
from .outbox_seq import OutboxSeq


def index_lower_bound[T: Comparable & Copyable & Deinitable](items: List[T], key: T) -> Int:
    """The first position of the ascending list `items` whose item is not less
    than `key`; the length when every item is less."""
    var lo = 0
    var hi = len(items)
    while lo < hi:
        var mid = (lo + hi) // 2
        if items[mid] < key:
            lo = mid + 1
        else:
            hi = mid
    return lo


struct IndexSeqs(Copyable, Movable):
    """A set of sequence numbers in ascending order (a `BTreeSet<Seq>`)."""

    var items: List[OutboxSeq]
    """The sequence numbers, strictly ascending."""

    def __init__(out self, *, capacity: Int):
        """An empty set with room for `capacity` sequence numbers."""
        self.items = List[OutboxSeq](capacity=capacity)

    def count(self) -> Int:
        """How many there are."""
        return len(self.items)

    def is_empty(self) -> Bool:
        """Whether there is none."""
        return len(self.items) == 0

    def find(self, seq: OutboxSeq) -> Int:
        """The position of `seq`, or -1 when the set does not hold it."""
        var at = index_lower_bound(self.items, seq)
        if at < len(self.items) and self.items[at] == seq:
            return at
        return -1


@fieldwise_init
struct IndexKeyed(Copyable, Movable):
    """A record of a key: the entries of the index's key list, in the order of
    key, then sequence number."""

    var key: String
    var seq: OutboxSeq


@fieldwise_init
struct IndexLaned(Copyable, Movable):
    """A record of a lane: the entries of the index's lane list, in the order
    of lane, then sequence number."""

    var lane: LaneId
    var seq: OutboxSeq


def index_keyed_bound(items: List[IndexKeyed], key: String, seq: OutboxSeq) -> Int:
    """The first position of the key list `items` whose entry is not before
    (`key`, `seq`); the length when every entry is before it. With
    `OutboxSeq.ZERO` it is where the records of `key` start."""
    var lo = 0
    var hi = len(items)
    while lo < hi:
        var mid = (lo + hi) // 2
        ref item = items[mid]
        if item.key < key or (item.key == key and item.seq < seq):
            lo = mid + 1
        else:
            hi = mid
    return lo


def index_laned_bound(items: List[IndexLaned], lane: LaneId, seq: OutboxSeq) -> Int:
    """The first position of the lane list `items` whose entry is not before
    (`lane`, `seq`); the length when every entry is before it. With
    `OutboxSeq.ZERO` it is where the records of `lane` start."""
    var lo = 0
    var hi = len(items)
    while lo < hi:
        var mid = (lo + hi) // 2
        ref item = items[mid]
        if item.lane < lane or (item.lane == lane and item.seq < seq):
            lo = mid + 1
        else:
            hi = mid
    return lo


struct IndexLane(Copyable, Movable):
    """What the index knows of one lane file besides its records, while one of
    its records is in the index or until its writer seals it."""

    var sealed: Optional[UInt64]
    """The file's length, once its writer sealed it: no record is appended to
    it any more."""

    def __init__(out self):
        self.sealed = None
