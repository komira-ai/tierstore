# =============================================================================
# outbox_index_testing.mojo: records, indexes and answers shown as text, for
# the tests of the outbox index.
#
# Each `..._of` function does one call of the index and shows what the Rust
# release's `Result` or `Option` would hold, as text a test compares: `Ok`,
# `Ok(<value>)`, `Ok(None)`, `Ok(Some(LaneId(<n>)))`, `Err(<text of the
# OutboxIndexError>)`, `None`. The refusals are shown by their text, which carries
# every field of the error.
# =============================================================================

from .outbox_index import IndexCompaction, OutboxIndex
from .outbox_index_error import OutboxIndexError
from .outbox_index_types import (
    IndexKind,
    IndexListed,
    IndexLocation,
    IndexLookup,
    IndexPlaced,
    IndexRecord,
    IndexState,
    LaneId,
)
from .outbox_seq import OutboxSeq


def ok() -> String:
    """`Ok`: what a call that returns nothing shows."""
    return String("Ok")


def ok_none() -> String:
    """`Ok(None)`: what a call that frees no lane shows."""
    return String("Ok(None)")


def absent() -> String:
    """`None`: what a lookup or a `get` that finds nothing shows."""
    return String("None")



def at(lane: UInt64, offset: UInt64, len: UInt64) -> IndexLocation:
    """The span of `len` bytes from `offset` of lane `lane`."""
    return IndexLocation(LaneId(lane), offset, len)


def put(key: String, seq: UInt64, location: IndexLocation) -> IndexRecord:
    """A put of `key`, written under no claim (generation 0)."""
    return IndexRecord(key.copy(), OutboxSeq(seq), IndexKind.PUT, location, UInt64(0))


def put_at(key: String, seq: UInt64, location: IndexLocation, generation: UInt64) -> IndexRecord:
    """A put of `key` written under the claim of `generation`."""
    return IndexRecord(key.copy(), OutboxSeq(seq), IndexKind.PUT, location, generation)


def delete(key: String, seq: UInt64, location: IndexLocation) -> IndexRecord:
    """A delete of `key`."""
    return IndexRecord(key.copy(), OutboxSeq(seq), IndexKind.DELETE, location, UInt64(0))


def new_index() -> OutboxIndex:
    """An index that takes a thousand records."""
    return OutboxIndex(1000)


def err(error: OutboxIndexError) -> String:
    """`error` shown as an `Err`."""
    return String("Err(", error, ")")


def ok_lane(n: UInt64) -> String:
    """`Ok(Some(LaneId(n)))`: what a call that frees lane `n` shows."""
    return String("Ok(Some(LaneId(", n, ")))")


def ok_at(location: IndexLocation) -> String:
    """`Ok(<location>)`."""
    return String("Ok(", location, ")")


def _shown_freed(freed: Optional[LaneId]) -> String:
    if freed:
        return ok_lane(freed.value().value)
    return ok_none()


def insert_of(mut ix: OutboxIndex, var record: IndexRecord) -> String:
    """The answer of `ix.insert(record)`."""
    try:
        ix.insert(record^)
    except e:
        return err(e)
    return ok()


def restore_of(mut ix: OutboxIndex, var record: IndexRecord) -> String:
    """The answer of `ix.restore(record)`."""
    try:
        ix.restore(record^)
    except e:
        return err(e)
    return ok()


def start_copy_of(mut ix: OutboxIndex, seq: UInt64) -> String:
    """The answer of `ix.start_copy`."""
    try:
        return ok_at(ix.start_copy(OutboxSeq(seq)))
    except e:
        return err(e)


def fail_copy_of(mut ix: OutboxIndex, seq: UInt64) -> String:
    """The answer of `ix.fail_copy`."""
    try:
        ix.fail_copy(OutboxSeq(seq))
    except e:
        return err(e)
    return ok()


def keep_of(mut ix: OutboxIndex, seq: UInt64) -> String:
    """The answer of `ix.keep`."""
    try:
        ix.keep(OutboxSeq(seq))
    except e:
        return err(e)
    return ok()


def fence_of(mut ix: OutboxIndex, seq: UInt64) -> String:
    """The answer of `ix.fence`."""
    try:
        ix.fence(OutboxSeq(seq))
    except e:
        return err(e)
    return ok()


def pass_of(mut ix: OutboxIndex, seq: UInt64) -> String:
    """The answer of `ix.pass_record`: `Ok(None)`, `Ok(Some(LaneId(n)))` for
    the lane it frees, or `Err(...)`."""
    try:
        return _shown_freed(ix.pass_record(OutboxSeq(seq)))
    except e:
        return err(e)


def seal_of(mut ix: OutboxIndex, lane: UInt64, file_bytes: UInt64) -> String:
    """The answer of `ix.seal`."""
    try:
        return _shown_freed(ix.seal(LaneId(lane), file_bytes))
    except e:
        return err(e)


def finish_of(mut ix: OutboxIndex, moves: List[IndexPlaced]) -> String:
    """The answer of `ix.finish_compaction(moves)`."""
    try:
        return _shown_freed(ix.finish_compaction(moves))
    except e:
        return err(e)


def add_move(mut moves: List[IndexPlaced], seq: UInt64, location: IndexLocation):
    """Adds to `moves` the write forward of record `seq` to `location`."""
    moves.append(IndexPlaced(OutboxSeq(seq), location))


def lookup_of(ix: OutboxIndex, key: String) -> String:
    """The answer of `ix.lookup(key)`, shown: `None` or the lookup."""
    var found = ix.lookup(key)
    if found:
        return String(found.value())
    return absent()


def live(seq: UInt64, location: IndexLocation) -> String:
    """A live put as `lookup_of` shows it."""
    return String(IndexLookup.live(OutboxSeq(seq), location))


def tombstone(seq: UInt64) -> String:
    """A tombstone as `lookup_of` shows it."""
    return String(IndexLookup.tombstone(OutboxSeq(seq)))


def location_of(ix: OutboxIndex, seq: UInt64) -> String:
    """The location of record `seq`, shown, or `None`."""
    var view = ix.get(OutboxSeq(seq))
    if view:
        return String(view.value().location)
    return absent()


def state_of(ix: OutboxIndex, seq: UInt64) -> String:
    """The state of record `seq`, shown, or `None`."""
    var view = ix.get(OutboxSeq(seq))
    if view:
        return String(view.value().state)
    return absent()


def kind_of(ix: OutboxIndex, seq: UInt64) -> String:
    """The kind of record `seq`, shown, or `None`."""
    var view = ix.get(OutboxSeq(seq))
    if view:
        return String(view.value().kind)
    return absent()


def generation_of(ix: OutboxIndex, seq: UInt64) -> String:
    """The generation of record `seq`, shown, or `None`."""
    var view = ix.get(OutboxSeq(seq))
    if view:
        return String(view.value().generation)
    return absent()


def view_text(
    key: String, seq: UInt64, kind: IndexKind, location: IndexLocation, generation: UInt64, state: IndexState
) -> String:
    """A record as `view_of` shows it."""
    return String(key, "|", seq, "|", kind, "|", location, "|", generation, "|", state)


def view_of(ix: OutboxIndex, seq: UInt64) -> String:
    """Record `seq` as `ix.get` shows it, every field, or `None`."""
    var view = ix.get(OutboxSeq(seq))
    if view:
        ref v = view.value()
        return view_text(v.key, v.seq.value, v.kind, v.location, v.generation, v.state)
    return absent()


def _walk(ix: OutboxIndex, prefix: String, start: Optional[String]) -> List[IndexListed]:
    var out = List[IndexListed]()
    var after = start.copy()
    while True:
        var next = ix.range_next(prefix, after)
        if not next:
            return out^
        after = next.value().key.copy()
        out.append(next.take())


def keys_under(ix: OutboxIndex, prefix: String) -> String:
    """The keys of the listing under `prefix`, joined by commas."""
    return _keys(_walk(ix, prefix, None))


def keys_after(ix: OutboxIndex, prefix: String, after: String) -> String:
    """The keys of the listing under `prefix` after `after`, joined by
    commas."""
    return _keys(_walk(ix, prefix, after))


def _keys(items: List[IndexListed]) -> String:
    var out = String()
    for i in range(len(items)):
        if i > 0:
            out += ","
        out += items[i].key
    return out^


def listing_of(ix: OutboxIndex, prefix: String) -> String:
    """The listing under `prefix`: each key and its lookup, `key=lookup`,
    joined by `;`."""
    var items = _walk(ix, prefix, None)
    var out = String()
    for i in range(len(items)):
        if i > 0:
            out += ";"
        out += String(items[i].key, "=", items[i].lookup)
    return out^


def listed(key: String, lookup: String) -> String:
    """One entry of `listing_of`."""
    return String(key, "=", lookup)


def placed(seq: UInt64, location: IndexLocation) -> String:
    """One record of a plan as `plan_of` shows it."""
    return String(seq, "@", location)


def plan_text(lane: UInt64, records: String) -> String:
    """A plan of `lane` with `records` (`placed` texts joined by `;`) as
    `plan_of` shows it."""
    return String("Compaction { lane: ", lane, ", records: [", records, "] }")


def _plan_shown(plan: Optional[IndexCompaction]) -> String:
    if not plan:
        return absent()
    var records = String()
    for i in range(len(plan.value().records)):
        if i > 0:
            records += ";"
        records += placed(plan.value().records[i].seq.value, plan.value().records[i].location)
    return plan_text(plan.value().lane.value, records)


def plan_of(mut ix: OutboxIndex) -> String:
    """The answer of `ix.plan_compaction()`, shown with its records, or
    `None`."""
    return _plan_shown(ix.plan_compaction())


def plan_lane_of(mut ix: OutboxIndex) -> String:
    """The lane of the answer of `ix.plan_compaction()`, as `LaneId(n)`, or
    `None`."""
    var plan = ix.plan_compaction()
    if plan:
        return String(plan.value().lane)
    return absent()
