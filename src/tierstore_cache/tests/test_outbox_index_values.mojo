# =============================================================================
# test_outbox_index_values.mojo: the values of the outbox index: how lanes,
# locations, kinds, states and lookups compare and write, how each refusal
# compares, and how a key is quoted in the text of a refusal.
#
# The Rust release derives `PartialEq`, `Ord` and `Debug` for these values and
# writes the refusals with `thiserror`; its own tests reach them through
# crates/tierstore-outbox-index/tests/index.rs
# (`every_refusal_names_what_it_refused` is in test_index_records.mojo).
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true

from tierstore_cache.outbox_index_error import OutboxIndexError
from tierstore_cache.outbox_index_types import (
    IndexKind,
    IndexLocation,
    IndexLookup,
    IndexState,
    LaneId,
)
from tierstore_cache.outbox_seq import OutboxSeq


def test_lanes_order_by_number_and_write_as_the_rust_debug_does() raises:
    """Lane ids compare by their number in every operator and write as
    `LaneId(<n>)`.
    Catches: a comparison that is not by number, a Debug text that differs."""
    var one = LaneId(UInt64(1))
    var two = LaneId(UInt64(2))
    assert_true(one < two)
    assert_true(one <= two)
    assert_true(one <= LaneId(UInt64(1)))
    assert_true(two > one)
    assert_true(two >= one)
    assert_true(two >= LaneId(UInt64(2)))
    assert_true(one != two)
    assert_true(one == LaneId(UInt64(1)))
    assert_false(one == two)
    assert_equal(String(two), "LaneId(2)")


def test_locations_kinds_and_states_compare_by_their_parts_and_write_their_names() raises:
    """A location equals another only when lane, offset and length all do;
    the two kinds and four states differ from one another and write `Put`,
    `Delete`, `waiting`, `copying`, `kept`, `fenced`.
    Catches: an equality that ignores a part, a state that equals another, a
    name that differs from the Rust release's Display or Debug."""
    var base = IndexLocation(LaneId(UInt64(1)), UInt64(2), UInt64(3))
    assert_true(base == IndexLocation(LaneId(UInt64(1)), UInt64(2), UInt64(3)))
    assert_true(base != IndexLocation(LaneId(UInt64(9)), UInt64(2), UInt64(3)))
    assert_true(base != IndexLocation(LaneId(UInt64(1)), UInt64(9), UInt64(3)))
    assert_true(base != IndexLocation(LaneId(UInt64(1)), UInt64(2), UInt64(9)))
    assert_equal(String(base), "Location { lane: LaneId(1), offset: 2, len: 3 }")

    assert_true(IndexKind.PUT == IndexKind.PUT)
    assert_true(IndexKind.PUT != IndexKind.DELETE)
    assert_equal(String(IndexKind.PUT), "Put")
    assert_equal(String(IndexKind.DELETE), "Delete")

    assert_true(IndexState.WAITING == IndexState.WAITING)
    assert_true(IndexState.WAITING != IndexState.COPYING)
    assert_true(IndexState.KEPT != IndexState.FENCED)
    assert_equal(String(IndexState.WAITING), "waiting")
    assert_equal(String(IndexState.COPYING), "copying")
    assert_equal(String(IndexState.KEPT), "kept")
    assert_equal(String(IndexState.FENCED), "fenced")


def test_a_lookup_equals_another_of_the_same_kind_record_and_place() raises:
    """A live lookup equals another with the same record and location; it
    differs by record, by location and from a tombstone; two tombstones are
    equal by record alone; both write as the Rust release's Debug.
    Catches: a tombstone compared by a location it has not, a live lookup
    compared without its location, a live lookup equal to a tombstone."""
    var here = IndexLocation(LaneId(UInt64(1)), UInt64(0), UInt64(10))
    var there = IndexLocation(LaneId(UInt64(2)), UInt64(0), UInt64(10))
    var live = IndexLookup.live(OutboxSeq(UInt64(5)), here)
    assert_true(live == IndexLookup.live(OutboxSeq(UInt64(5)), here))
    assert_true(live != IndexLookup.live(OutboxSeq(UInt64(6)), here))
    assert_true(live != IndexLookup.live(OutboxSeq(UInt64(5)), there))
    assert_true(live != IndexLookup.tombstone(OutboxSeq(UInt64(5))))
    assert_true(IndexLookup.tombstone(OutboxSeq(UInt64(5))) != live)
    assert_true(IndexLookup.tombstone(OutboxSeq(UInt64(5))) == IndexLookup.tombstone(OutboxSeq(UInt64(5))))
    assert_true(IndexLookup.tombstone(OutboxSeq(UInt64(5))) != IndexLookup.tombstone(OutboxSeq(UInt64(6))))
    assert_equal(String(live), "Live { seq: Seq(5), location: Location { lane: LaneId(1), offset: 0, len: 10 } }")
    assert_equal(String(IndexLookup.tombstone(OutboxSeq(UInt64(5)))), "Tombstone { seq: Seq(5) }")


def test_a_refusal_equals_another_only_with_the_same_kind_and_fields() raises:
    """Refusals of one kind are equal when their fields are, and differ by any
    field (bound, record, state, wanted state, key, older record, lane) and
    from a refusal of another kind.
    Catches: an equality that ignores a field or the kind."""
    var one = OutboxSeq(UInt64(1))
    var two = OutboxSeq(UInt64(2))
    var lane = LaneId(UInt64(1))
    assert_true(OutboxIndexError.full(2) == OutboxIndexError.full(2))
    assert_true(OutboxIndexError.full(2) != OutboxIndexError.full(3))
    assert_true(OutboxIndexError.duplicate_seq(one) != OutboxIndexError.unknown_seq(one))
    assert_true(OutboxIndexError.duplicate_seq(one) != OutboxIndexError.duplicate_seq(two))
    var base = OutboxIndexError.wrong_state(one, IndexState.KEPT, IndexState.COPYING)
    assert_true(base == OutboxIndexError.wrong_state(one, IndexState.KEPT, IndexState.COPYING))
    assert_true(base != OutboxIndexError.wrong_state(two, IndexState.KEPT, IndexState.COPYING))
    assert_true(base != OutboxIndexError.wrong_state(one, IndexState.FENCED, IndexState.COPYING))
    assert_true(base != OutboxIndexError.wrong_state(one, IndexState.KEPT, IndexState.WAITING))
    var order = OutboxIndexError.out_of_key_order(two, "k", one)
    assert_true(order == OutboxIndexError.out_of_key_order(two, "k", one))
    assert_true(order != OutboxIndexError.out_of_key_order(two, "j", one))
    assert_true(order != OutboxIndexError.out_of_key_order(two, "k", two))
    assert_true(OutboxIndexError.lane_sealed(lane) != OutboxIndexError.lane_sealed(LaneId(UInt64(2))))
    assert_true(OutboxIndexError.no_compaction() == OutboxIndexError.no_compaction())
    assert_true(OutboxIndexError.no_compaction() != OutboxIndexError.lane_sealed(LaneId(UInt64(0))))
    var move = OutboxIndexError.move_into_compacted_lane(one, lane)
    assert_true(move == OutboxIndexError.move_into_compacted_lane(one, lane))
    assert_true(move != OutboxIndexError.move_into_compacted_lane(one, LaneId(UInt64(2))))
    assert_equal(base.kind, OutboxIndexError.WRONG_STATE)


def _order_text(key: String) -> String:
    return String(OutboxIndexError.out_of_key_order(OutboxSeq(UInt64(1)), key.copy(), OutboxSeq(UInt64(0))))


def test_a_key_in_a_refusal_is_quoted_and_escaped_as_the_rust_debug_does() raises:
    """The key of an `OutOfKeyOrder` text is in double quotes; a quote, a
    backslash, a newline, a return, a tab and a NUL are escaped as `\\"`,
    `\\\\`, `\\n`, `\\r`, `\\t` and `\\0`; another control character, and DEL,
    are `\\u{..}` in lower-case hex with no leading zero; text from `é` on is
    left as it is; the empty key is `\"\"`.
    Catches: a key that breaks the quotes of the message, a control character
    written raw, a multi-byte character cut or escaped."""
    var head = "record 1 of key "
    var tail = " cannot pass before the key's older record 0"
    assert_equal(_order_text(""), head + '""' + tail)
    assert_equal(_order_text("a/b"), head + '"a/b"' + tail)
    assert_equal(_order_text('say "hi"'), head + '"say \\"hi\\""' + tail)
    assert_equal(_order_text("a\\b"), head + '"a\\\\b"' + tail)
    assert_equal(_order_text("a\nb\rc\td"), head + '"a\\nb\\rc\\td"' + tail)
    assert_equal(_order_text(String("a", chr(0), "b")), head + '"a\\0b"' + tail)
    assert_equal(_order_text(String("a", chr(1), "b")), head + '"a\\u{1}b"' + tail)
    assert_equal(_order_text(String("a", chr(31), "b")), head + '"a\\u{1f}b"' + tail)
    assert_equal(_order_text(String("a", chr(127), "b")), head + '"a\\u{7f}b"' + tail)
    assert_equal(_order_text("café"), head + '"café"' + tail)
    assert_equal(_order_text("é\né"), head + '"é\\né"' + tail)


def main() raises:
    test_lanes_order_by_number_and_write_as_the_rust_debug_does()
    test_locations_kinds_and_states_compare_by_their_parts_and_write_their_names()
    test_a_lookup_equals_another_of_the_same_kind_record_and_place()
    test_a_refusal_equals_another_only_with_the_same_kind_and_fields()
    test_a_key_in_a_refusal_is_quoted_and_escaped_as_the_rust_debug_does()
    print("test_outbox_index_values: PASS")
