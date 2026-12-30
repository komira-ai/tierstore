# =============================================================================
# outbox_index_types.mojo: the values the outbox index takes and gives (the
# Rust release's crates/tierstore-outbox-index/src/types.rs).
#
# The record's sequence number is the shared `OutboxSeq` of outbox_seq.mojo.
# `LaneId` is the number of a lane file, `IndexLocation` the span of a record
# in its lane, `IndexKind` and `IndexState` what a record says of its key and
# where it is on its way upstream, `IndexRecord` a committed record as the
# lane writer or replay hands it over, `IndexRecordView` a record as `get`
# shows it, and `IndexLookup` what the outbox says of a key.
#
# `IndexRecordView` is a copied value, not a borrow: Mojo 1.2 cannot return a
# view of a field of a list element without a wildcard origin, so `get` copies
# the key and the other fields out.
#
# Every value writes as the Rust release's `Debug` does (`Seq(3)` is
# `OutboxSeq`'s), except `IndexState`, which writes its `Display` text, the
# one the index's refusals use (`waiting`, `copying`, `kept`, `fenced`).
# =============================================================================

from .outbox_seq import OutboxSeq


struct LaneId(Comparable, Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """The number of a lane file in the outbox directory."""

    var value: UInt64

    def __init__(out self, value: UInt64):
        self.value = value

    def __eq__(self, other: LaneId) -> Bool:
        return self.value == other.value

    def __ne__(self, other: LaneId) -> Bool:
        return self.value != other.value

    def __lt__(self, other: LaneId) -> Bool:
        return self.value < other.value

    def __le__(self, other: LaneId) -> Bool:
        return self.value <= other.value

    def __gt__(self, other: LaneId) -> Bool:
        return self.value > other.value

    def __ge__(self, other: LaneId) -> Bool:
        return self.value >= other.value

    def write_to[W: Writer](self, mut writer: W):
        """`LaneId(<n>)`, as the Rust release's `Debug` writes it."""
        writer.write("LaneId(", self.value, ")")


@fieldwise_init
struct IndexLocation(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """Where a record lies: its lane file, and the span of the whole record in
    it (header, body chunks and trailer), from `offset`, `len` bytes long."""

    var lane: LaneId
    """The lane file."""
    var offset: UInt64
    """The record's first byte in the file."""
    var len: UInt64
    """The record's length in bytes."""

    def __eq__(self, other: IndexLocation) -> Bool:
        return self.lane == other.lane and self.offset == other.offset and self.len == other.len

    def __ne__(self, other: IndexLocation) -> Bool:
        return not (self == other)

    def write_to[W: Writer](self, mut writer: W):
        """`Location { lane: <lane>, offset: <n>, len: <n> }`."""
        writer.write("Location { lane: ", self.lane, ", offset: ", self.offset, ", len: ", self.len, " }")


struct IndexKind(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """What a record says of its key: `PUT` (the key holds this record's
    body) or `DELETE` (the key is gone; in the index, a tombstone)."""

    var _tag: UInt8

    comptime PUT = IndexKind(tag=UInt8(0))
    comptime DELETE = IndexKind(tag=UInt8(1))

    def __init__(out self, *, tag: UInt8):
        self._tag = tag

    def __eq__(self, other: IndexKind) -> Bool:
        return self._tag == other._tag

    def __ne__(self, other: IndexKind) -> Bool:
        return self._tag != other._tag

    def write_to[W: Writer](self, mut writer: W):
        """`Put` or `Delete`."""
        if self._tag == 0:
            writer.write("Put")
        else:
            writer.write("Delete")


struct IndexState(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """Where a record is on its way upstream: `WAITING` (not being copied:
    before its first copy, or between two attempts), `COPYING` (a copy of it
    is in flight, reading its body from its lane), `KEPT` (kept as a conflict
    or a refusal until the operator drops it) or `FENCED` (a HEAD of its key
    showed an object of a higher generation: never copied, never served, and
    kept until the operator drops it)."""

    var _tag: UInt8

    comptime WAITING = IndexState(tag=UInt8(0))
    comptime COPYING = IndexState(tag=UInt8(1))
    comptime KEPT = IndexState(tag=UInt8(2))
    comptime FENCED = IndexState(tag=UInt8(3))

    def __init__(out self, *, tag: UInt8):
        self._tag = tag

    def __eq__(self, other: IndexState) -> Bool:
        return self._tag == other._tag

    def __ne__(self, other: IndexState) -> Bool:
        return self._tag != other._tag

    def write_to[W: Writer](self, mut writer: W):
        """`waiting`, `copying`, `kept` or `fenced`."""
        if self._tag == 0:
            writer.write("waiting")
        elif self._tag == 1:
            writer.write("copying")
        elif self._tag == 2:
            writer.write("kept")
        else:
            writer.write("fenced")


@fieldwise_init
struct IndexRecord(Copyable, Movable):
    """A committed record, as the lane writer or replay hands it to the
    index."""

    var key: String
    """The object's key."""
    var seq: OutboxSeq
    """Its sequence number."""
    var kind: IndexKind
    """Put or delete."""
    var location: IndexLocation
    """Where it lies."""
    var generation: UInt64
    """The generation of the claim it was written under, or 0 for none."""


@fieldwise_init
struct IndexRecordView(Copyable, Movable):
    """A record in the index, as `OutboxIndex.get` shows it: a copy."""

    var key: String
    """The object's key."""
    var seq: OutboxSeq
    """Its sequence number."""
    var kind: IndexKind
    """Put or delete."""
    var location: IndexLocation
    """Where it lies now: in a later lane once compaction moved it."""
    var generation: UInt64
    """The generation of the claim it was written under, or 0 for none."""
    var state: IndexState
    """Its state."""


struct IndexLookup(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """What the outbox says of a key: its newest record that has not passed
    and is not fenced. A live put (`is_live`: the key is served from record
    `seq`, whose body is at `location`), or a tombstone (a delete not yet
    passed: the key is absent, whatever the upstream holds; `location` is the
    zero location and means nothing)."""

    var is_live: Bool
    var seq: OutboxSeq
    var location: IndexLocation

    def __init__(out self, *, is_live: Bool, seq: OutboxSeq, location: IndexLocation):
        self.is_live = is_live
        self.seq = seq
        self.location = location

    @staticmethod
    def live(seq: OutboxSeq, location: IndexLocation) -> IndexLookup:
        """A put not yet passed, at `location`."""
        return IndexLookup(is_live=True, seq=seq, location=location)

    @staticmethod
    def tombstone(seq: OutboxSeq) -> IndexLookup:
        """A delete not yet passed."""
        return IndexLookup(is_live=False, seq=seq, location=IndexLocation(LaneId(UInt64(0)), UInt64(0), UInt64(0)))

    def __eq__(self, other: IndexLookup) -> Bool:
        if self.is_live != other.is_live or self.seq != other.seq:
            return False
        return not self.is_live or self.location == other.location

    def __ne__(self, other: IndexLookup) -> Bool:
        return not (self == other)

    def write_to[W: Writer](self, mut writer: W):
        """`Live { seq: <seq>, location: <location> }` or
        `Tombstone { seq: <seq> }`."""
        if self.is_live:
            writer.write("Live { seq: ", self.seq, ", location: ", self.location, " }")
        else:
            writer.write("Tombstone { seq: ", self.seq, " }")


@fieldwise_init
struct IndexPlaced(Copyable, Movable):
    """A record and a location: where a lane being compacted holds a record
    (`IndexCompaction.records`), or where the record was written forward
    (`OutboxIndex.finish_compaction`)."""

    var seq: OutboxSeq
    var location: IndexLocation


@fieldwise_init
struct IndexListed(Copyable, Movable):
    """A key of a listing and its newest record that is not fenced."""

    var key: String
    var lookup: IndexLookup
