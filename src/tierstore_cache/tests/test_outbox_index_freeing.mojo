# =============================================================================
# test_outbox_index_freeing.mojo: when a lane file of the outbox is freed and
# when it is compacted.
#
# It ports these tests of
# crates/tierstore-outbox-index/tests/index.rs:
#   a_lane_file_is_freed_when_its_records_pass_and_compacted_when_few_remain
#   a_lane_is_freed_only_once_sealed_and_a_sealed_lane_takes_no_record
#   a_sealed_lane_is_compacted_only_when_its_live_records_are_few_or_all_kept
#   a_lane_with_a_copy_in_flight_is_not_compacted
#   one_lane_is_compacted_at_a_time_and_is_not_freed_before_its_compaction_ends
#   a_record_that_passed_or_started_copying_during_compaction_stays_where_it_was
#   a_compaction_not_planned_or_moving_into_its_own_lane_is_refused_and_moves_nothing
# and adds two tests: the live bytes of a lane, and their share of its file,
# stop at the largest count instead of wrapping around, and a plan names the
# records of its lane in sequence order whatever the order they were indexed in.
# =============================================================================

from std.testing import assert_equal, assert_true

from tierstore_cache.outbox_index import COMPACT_LIVE_DIVISOR
from tierstore_cache.outbox_index_error import OutboxIndexError
from tierstore_cache.outbox_index_testing import (
    absent,
    add_move,
    at,
    delete,
    finish_of,
    insert_of,
    keep_of,
    lookup_of,
    new_index,
    ok,
    ok_at,
    ok_lane,
    ok_none,
    pass_of,
    restore_of,
    placed,
    plan_lane_of,
    plan_of,
    plan_text,
    put,
    seal_of,
    start_copy_of,
    fail_copy_of,
    live,
    location_of,
    view_of,
    view_text,
    err,
)
from tierstore_cache.outbox_index_types import IndexKind, IndexPlaced, IndexState, LaneId
from tierstore_cache.outbox_seq import OutboxSeq


def test_a_lane_file_is_freed_when_its_records_pass_and_compacted_when_few_remain() raises:
    """Lane 1, sealed, is freed by the pass of the last of its three records;
    lane 2 is left holding one kept record, so it is planned, the record is
    moved into lane 3 (the current lane) keeping its sequence number, lane 2
    is freed by the end of the compaction, lane 3 is not freed by the passes of
    its records until its writer seals it.
    Catches: a lane freed before its last record passes or never freed, a lane
    freed while open, a compaction that loses the record's number or state, a
    freed lane that is planned again."""
    var ix = new_index()
    # Lane 1: three puts, then sealed. It is freed by the pass of the last of them.
    assert_equal(insert_of(ix, put("k/a", 1, at(1, 0, 100))), ok())
    assert_equal(insert_of(ix, put("k/b", 2, at(1, 100, 100))), ok())
    assert_equal(insert_of(ix, put("k/c", 3, at(1, 200, 100))), ok())
    assert_equal(seal_of(ix, 1, 300), ok_none())
    assert_equal(pass_of(ix, 1), ok_none())
    assert_equal(pass_of(ix, 2), ok_none())
    assert_equal(pass_of(ix, 3), ok_lane(1))
    assert_true(ix.is_empty())

    # Lane 2: a put whose copy found other bytes (kept), and one that passes. The lane is left
    # holding one kept record, so it is compacted: the record is written forward into lane 3, the
    # current lane, and keeps its sequence number.
    assert_equal(insert_of(ix, put("k/d", 4, at(2, 0, 4000))), ok())
    assert_equal(insert_of(ix, put("k/e", 5, at(2, 4000, 4000))), ok())
    assert_equal(seal_of(ix, 2, 8000), ok_none())
    assert_equal(insert_of(ix, put("k/f", 6, at(3, 0, 100))), ok())
    assert_equal(start_copy_of(ix, 4), ok_at(at(2, 0, 4000)))
    assert_equal(keep_of(ix, 4), ok())
    assert_equal(pass_of(ix, 5), ok_none())

    assert_equal(plan_of(ix), plan_text(2, placed(4, at(2, 0, 4000))))
    var moves = List[IndexPlaced]()
    add_move(moves, 4, at(3, 100, 4000))
    assert_equal(finish_of(ix, moves), ok_lane(2))
    assert_equal(view_of(ix, 4), view_text("k/d", 4, IndexKind.PUT, at(3, 100, 4000), 0, IndexState.KEPT))
    assert_equal(lookup_of(ix, "k/d"), live(4, at(3, 100, 4000)))
    assert_equal(plan_of(ix), absent())

    # The operator drops the kept record and lane 3's other record passes: lane 3, still open, is
    # not freed until its writer seals it.
    assert_equal(pass_of(ix, 4), ok_none())
    assert_equal(pass_of(ix, 6), ok_none())
    assert_equal(seal_of(ix, 3, 4100), ok_lane(3))
    assert_true(ix.is_empty())


def test_a_lane_is_freed_only_once_sealed_and_a_sealed_lane_takes_no_record() raises:
    """The passes of every record of an open lane free nothing; its seal frees
    it at once, as the seal of a lane that holds nothing; a second seal of a
    sealed lane and an insert or a restore into it are refused with
    `LaneSealed` and leave the index as it was.
    Catches: an open lane freed under its writer, a seal that leaves an empty
    lane, a sealed lane that still takes a record, a refusal that changes the
    index."""
    var ix = new_index()
    assert_equal(insert_of(ix, put("a", 1, at(1, 0, 10))), ok())
    assert_equal(insert_of(ix, put("b", 2, at(1, 10, 10))), ok())
    # Every record of an open lane passes: nothing is freed, since the writer still appends to it.
    assert_equal(pass_of(ix, 1), ok_none())
    assert_equal(pass_of(ix, 2), ok_none())
    # Its seal frees it at once, as it does a lane whose records were all void.
    assert_equal(seal_of(ix, 1, 20), ok_lane(1))
    assert_equal(seal_of(ix, 9, 64), ok_lane(9))

    assert_equal(insert_of(ix, put("c", 3, at(2, 0, 10))), ok())
    assert_equal(seal_of(ix, 2, 10), ok_none())
    assert_equal(seal_of(ix, 2, 10), err(OutboxIndexError.lane_sealed(LaneId(UInt64(2)))))
    assert_equal(insert_of(ix, put("d", 4, at(2, 10, 10))), err(OutboxIndexError.lane_sealed(LaneId(UInt64(2)))))
    assert_equal(restore_of(ix, put("d", 4, at(2, 10, 10))), err(OutboxIndexError.lane_sealed(LaneId(UInt64(2)))))
    assert_equal(len(ix), 1)
    assert_equal(lookup_of(ix, "d"), absent())
    assert_equal(pass_of(ix, 3), ok_lane(2))


def test_a_sealed_lane_is_compacted_only_when_its_live_records_are_few_or_all_kept() raises:
    """A lane whose one live record takes exactly a sixteenth of its file is
    planned; one byte more is not, while a lane whose records are all kept is
    planned whatever their share, and not while one of them is copying; an open
    lane is never planned, however little of it is live.
    Catches: a share compared with `<` instead of `<=` or off by one, a lane
    of kept records left uncompacted, a lane with a copy in flight planned, an
    open lane planned."""
    var file = UInt64(1600)
    var few = file // COMPACT_LIVE_DIVISOR
    # Live bytes at the share: compacted.
    var ix = new_index()
    assert_equal(insert_of(ix, put("a", 1, at(1, 0, few))), ok())
    assert_equal(seal_of(ix, 1, file), ok_none())
    assert_equal(plan_lane_of(ix), "LaneId(1)")

    # One byte more, none kept: not compacted, the copier frees it soon enough.
    ix = new_index()
    assert_equal(insert_of(ix, put("a", 1, at(1, 0, few + 1))), ok())
    assert_equal(seal_of(ix, 1, file), ok_none())
    assert_equal(plan_lane_of(ix), absent())
    # Lane 2 is all of it live, but all of it kept: compacted, whatever its share of the file.
    assert_equal(insert_of(ix, put("b", 2, at(2, 0, few))), ok())
    assert_equal(seal_of(ix, 2, few), ok_none())
    assert_equal(start_copy_of(ix, 2), ok_at(at(2, 0, few)))
    assert_equal(plan_lane_of(ix), absent())
    assert_equal(keep_of(ix, 2), ok())
    assert_equal(plan_lane_of(ix), "LaneId(2)")

    # An open lane is never compacted, however little of it is live.
    ix = new_index()
    assert_equal(insert_of(ix, put("a", 1, at(1, 0, 1))), ok())
    assert_equal(plan_lane_of(ix), absent())


def test_a_lane_with_a_copy_in_flight_is_not_compacted() raises:
    """A sealed lane with a few small live records is not planned while a copy
    of one of them reads it, and is planned, naming both records in sequence
    order, once the copy failed.
    Catches: a plan that moves a record a copy is reading, a plan that omits
    a live record."""
    var ix = new_index()
    assert_equal(insert_of(ix, put("a", 1, at(1, 0, 10))), ok())
    assert_equal(insert_of(ix, put("b", 2, at(1, 10, 10))), ok())
    assert_equal(seal_of(ix, 1, 1600), ok_none())
    assert_equal(start_copy_of(ix, 1), ok_at(at(1, 0, 10)))
    assert_equal(plan_of(ix), absent())
    assert_equal(fail_copy_of(ix, 1), ok())
    assert_equal(plan_of(ix), plan_text(1, placed(1, at(1, 0, 10)) + ";" + placed(2, at(1, 10, 10))))


def test_one_lane_is_compacted_at_a_time_and_is_not_freed_before_its_compaction_ends() raises:
    """While lane 1 is planned no other lane is; the pass of its last record
    does not free it; the end of the compaction frees it, the record that
    passed stays gone, and lane 2 is planned next.
    Catches: two lanes compacted at once, a lane freed under the compaction
    that reads it, a lane freed twice or never freed by the end of its
    compaction, a passed record that comes back."""
    var ix = new_index()
    assert_equal(insert_of(ix, put("a", 1, at(1, 0, 10))), ok())
    assert_equal(seal_of(ix, 1, 1600), ok_none())
    assert_equal(insert_of(ix, put("b", 2, at(2, 0, 10))), ok())
    assert_equal(seal_of(ix, 2, 1600), ok_none())

    assert_equal(plan_lane_of(ix), "LaneId(1)")
    assert_equal(plan_lane_of(ix), absent())
    # Its last record passes while the compaction reads the lane: the file stays.
    assert_equal(pass_of(ix, 1), ok_none())
    # The compaction ends with its write forward of the record dead: the lane is freed now.
    var moves = List[IndexPlaced]()
    add_move(moves, 1, at(3, 0, 10))
    assert_equal(finish_of(ix, moves), ok_lane(1))
    assert_equal(view_of(ix, 1), absent())
    assert_equal(plan_lane_of(ix), "LaneId(2)")


def test_a_record_that_passed_or_started_copying_during_compaction_stays_where_it_was() raises:
    """Of the moves that end a compaction, a record that passed meanwhile, one
    whose copy started, one of another lane and a second move of a record
    already moved change nothing; the record not copying moves and is looked up
    at its new place; the old lane is not freed while the copy reads it, and is
    freed by that record's pass; the moved record frees its new lane with the
    lane's own record once it is sealed.
    Catches: a move of a record being copied, a move that resurrects a passed
    record, a record moved twice or out of a lane it is not in, an old lane
    freed with a record in it or kept without one."""
    var ix = new_index()
    for n in range(1, 4):
        var s = UInt64(n)
        assert_equal(insert_of(ix, put(String("k/", n), s, at(1, s * 10, 10))), ok())
    assert_equal(seal_of(ix, 1, 1600), ok_none())
    assert_equal(insert_of(ix, put("open", 4, at(3, 0, 10))), ok())
    var plan = ix.plan_compaction()
    assert_true(Bool(plan))
    assert_equal(len(plan.value().records), 3)

    assert_equal(pass_of(ix, 1), ok_none())
    assert_equal(start_copy_of(ix, 2), ok_at(at(1, 20, 10)))
    var moves = List[IndexPlaced]()
    add_move(moves, 1, at(3, 10, 10))
    add_move(moves, 2, at(3, 20, 10))
    add_move(moves, 3, at(3, 30, 10))
    # A record of another lane, and a second move of one already moved: neither moves.
    add_move(moves, 4, at(3, 40, 10))
    add_move(moves, 3, at(3, 50, 10))
    # Lane 1 still holds the record being copied: not freed.
    assert_equal(finish_of(ix, moves), ok_none())
    assert_equal(location_of(ix, 4), String(at(3, 0, 10)))
    assert_equal(view_of(ix, 1), absent())
    assert_equal(location_of(ix, 2), String(at(1, 20, 10)))
    assert_equal(location_of(ix, 3), String(at(3, 30, 10)))
    assert_equal(lookup_of(ix, "k/3"), live(3, at(3, 30, 10)))
    # Its copy lands: lane 1, sealed and compacted no more, is freed by the pass.
    assert_equal(pass_of(ix, 2), ok_lane(1))
    # The moved record lives in lane 3 and frees it with the lane's own record.
    assert_equal(pass_of(ix, 3), ok_none())
    assert_equal(pass_of(ix, 4), ok_none())
    assert_equal(seal_of(ix, 3, 60), ok_lane(3))


def test_a_compaction_not_planned_or_moving_into_its_own_lane_is_refused_and_moves_nothing() raises:
    """Ending a compaction that was not planned raises `NoCompaction`; a move
    into the lane being compacted raises `MoveIntoCompactedLane` naming the
    record and moves none of the others; the compaction stays planned, so a
    second plan is none, and ending it with no move leaves the lane in the
    index and plans it again.
    Catches: an end that moves some records before it refuses, a refusal that
    ends the compaction, a compaction that frees a lane it did not empty."""
    var ix = new_index()
    var none = List[IndexPlaced]()
    assert_equal(finish_of(ix, none), err(OutboxIndexError.no_compaction()))
    assert_equal(insert_of(ix, put("a", 1, at(1, 0, 10))), ok())
    assert_equal(insert_of(ix, put("b", 2, at(1, 10, 10))), ok())
    assert_equal(seal_of(ix, 1, 1600), ok_none())
    assert_equal(plan_lane_of(ix), "LaneId(1)")
    var moves = List[IndexPlaced]()
    add_move(moves, 1, at(2, 0, 10))
    add_move(moves, 2, at(1, 20, 10))
    assert_equal(
        finish_of(ix, moves),
        err(OutboxIndexError.move_into_compacted_lane(OutboxSeq(UInt64(2)), LaneId(UInt64(1)))),
    )
    assert_equal(location_of(ix, 1), String(at(1, 0, 10)))
    assert_equal(location_of(ix, 2), String(at(1, 10, 10)))
    # The compaction is still planned; ended with nothing moved, the lane stays and is planned
    # again.
    assert_equal(plan_lane_of(ix), absent())
    assert_equal(finish_of(ix, none), ok_none())
    assert_equal(plan_lane_of(ix), "LaneId(1)")


def test_the_live_bytes_of_a_lane_saturate_instead_of_wrapping() raises:
    """Two records of the longest length make live bytes that stay at the
    largest count: a lane of that many bytes is planned (its share is the
    whole file), a lane one byte shorter is not, and a lane whose live record is
    empty is planned.
    Catches: live bytes or their share that wrap around and make a full lane
    look nearly empty."""
    var most = UInt64.MAX
    var ix = new_index()
    assert_equal(insert_of(ix, put("a", 1, at(1, 0, most))), ok())
    assert_equal(insert_of(ix, put("b", 2, at(1, 0, most))), ok())
    assert_equal(seal_of(ix, 1, most - 1), ok_none())
    assert_equal(plan_lane_of(ix), absent())
    ix = new_index()
    assert_equal(insert_of(ix, put("a", 1, at(1, 0, most))), ok())
    assert_equal(insert_of(ix, put("b", 2, at(1, 0, most))), ok())
    assert_equal(seal_of(ix, 1, most), ok_none())
    assert_equal(plan_lane_of(ix), "LaneId(1)")
    ix = new_index()
    assert_equal(insert_of(ix, put("a", 1, at(1, 0, 0))), ok())
    assert_equal(seal_of(ix, 1, 0), ok_none())
    assert_equal(plan_lane_of(ix), "LaneId(1)")


def test_a_plan_names_the_records_of_its_lane_in_sequence_order_whatever_the_order_they_came_in() raises:
    """Records indexed with their sequence numbers out of order, a delete among
    them, are named by the plan in ascending sequence order, each with its own
    location.
    Catches: a plan in the order records were inserted in, a delete left out
    of its lane's records."""
    var ix = new_index()
    assert_equal(insert_of(ix, put("b", 3, at(1, 20, 10))), ok())
    assert_equal(insert_of(ix, put("a", 1, at(1, 0, 10))), ok())
    assert_equal(insert_of(ix, delete("a", 2, at(1, 10, 5))), ok())
    assert_equal(seal_of(ix, 1, 1600), ok_none())
    assert_equal(
        plan_of(ix),
        plan_text(1, placed(1, at(1, 0, 10)) + ";" + placed(2, at(1, 10, 5)) + ";" + placed(3, at(1, 20, 10))),
    )


def main() raises:
    test_a_lane_file_is_freed_when_its_records_pass_and_compacted_when_few_remain()
    test_a_lane_is_freed_only_once_sealed_and_a_sealed_lane_takes_no_record()
    test_a_sealed_lane_is_compacted_only_when_its_live_records_are_few_or_all_kept()
    test_a_lane_with_a_copy_in_flight_is_not_compacted()
    test_one_lane_is_compacted_at_a_time_and_is_not_freed_before_its_compaction_ends()
    test_a_record_that_passed_or_started_copying_during_compaction_stays_where_it_was()
    test_a_compaction_not_planned_or_moving_into_its_own_lane_is_refused_and_moves_nothing()
    test_the_live_bytes_of_a_lane_saturate_instead_of_wrapping()
    test_a_plan_names_the_records_of_its_lane_in_sequence_order_whatever_the_order_they_came_in()
    print("test_outbox_index_freeing: PASS")
