# =============================================================================
# test_outbox_index_fence.mojo: the fence of a record whose key a HEAD showed an
# object of a higher generation for: what it changes in lookups, listings,
# passes, counts and compaction.
#
# It ports these tests of
# crates/tierstore-outbox-index/tests/index.rs:
#   a_waiting_or_copying_record_is_fenced_and_no_other_is
#   a_fenced_record_is_never_served_and_the_key_falls_back_to_an_older_one_or_to_none
#   a_fenced_record_does_not_hold_back_the_records_behind_it_and_can_be_passed
#   the_records_under_a_prefix_count_a_fenced_record_until_it_passes
#   a_sealed_lane_of_fenced_records_is_compacted_as_one_of_kept_records_is
# =============================================================================

from std.testing import assert_equal, assert_true

from tierstore_cache.outbox_index import COMPACT_LIVE_DIVISOR
from tierstore_cache.outbox_index_error import OutboxIndexError
from tierstore_cache.outbox_index_testing import (
    absent,
    add_move,
    at,
    delete,
    err,
    fail_copy_of,
    fence_of,
    finish_of,
    insert_of,
    keep_of,
    keys_after,
    keys_under,
    listed,
    listing_of,
    live,
    location_of,
    lookup_of,
    new_index,
    ok,
    ok_at,
    ok_lane,
    ok_none,
    pass_of,
    placed,
    plan_lane_of,
    plan_of,
    plan_text,
    put,
    seal_of,
    start_copy_of,
    state_of,
    tombstone,
)
from tierstore_cache.outbox_index_types import IndexPlaced, IndexState
from tierstore_cache.outbox_seq import OutboxSeq


def test_a_waiting_or_copying_record_is_fenced_and_no_other_is() raises:
    """A waiting record and a copying one are fenced and `get` shows them
    fenced; a fenced record, a kept one and an unknown one refuse the fence,
    the first two naming the state they are in and `waiting` as the one the
    fence needs, and keep their state; a fenced record is not copied, failed or
    kept, and its location and the other records are as they were.
    Catches: a fence from a kept or fenced state, a refusal that changes the
    state, a fenced record that is copied again, a fence of a record not held."""
    var ix = new_index()
    for n in range(1, 5):
        var s = UInt64(n)
        assert_equal(insert_of(ix, put(String("k/", n), s, at(1, s * 10, 10))), ok())
    assert_equal(fence_of(ix, 1), ok())
    assert_equal(state_of(ix, 1), "fenced")

    assert_equal(start_copy_of(ix, 2), ok_at(at(1, 20, 10)))
    assert_equal(fence_of(ix, 2), ok())
    assert_equal(state_of(ix, 2), "fenced")

    assert_equal(start_copy_of(ix, 3), ok_at(at(1, 30, 10)))
    assert_equal(keep_of(ix, 3), ok())
    assert_equal(
        fence_of(ix, 1),
        err(OutboxIndexError.wrong_state(OutboxSeq(UInt64(1)), IndexState.FENCED, IndexState.WAITING)),
    )
    assert_equal(state_of(ix, 1), "fenced")
    assert_equal(
        fence_of(ix, 2),
        err(OutboxIndexError.wrong_state(OutboxSeq(UInt64(2)), IndexState.FENCED, IndexState.WAITING)),
    )
    assert_equal(state_of(ix, 2), "fenced")
    assert_equal(
        fence_of(ix, 3),
        err(OutboxIndexError.wrong_state(OutboxSeq(UInt64(3)), IndexState.KEPT, IndexState.WAITING)),
    )
    assert_equal(state_of(ix, 3), "kept")
    assert_equal(fence_of(ix, 9), err(OutboxIndexError.unknown_seq(OutboxSeq(UInt64(9)))))

    # A fenced record is not copied, and nothing else about the record changes.
    assert_equal(
        start_copy_of(ix, 1),
        err(OutboxIndexError.wrong_state(OutboxSeq(UInt64(1)), IndexState.FENCED, IndexState.WAITING)),
    )
    var not_copying = err(OutboxIndexError.wrong_state(OutboxSeq(UInt64(1)), IndexState.FENCED, IndexState.COPYING))
    assert_equal(fail_copy_of(ix, 1), not_copying)
    assert_equal(keep_of(ix, 1), not_copying)
    assert_equal(location_of(ix, 1), String(at(1, 10, 10)))
    assert_equal(state_of(ix, 4), "waiting")


def test_a_fenced_record_is_never_served_and_the_key_falls_back_to_an_older_one_or_to_none() raises:
    """A lookup and a listing skip a fenced newest record and answer with the
    key's older record that is not fenced (a put, or a tombstone), or with
    nothing when every record of the key is fenced; a fenced record older
    than the newest, or between, changes nothing; the listing starts after a
    key as it does without fences; fencing the last record of a key drops it
    from the listing.
    Catches: a fenced record served, a fallback that stops at the first
    fenced record, a fenced record that hides the newer record above it, a
    listing that shows a key of fenced records."""
    var ix = new_index()
    assert_equal(insert_of(ix, put("k/a", 1, at(1, 0, 10))), ok())
    assert_equal(insert_of(ix, put("k/a", 2, at(1, 10, 10))), ok())
    assert_equal(insert_of(ix, delete("k/b", 3, at(1, 20, 5))), ok())
    assert_equal(insert_of(ix, put("k/b", 4, at(1, 25, 10))), ok())
    assert_equal(insert_of(ix, put("k/c", 5, at(1, 35, 10))), ok())
    assert_equal(insert_of(ix, put("k/d", 6, at(1, 45, 10))), ok())
    assert_equal(insert_of(ix, put("k/d", 7, at(1, 55, 10))), ok())
    assert_equal(insert_of(ix, put("k/d", 8, at(1, 65, 10))), ok())

    # The newest of k/a is fenced: the key reads as its older put.
    assert_equal(fence_of(ix, 2), ok())
    assert_equal(lookup_of(ix, "k/a"), live(1, at(1, 0, 10)))
    # The newest of k/b is fenced: the key reads as its older delete, a tombstone.
    assert_equal(fence_of(ix, 4), ok())
    assert_equal(lookup_of(ix, "k/b"), tombstone(3))
    # The only record of k/c is fenced: the key reads as none.
    assert_equal(fence_of(ix, 5), ok())
    assert_equal(lookup_of(ix, "k/c"), absent())
    # The records of k/d: the middle one is fenced, and the newest still answers.
    assert_equal(fence_of(ix, 7), ok())
    assert_equal(lookup_of(ix, "k/d"), live(8, at(1, 65, 10)))
    # The newest two are fenced: the oldest answers, past the fenced ones in between.
    assert_equal(fence_of(ix, 8), ok())
    assert_equal(lookup_of(ix, "k/d"), live(6, at(1, 45, 10)))

    assert_equal(
        listing_of(ix, "k/"),
        listed("k/a", live(1, at(1, 0, 10)))
        + ";"
        + listed("k/b", tombstone(3))
        + ";"
        + listed("k/d", live(6, at(1, 45, 10))),
    )
    assert_equal(keys_after(ix, "k/", "k/a"), "k/b,k/d")
    assert_equal(keys_after(ix, "k/", "k/b"), "k/d")
    assert_equal(keys_under(ix, "k/c"), "")
    assert_equal(keys_under(ix, ""), "k/a,k/b,k/d")

    # Every record of k/d fenced: the key is not listed, and reads as none.
    assert_equal(fence_of(ix, 6), ok())
    assert_equal(lookup_of(ix, "k/d"), absent())
    assert_equal(keys_under(ix, "k/"), "k/a,k/b")


def test_a_fenced_record_does_not_hold_back_the_records_behind_it_and_can_be_passed() raises:
    """A newer record passes while the older ones are fenced, and is refused
    while an older one that is not fenced has not passed (naming it); the
    operator's drop passes a fenced record in either order, whichever of its
    key's records are fenced, and a fenced record alone, and each leaves the
    index.
    Catches: a fenced record that holds its key's later records back for ever,
    one that does not hold back a record that is behind a record that is not
    fenced, a fenced record that cannot be dropped."""
    var ix = new_index()
    assert_equal(insert_of(ix, put("k", 1, at(1, 0, 10))), ok())
    assert_equal(insert_of(ix, put("k", 2, at(1, 10, 10))), ok())
    assert_equal(insert_of(ix, put("k", 3, at(1, 20, 10))), ok())
    assert_equal(insert_of(ix, put("k", 4, at(1, 30, 10))), ok())
    assert_equal(fence_of(ix, 1), ok())
    assert_equal(fence_of(ix, 2), ok())
    # Seq 3 is behind only fenced records: it passes. Seq 4 is behind seq 3, which has not.
    assert_equal(
        pass_of(ix, 4),
        err(OutboxIndexError.out_of_key_order(OutboxSeq(UInt64(4)), "k", OutboxSeq(UInt64(3)))),
    )
    assert_equal(pass_of(ix, 3), ok_none())
    assert_equal(pass_of(ix, 4), ok_none())
    assert_equal(lookup_of(ix, "k"), absent())
    # The records left are the two fenced ones, which the operator drops in either order.
    assert_equal(len(ix), 2)
    assert_equal(pass_of(ix, 2), ok_none())
    assert_equal(state_of(ix, 2), absent())
    assert_equal(pass_of(ix, 1), ok_none())
    assert_true(ix.is_empty())
    assert_equal(ix.records_under(""), 0)

    # A fenced record whose key's older record is also fenced, and a fenced record alone.
    assert_equal(insert_of(ix, put("a", 5, at(1, 40, 10))), ok())
    assert_equal(insert_of(ix, put("a", 6, at(1, 50, 10))), ok())
    assert_equal(insert_of(ix, put("b", 7, at(1, 60, 10))), ok())
    assert_equal(fence_of(ix, 5), ok())
    assert_equal(fence_of(ix, 6), ok())
    assert_equal(fence_of(ix, 7), ok())
    assert_equal(pass_of(ix, 7), ok_none())
    assert_equal(pass_of(ix, 6), ok_none())
    assert_equal(pass_of(ix, 5), ok_none())
    assert_true(ix.is_empty())


def test_the_records_under_a_prefix_count_a_fenced_record_until_it_passes() raises:
    """The count under `t/p/` includes the fenced records, a key whose only
    record is fenced among them though a lookup of it finds nothing, until
    each passes; `t/q/a` is counted under `t/` only.
    Catches: a count that leaves out a fenced record, or keeps one after its
    pass."""
    var ix = new_index()
    assert_equal(insert_of(ix, put("t/p/a", 1, at(1, 0, 10))), ok())
    assert_equal(insert_of(ix, put("t/p/a", 2, at(1, 10, 10))), ok())
    assert_equal(insert_of(ix, put("t/p/b", 3, at(1, 20, 10))), ok())
    assert_equal(insert_of(ix, put("t/q/a", 4, at(1, 30, 10))), ok())
    assert_equal(ix.records_under("t/p/"), 3)
    assert_equal(fence_of(ix, 1), ok())
    assert_equal(fence_of(ix, 3), ok())
    assert_equal(ix.records_under("t/p/"), 3)
    assert_equal(ix.records_under("t/"), 4)
    # The key whose only record is fenced is not served, and is still counted.
    assert_equal(lookup_of(ix, "t/p/b"), absent())
    assert_equal(pass_of(ix, 3), ok_none())
    assert_equal(ix.records_under("t/p/"), 2)
    assert_equal(pass_of(ix, 1), ok_none())
    assert_equal(pass_of(ix, 2), ok_none())
    assert_equal(ix.records_under("t/p/"), 0)
    assert_equal(ix.records_under("t/"), 1)


def test_a_sealed_lane_of_fenced_records_is_compacted_as_one_of_kept_records_is() raises:
    """A sealed lane of two records over the share is planned only when both
    are kept or fenced (not with one fenced and one waiting), and its fenced
    record is written forward with the rest and stays fenced at its new place;
    a lane of one fenced record alone, the whole file, is planned.
    Catches: a fenced record counted as live data that keeps a lane from
    compaction, a fenced record left out of a plan or turned back into a
    waiting one by a move."""
    var file = UInt64(1600)
    var few = file // COMPACT_LIVE_DIVISOR

    var ix = new_index()
    assert_equal(insert_of(ix, put("a", 1, at(1, 0, few + 1))), ok())
    assert_equal(insert_of(ix, put("b", 2, at(1, few + 1, few + 1))), ok())
    assert_equal(seal_of(ix, 1, file), ok_none())
    assert_equal(plan_of(ix), absent())
    assert_equal(fence_of(ix, 1), ok())
    # One record is waiting: the live bytes are over the share, and not all are kept or fenced.
    assert_equal(plan_of(ix), absent())
    assert_equal(start_copy_of(ix, 2), ok_at(at(1, few + 1, few + 1)))
    assert_equal(keep_of(ix, 2), ok())
    assert_equal(
        plan_of(ix),
        plan_text(1, placed(1, at(1, 0, few + 1)) + ";" + placed(2, at(1, few + 1, few + 1))),
    )
    var moves = List[IndexPlaced]()
    add_move(moves, 1, at(2, 0, few + 1))
    add_move(moves, 2, at(2, few + 1, few + 1))
    assert_equal(finish_of(ix, moves), ok_lane(1))
    assert_equal(state_of(ix, 1), "fenced")
    assert_equal(location_of(ix, 1), String(at(2, 0, few + 1)))

    # A lane of a fenced record alone.
    ix = new_index()
    assert_equal(insert_of(ix, put("a", 1, at(1, 0, file))), ok())
    assert_equal(seal_of(ix, 1, file), ok_none())
    assert_equal(plan_of(ix), absent())
    assert_equal(fence_of(ix, 1), ok())
    assert_equal(plan_lane_of(ix), "LaneId(1)")


def main() raises:
    test_a_waiting_or_copying_record_is_fenced_and_no_other_is()
    test_a_fenced_record_is_never_served_and_the_key_falls_back_to_an_older_one_or_to_none()
    test_a_fenced_record_does_not_hold_back_the_records_behind_it_and_can_be_passed()
    test_the_records_under_a_prefix_count_a_fenced_record_until_it_passes()
    test_a_sealed_lane_of_fenced_records_is_compacted_as_one_of_kept_records_is()
    print("test_outbox_index_fence: PASS")
