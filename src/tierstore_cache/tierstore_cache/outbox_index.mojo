# =============================================================================
# outbox_index.mojo: `OutboxIndex`, the write-behind outbox's records that have
# not passed (the Rust release's crates/tierstore-outbox-index/src/index.rs,
# lib.rs and lanes.rs; docs/design/ack-levels.md, sections 6.3 and 7.3).
#
# The outbox is a directory of append-only lane files, each holding records (a
# put's body, or a delete) one after another. The index holds no file and
# reads no clock: it is told where each record lies in its lane
# (`IndexLocation`) and what happens to it, and answers what the node needs
# from memory:
#
#   - Reads and listings: `lookup` gives a key's newest record that is not
#     fenced, a live put or a tombstone; `range_next` walks the keys under a
#     prefix in key order, one key at a time, so a listing can merge them into
#     the upstream's pages; `records_under` counts the records not passed
#     under a prefix, fenced ones too.
#   - Tombstones: a delete record stays in the index, and a key's lookup
#     answers a tombstone, until the delete itself passes.
#   - The bound: `insert`, the path of a new write-behind put or delete,
#     refuses a record once the index holds `max_records`; `restore`, the path
#     of replay at start, takes every record the lane files hold, so an
#     acknowledged record is never left out because the bound was lowered.
#   - A record's state: waiting for its copy, being copied, or kept as a
#     conflict or refusal; a record leaves the index when it passes
#     (`pass_record`), the records of one key oldest first. Each record
#     carries the generation of the claim it was written under (0 for none).
#   - The fence: a record whose key a HEAD showed an object of a higher
#     generation for is fenced (`fence`). It is never served, so a lookup or a
#     listing skips it and falls back to the key's older record that is not
#     fenced, or to none; it does not hold back the records of its key behind
#     it; it counts as kept for compaction; and it stays until the operator
#     drops it, which passes it.
#   - Freeing: a lane file is freed once the lane is sealed (its writer moved
#     on to the next file) and every record in it has passed or is void;
#     `pass_record` and `seal` name the lane when that happens, and the caller
#     deletes its file.
#   - Compaction: a sealed lane whose live records are only kept or fenced
#     ones, or only a few (`COMPACT_LIVE_DIVISOR`), is compacted:
#     `plan_compaction` names it and its records, the caller writes them
#     forward into a current lane, byte for byte, so each keeps its sequence
#     number, and `finish_compaction` moves them and frees the old lane.
#
# One owner drives the index (no thread, no lock). The Rust maps are flat
# sorted lists (outbox_index_lanes.mojo), one entry per record, and the Rust
# `range` iterator is `range_next`, which takes the key the walk is after and
# gives the next one. The lists are reserved for `max_records` records at start
# and grow only when `restore` takes records past it, as many as replay found;
# a lane is in the index only while one of its records is (the lane being
# compacted, until its compaction ends).
#
# A refused change raises an `OutboxIndexError` (outbox_index_error.mojo) and leaves
# the index as it was.
# =============================================================================

from .outbox_index_error import OutboxIndexError
from .outbox_index_lanes import (
    IndexKeyed,
    IndexLane,
    IndexLaned,
    IndexSeqs,
    index_keyed_bound,
    index_laned_bound,
    index_lower_bound,
)
from .outbox_index_types import (
    IndexKind,
    IndexListed,
    IndexLocation,
    IndexLookup,
    IndexPlaced,
    IndexRecord,
    IndexRecordView,
    IndexState,
    LaneId,
)
from .outbox_seq import OutboxSeq

comptime COMPACT_LIVE_DIVISOR: UInt64 = 16
"""A sealed lane is compacted when its live records take at most one part in
this many of its file: compaction writes at most a sixteenth of a lane file
forward to free all of it."""


def _saturating_add(a: UInt64, b: UInt64) -> UInt64:
    if a > UInt64.MAX - b:
        return UInt64.MAX
    return a + b


def _saturating_mul(a: UInt64, b: UInt64) -> UInt64:
    if a != 0 and a > UInt64.MAX // b:
        return UInt64.MAX
    return a * b


struct _Live(Copyable, Movable):
    """What `_wants_compaction` reads of a sealed lane's live records."""

    var records: Int
    """How many there are."""
    var kept: Int
    """How many of them are kept or fenced."""
    var copying: Bool
    """Whether a copy of one is in flight, reading the lane."""
    var bytes: UInt64
    """Their bytes in the lane."""

    def __init__(out self):
        self.records = 0
        self.kept = 0
        self.copying = False
        self.bytes = 0


def _wants_compaction(file_bytes: UInt64, live: _Live) -> Bool:
    """Whether a sealed lane of `file_bytes` with these live records is
    compacted: none of them is being copied (a copy reads the lane), and they
    are only kept ones, or only a few."""
    if live.copying:
        return False
    return live.kept == live.records or _saturating_mul(live.bytes, COMPACT_LIVE_DIVISOR) <= file_bytes


struct IndexSlot(Copyable, Movable):
    """A record in the index."""

    var key: String
    var kind: IndexKind
    var location: IndexLocation
    var generation: UInt64
    var state: IndexState

    def __init__(out self, var key: String, kind: IndexKind, location: IndexLocation, generation: UInt64):
        self.key = key^
        self.kind = kind
        self.location = location
        self.generation = generation
        self.state = IndexState.WAITING

    def lookup(self, seq: OutboxSeq) -> IndexLookup:
        """What a lookup says of the key when this record is its newest."""
        if self.kind == IndexKind.PUT:
            return IndexLookup.live(seq, self.location)
        return IndexLookup.tombstone(seq)


@fieldwise_init
struct IndexCompaction(Copyable, Movable):
    """A lane to compact, and its live records, in sequence order, as
    `OutboxIndex.plan_compaction` names them: the caller writes each record's
    bytes forward into a current lane and hands the new locations to
    `OutboxIndex.finish_compaction`."""

    var lane: LaneId
    """The lane being compacted."""
    var records: List[IndexPlaced]
    """Its live records and where each lies in it."""


struct OutboxIndex(Movable, Sized):
    """The outbox's records that have not passed: by sequence number, by key
    in key order, and by lane.

    A record enters by `insert` (a new put or delete) or `restore` (replay)
    and leaves when it passes (`pass_record`). Every change that the index
    refuses leaves it as it was.
    """

    var _max_records: Int
    var _seqs: IndexSeqs
    """The sequence numbers of the records; `_slots[i]` is the record of
    `_seqs.items[i]`."""
    var _slots: List[IndexSlot]
    var _by_key: List[IndexKeyed]
    """One entry per record, in the order of key, then sequence number: the
    records of a key are one run of it."""
    var _by_lane: List[IndexLaned]
    """One entry per record, in the order of lane, then sequence number: the
    records of a lane are one run of it."""
    var _lane_ids: List[LaneId]
    """The lanes the index knows of, ascending; `_lanes[i]` is `_lane_ids[i]`."""
    var _lanes: List[IndexLane]
    var _compacting: Optional[LaneId]

    def __init__(out self, max_records: Int):
        """An empty index that takes at most `max_records` new records
        (`[local_cache.outbox] max_records`), with room reserved for them in
        every list."""
        var room = max(max_records, 0)
        self._max_records = max_records
        self._seqs = IndexSeqs(capacity=room)
        self._slots = List[IndexSlot](capacity=room)
        self._by_key = List[IndexKeyed](capacity=room)
        self._by_lane = List[IndexLaned](capacity=room)
        # One more than the records: the lane being compacted stays known
        # after its last record moved out.
        self._lane_ids = List[LaneId](capacity=room + 1)
        self._lanes = List[IndexLane](capacity=room + 1)
        self._compacting = None

    def max_records(self) -> Int:
        """The bound on new records."""
        return self._max_records

    def capacity(self) -> Int:
        """How many records the index holds before one of its lists must grow:
        at least `max_records` at start, and more only after `restore` took
        records past it."""
        return min(
            min(self._seqs.items.capacity(), self._slots.capacity()),
            min(self._by_key.capacity(), self._by_lane.capacity()),
        )

    def __len__(self) -> Int:
        """The records in the index: puts and tombstones, kept ones
        included."""
        return self._seqs.count()

    def is_empty(self) -> Bool:
        """Whether every record has passed."""
        return self._seqs.is_empty()

    def insert(mut self, var record: IndexRecord) raises OutboxIndexError:
        """Takes a record just committed to its lane, waiting for its copy.
        Raises `OutboxIndexError.full` while the index holds `max_records` or more,
        so a new put past the bound is never in the outbox;
        `OutboxIndexError.duplicate_seq` for a sequence number the index holds; and
        `OutboxIndexError.lane_sealed` for a lane its writer sealed."""
        if len(self) >= self._max_records:
            raise OutboxIndexError.full(self._max_records)
        self._add(record^)

    def restore(mut self, var record: IndexRecord) raises OutboxIndexError:
        """Takes a record found by replay at start, waiting for its copy,
        whatever the index holds: what the lane files hold was acknowledged,
        and is indexed even past a `max_records` lowered since it was written
        (`insert` takes nothing new until the index is below it again).
        Refused as `insert` is, but never for the bound. A sequence number
        found twice (a compaction cut short by a crash leaves a record in its
        old lane and its new one) is `OutboxIndexError.duplicate_seq`: the first
        copy found is indexed, and the second is dead bytes of its lane."""
        self._add(record^)

    def _find_lane(self, lane: LaneId) -> Int:
        """The position of `lane`, or -1 when the index does not know it."""
        var at = index_lower_bound(self._lane_ids, lane)
        if at < len(self._lane_ids) and self._lane_ids[at] == lane:
            return at
        return -1

    def _lane_at(mut self, lane: LaneId) -> Int:
        """The position of `lane`, which the index starts to know when it did
        not."""
        var at = index_lower_bound(self._lane_ids, lane)
        if at < len(self._lane_ids) and self._lane_ids[at] == lane:
            return at
        self._lane_ids.insert(at, lane)
        self._lanes.insert(at, IndexLane())
        return at

    def _key_start(self, key: String) -> Int:
        """Where the records of `key` start in `_by_key`, or would."""
        return index_keyed_bound(self._by_key, key, OutboxSeq.ZERO)

    def _key_end(self, key: String, start: Int) -> Int:
        """Where the run of the records of `key`, which starts at `start`,
        ends."""
        var at = start
        while at < len(self._by_key) and self._by_key[at].key == key:
            at += 1
        return at

    def _lane_start(self, lane: LaneId) -> Int:
        """Where the records of `lane` start in `_by_lane`, or would."""
        return index_laned_bound(self._by_lane, lane, OutboxSeq.ZERO)

    def _lane_end(self, lane: LaneId, start: Int) -> Int:
        """Where the run of the records of `lane`, which starts at `start`,
        ends."""
        var at = start
        while at < len(self._by_lane) and self._by_lane[at].lane == lane:
            at += 1
        return at

    def _add(mut self, var record: IndexRecord) raises OutboxIndexError:
        if self._seqs.find(record.seq) >= 0:
            raise OutboxIndexError.duplicate_seq(record.seq)
        var lane_at = self._lane_at(record.location.lane)
        if self._lanes[lane_at].sealed:
            raise OutboxIndexError.lane_sealed(record.location.lane)
        self._by_lane.insert(
            index_laned_bound(self._by_lane, record.location.lane, record.seq),
            IndexLaned(record.location.lane, record.seq),
        )
        self._by_key.insert(
            index_keyed_bound(self._by_key, record.key, record.seq), IndexKeyed(record.key.copy(), record.seq)
        )
        var at = index_lower_bound(self._seqs.items, record.seq)
        self._seqs.items.insert(at, record.seq)
        self._slots.insert(at, IndexSlot(record.key.copy(), record.kind, record.location, record.generation))

    def _newest(self, start: Int, end: Int) -> Optional[IndexLookup]:
        """The newest record of the run `start` to `end` of `_by_key`, one
        key's, that is not fenced: a fenced record is never served, so a key
        reads as its newest record before it, or as none."""
        var i = end - 1
        while i >= start:
            var seq = self._by_key[i].seq
            var slot_at = self._seqs.find(seq)
            if self._slots[slot_at].state != IndexState.FENCED:
                return self._slots[slot_at].lookup(seq)
            i -= 1
        return None

    def lookup(self, key: String) -> Optional[IndexLookup]:
        """The newest record of `key` that has not passed and is not fenced,
        or none when the outbox holds nothing of it to serve (the read goes on
        to the cache and the upstream). A key whose newest record is fenced
        reads as its newest record before it that is not, and a key whose
        records are all fenced as none."""
        var start = self._key_start(key)
        if start >= len(self._by_key) or self._by_key[start].key != key:
            return None
        return self._newest(start, self._key_end(key, start))

    def range_next(self, prefix: String, after: Optional[String]) -> Optional[IndexListed]:
        """The first key under `prefix` after `after` (the keys of the walk in
        key order: pass none for the first, then the key the last call gave),
        with its newest record that is not fenced: what a listing on this node
        merges into the upstream's pages, adding the live keys and taking out
        the tombstoned ones. A key whose records are all fenced is skipped.
        An `after` before `prefix` starts at the prefix. None when no key is
        left under `prefix`."""
        var at: Int
        if after and after.value() >= prefix:
            at = self._key_end(after.value(), self._key_start(after.value()))
        else:
            at = self._key_start(prefix)
        while at < len(self._by_key) and self._by_key[at].key.startswith(prefix):
            var end = self._key_end(self._by_key[at].key, at)
            var found = self._newest(at, end)
            if found:
                return IndexListed(self._by_key[at].key.copy(), found.value())
            at = end
        return None

    def records_under(self, prefix: String) -> Int:
        """How many records of the keys under `prefix` have not passed: every
        put and delete of each key, not only its newest, kept and fenced ones
        included. What a node that writes behind says of a claimable prefix:
        the records it still has to copy there. It walks the records under
        `prefix`, and keeps no count of its own."""
        var at = self._key_start(prefix)
        var total = 0
        while at < len(self._by_key) and self._by_key[at].key.startswith(prefix):
            total += 1
            at += 1
        return total

    def get(self, seq: OutboxSeq) -> Optional[IndexRecordView]:
        """A copy of the record `seq`, if it has not passed."""
        var at = self._seqs.find(seq)
        if at < 0:
            return None
        ref slot = self._slots[at]
        return IndexRecordView(slot.key.copy(), seq, slot.kind, slot.location, slot.generation, slot.state)

    def start_copy(mut self, seq: OutboxSeq) raises OutboxIndexError -> IndexLocation:
        """A copy of `seq` starts: it is copying and its lane is not compacted
        until the copy ends. Returns where to read it. Raises
        `OutboxIndexError.wrong_state` unless it is waiting."""
        return self._change(seq, IndexState.WAITING, IndexState.COPYING)

    def fail_copy(mut self, seq: OutboxSeq) raises OutboxIndexError:
        """A copy of `seq` failed for a reason that can pass and will be tried
        again: it is waiting. Raises `OutboxIndexError.wrong_state` unless it is
        copying."""
        _ = self._change(seq, IndexState.COPYING, IndexState.WAITING)

    def keep(mut self, seq: OutboxSeq) raises OutboxIndexError:
        """A copy of `seq` was refused for good, or found other bytes
        upstream: it is kept until the operator drops it, which passes it.
        Raises `OutboxIndexError.wrong_state` unless it is copying."""
        _ = self._change(seq, IndexState.COPYING, IndexState.KEPT)

    def fence(mut self, seq: OutboxSeq) raises OutboxIndexError:
        """A HEAD of the key of `seq` showed an object written at a higher
        generation than the record's, so its copy was not sent: it is fenced
        until the operator drops it, which passes it. It is no longer served,
        and no longer holds back the records of its key behind it. Raises
        `OutboxIndexError.wrong_state`, with `wanted` waiting, unless it is waiting
        or copying."""
        var at = self._seqs.find(seq)
        if at < 0:
            raise OutboxIndexError.unknown_seq(seq)
        var state = self._slots[at].state
        if state == IndexState.WAITING or state == IndexState.COPYING:
            self._slots[at].state = IndexState.FENCED
            return
        raise OutboxIndexError.wrong_state(seq, state, IndexState.WAITING)

    def _change(mut self, seq: OutboxSeq, wanted: IndexState, to: IndexState) raises OutboxIndexError -> IndexLocation:
        var at = self._seqs.find(seq)
        if at < 0:
            raise OutboxIndexError.unknown_seq(seq)
        if self._slots[at].state != wanted:
            raise OutboxIndexError.wrong_state(seq, self._slots[at].state, wanted)
        self._slots[at].state = to
        return self._slots[at].location

    def pass_record(mut self, seq: OutboxSeq) raises OutboxIndexError -> Optional[LaneId]:
        """`seq` passed (its copy was created or found the same, a delete
        cancelled it, its upstream delete was acknowledged, or the operator
        dropped it, a fenced record included), in any state: it leaves the
        index, and a tombstone with it. Returns its lane when that frees the
        lane: sealed, and holding no other live record, so the caller deletes
        the lane's file. A lane being compacted is freed by
        `finish_compaction` instead, since the compaction reads it.

        Raises `OutboxIndexError.out_of_key_order` while an older record of the same
        key that is not fenced has not passed: one key's records land upstream
        in sequence order, and a key's lookup must never fall back to an older
        record. A fenced older record does not hold it: it is never copied, so
        the records of its key behind it would wait for it for ever."""
        var at = self._seqs.find(seq)
        if at < 0:
            raise OutboxIndexError.unknown_seq(seq)
        var key = self._slots[at].key.copy()
        # The records of the key before `seq` come first in its run, and the
        # entry of `seq` itself follows them.
        var key_at = self._key_start(key)
        while self._by_key[key_at].seq < seq:
            var older = self._by_key[key_at].seq
            if self._slots[self._seqs.find(older)].state != IndexState.FENCED:
                raise OutboxIndexError.out_of_key_order(seq, key.copy(), older)
            key_at += 1
        _ = self._seqs.items.pop(at)
        var slot = self._slots.pop(at)
        _ = self._by_key.pop(key_at)
        return self._unlink(seq, slot.location.lane)

    def _is_compacting(self, lane: LaneId) -> Bool:
        return Bool(self._compacting) and self._compacting.value() == lane

    def _unlink(mut self, seq: OutboxSeq, lane: LaneId) -> Optional[LaneId]:
        """Takes a removed record out of its lane; returns its lane if that
        frees it."""
        _ = self._by_lane.pop(index_laned_bound(self._by_lane, lane, seq))
        var lane_at = self._find_lane(lane)
        if not self._lane_holds(lane) and not self._is_compacting(lane):
            var sealed = Bool(self._lanes[lane_at].sealed)
            _ = self._lane_ids.pop(lane_at)
            _ = self._lanes.pop(lane_at)
            if sealed:
                return lane
        return None

    def _lane_holds(self, lane: LaneId) -> Bool:
        """Whether a record of the index lies in `lane`."""
        var at = self._lane_start(lane)
        return at < len(self._by_lane) and self._by_lane[at].lane == lane

    def seal(mut self, lane: LaneId, file_bytes: UInt64) raises OutboxIndexError -> Optional[LaneId]:
        """The lane's writer moved on to its next file: nothing more is
        appended to `lane`, whose file is `file_bytes` long. Returns `lane`
        when that frees it, because no record in it is live (all passed, or
        were void). Raises `OutboxIndexError.lane_sealed` for a lane sealed before
        whose file is still in use."""
        var at = self._find_lane(lane)
        if at < 0:
            return lane
        if self._lanes[at].sealed:
            raise OutboxIndexError.lane_sealed(lane)
        self._lanes[at].sealed = file_bytes
        return None

    def plan_compaction(mut self) -> Optional[IndexCompaction]:
        """The next lane to compact, oldest first, when none is being
        compacted: a sealed lane whose live records are only kept or fenced
        ones or take at most a `COMPACT_LIVE_DIVISOR`th of its file, and none
        of which is being copied. From now until `finish_compaction`, the lane
        is not freed, even if every record in it passes, so its file can be
        read."""
        if self._compacting:
            return None
        for lane_at in range(len(self._lanes)):
            if not self._lanes[lane_at].sealed:
                continue
            var lane = self._lane_ids[lane_at]
            var start = self._lane_start(lane)
            var end = self._lane_end(lane, start)
            if not _wants_compaction(self._lanes[lane_at].sealed.value(), self._live(start, end)):
                continue
            var records = List[IndexPlaced]()
            for i in range(start, end):
                var seq = self._by_lane[i].seq
                records.append(IndexPlaced(seq, self._slots[self._seqs.find(seq)].location))
            self._compacting = lane
            return IndexCompaction(lane, records^)
        return None

    def _live(self, start: Int, end: Int) -> _Live:
        """What `_wants_compaction` reads of the run `start` to `end` of
        `_by_lane`, one lane's."""
        var live = _Live()
        for i in range(start, end):
            ref slot = self._slots[self._seqs.find(self._by_lane[i].seq)]
            live.records += 1
            if slot.state == IndexState.KEPT or slot.state == IndexState.FENCED:
                live.kept += 1
            if slot.state == IndexState.COPYING:
                live.copying = True
            live.bytes = _saturating_add(live.bytes, slot.location.len)
        return live^

    def finish_compaction(mut self, moves: List[IndexPlaced]) raises OutboxIndexError -> Optional[LaneId]:
        """The compaction planned by `plan_compaction` ends: each record of
        `moves` was written forward, byte for byte (so with its own sequence
        number), to the location given. A record that has since passed, or
        whose copy started meanwhile (a copy reads the old lane), stays where
        it was and its new bytes are dead. Returns the compacted lane when it
        is freed: no live record is left in it. Raises, with nothing moved,
        `OutboxIndexError.no_compaction` when none was planned, and
        `OutboxIndexError.move_into_compacted_lane` for a move into the compacted
        lane itself."""
        if not self._compacting:
            raise OutboxIndexError.no_compaction()
        var lane = self._compacting.value()
        for i in range(len(moves)):
            if moves[i].location.lane == lane:
                raise OutboxIndexError.move_into_compacted_lane(moves[i].seq, lane)
        for i in range(len(moves)):
            self._relocate(moves[i].seq, lane, moves[i].location)
        self._compacting = None
        var lane_at = self._find_lane(lane)
        if lane_at >= 0 and not self._lane_holds(lane):
            _ = self._lane_ids.pop(lane_at)
            _ = self._lanes.pop(lane_at)
            return lane
        return None

    def _relocate(mut self, seq: OutboxSeq, from_lane: LaneId, to: IndexLocation):
        var at = self._seqs.find(seq)
        if at < 0:
            return
        if self._slots[at].location.lane != from_lane or self._slots[at].state == IndexState.COPYING:
            return
        self._slots[at].location = to
        # The compacted lane stays in the index until its compaction ends.
        _ = self._by_lane.pop(index_laned_bound(self._by_lane, from_lane, seq))
        _ = self._lane_at(to.lane)
        self._by_lane.insert(index_laned_bound(self._by_lane, to.lane, seq), IndexLaned(to.lane, seq))
