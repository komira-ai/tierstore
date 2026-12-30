# =============================================================================
# test_outbox_index_records.mojo: the records of the outbox index: tombstones,
# key order, listings, the `max_records` bound, sequence numbers, copy states,
# generations and the text of every refusal.
#
# It ports these tests of
# crates/tierstore-outbox-index/tests/index.rs:
#   a_tombstone_hides_its_key_until_the_delete_passes
#   the_records_of_one_key_pass_oldest_first
#   a_range_lists_the_keys_under_a_prefix_in_key_order_with_their_newest_records
#   the_records_under_a_prefix_count_every_record_of_every_key_under_it
#   a_new_record_past_max_records_is_refused_and_a_replayed_one_is_not
#   a_sequence_number_is_indexed_once
#   a_record_moves_through_its_copy_states_and_refuses_a_change_from_the_wrong_one
#   every_refusal_names_what_it_refused
#   a_record_keeps_its_generation_and_get_shows_it
# and adds: the start of a listing at a key that is not held, at the prefix
# itself and past it; the room the index reserves for `max_records` records
# and its growth past it; and keys that begin with one another, each with
# records of its own.
# =============================================================================

from std.testing import assert_equal, assert_true

from tierstore_cache.outbox_index import OutboxIndex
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
    generation_of,
    insert_of,
    keep_of,
    keys_after,
    keys_under,
    kind_of,
    listed,
    listing_of,
    live,
    lookup_of,
    new_index,
    ok,
    ok_at,
    ok_lane,
    ok_none,
    pass_of,
    plan_lane_of,
    put,
    put_at,
    restore_of,
    seal_of,
    start_copy_of,
    state_of,
    location_of,
    tombstone,
)
from tierstore_cache.outbox_index_types import IndexPlaced, IndexState, LaneId
from tierstore_cache.outbox_seq import OutboxSeq


def test_a_tombstone_hides_its_key_until_the_delete_passes() raises:
    """A delete answers its key with a tombstone, over the put before it; the
    cancelled put's pass leaves the tombstone answering; the delete's pass
    leaves the key unknown; put, delete, put answers with the newest put.
    Catches: a tombstone that drops out when the put under it passes, one that
    outlives its pass, a lookup that answers with an older record."""
    var ix = new_index()
    assert_equal(insert_of(ix, put("k", 1, at(1, 0, 10))), ok())
    assert_equal(lookup_of(ix, "k"), live(1, at(1, 0, 10)))
    assert_equal(insert_of(ix, delete("k", 2, at(1, 10, 5))), ok())
    assert_equal(lookup_of(ix, "k"), tombstone(2))
    # The put passes (cancelled by the delete): the tombstone still answers for the key.
    assert_equal(pass_of(ix, 1), ok_none())
    assert_equal(lookup_of(ix, "k"), tombstone(2))
    # The upstream acknowledged the delete: the outbox says nothing more of the key.
    assert_equal(pass_of(ix, 2), ok_none())
    assert_equal(lookup_of(ix, "k"), absent())

    # Put, delete, put: the newest record answers.
    assert_equal(insert_of(ix, put("j", 3, at(1, 15, 10))), ok())
    assert_equal(insert_of(ix, delete("j", 4, at(1, 25, 5))), ok())
    assert_equal(insert_of(ix, put("j", 5, at(1, 30, 10))), ok())
    assert_equal(lookup_of(ix, "j"), live(5, at(1, 30, 10)))
    assert_equal(pass_of(ix, 3), ok_none())
    assert_equal(pass_of(ix, 4), ok_none())
    assert_equal(lookup_of(ix, "j"), live(5, at(1, 30, 10)))


def test_the_records_of_one_key_pass_oldest_first() raises:
    """The newer of a key's two records cannot pass before the older: the
    refusal names the key and the older record and leaves both in the index and
    the lookup on the newer; after the older passes the newer does.
    Catches: a newer record that passes first and lets a lookup fall back to an
    older one, a refusal that removes a record."""
    var ix = new_index()
    assert_equal(insert_of(ix, put("k", 1, at(1, 0, 10))), ok())
    assert_equal(insert_of(ix, put("k", 2, at(1, 10, 10))), ok())
    assert_equal(
        pass_of(ix, 2),
        err(OutboxIndexError.out_of_key_order(OutboxSeq(UInt64(2)), "k", OutboxSeq(UInt64(1)))),
    )
    assert_equal(len(ix), 2)
    assert_equal(lookup_of(ix, "k"), live(2, at(1, 10, 10)))
    assert_equal(pass_of(ix, 1), ok_none())
    assert_equal(lookup_of(ix, "k"), live(2, at(1, 10, 10)))
    assert_equal(pass_of(ix, 2), ok_none())
    assert_equal(lookup_of(ix, "k"), absent())


def test_a_range_lists_the_keys_under_a_prefix_in_key_order_with_their_newest_records() raises:
    """A listing under `a/` has `a/1`, `a/2` and `a/3` in key order, whatever
    the order they were inserted in, with each key's newest record (`a/3` a
    tombstone), and not `a` or `b/1`; a start key skips it and the keys before
    it, one past the last key lists nothing, a start before the prefix starts
    at the prefix; the empty prefix lists every key, a prefix of none lists
    nothing.
    Catches: a listing out of key order, a prefix match that takes `a` or
    `b/1`, a start key that is listed again or skipped past, a listing that
    shows an older record of a key."""
    var ix = new_index()
    assert_equal(insert_of(ix, put("a/3", 1, at(1, 0, 10))), ok())
    assert_equal(insert_of(ix, put("b/1", 2, at(1, 10, 10))), ok())
    assert_equal(insert_of(ix, put("a/1", 3, at(1, 20, 10))), ok())
    assert_equal(insert_of(ix, put("a", 4, at(1, 30, 10))), ok())
    assert_equal(insert_of(ix, put("a/2", 5, at(1, 40, 10))), ok())
    assert_equal(insert_of(ix, delete("a/3", 6, at(1, 50, 5))), ok())

    assert_equal(
        listing_of(ix, "a/"),
        listed("a/1", live(3, at(1, 20, 10)))
        + ";"
        + listed("a/2", live(5, at(1, 40, 10)))
        + ";"
        + listed("a/3", tombstone(6)),
    )
    assert_equal(keys_after(ix, "a/", "a/1"), "a/2,a/3")
    assert_equal(keys_after(ix, "a/", "a/3"), "")
    # A start before the prefix starts at the prefix.
    assert_equal(keys_after(ix, "a/", "0"), "a/1,a/2,a/3")
    assert_equal(keys_under(ix, ""), "a,a/1,a/2,a/3,b/1")
    assert_equal(keys_under(ix, "c"), "")


def test_a_listing_starts_after_a_key_that_is_not_held_after_the_prefix_itself_or_past_it() raises:
    """A start key that no record holds starts at the next key above it; a
    start key equal to the prefix skips the key that is the prefix; a start
    key past every key under the prefix, or of another prefix, lists nothing.
    Catches: a start that is not a key skipped with the keys below it, a start
    equal to the prefix that lists the prefix's own key again, a start outside
    the prefix that lists keys of the prefix."""
    var ix = new_index()
    assert_equal(insert_of(ix, put("a", 1, at(1, 0, 10))), ok())
    assert_equal(insert_of(ix, put("a/1", 2, at(1, 10, 10))), ok())
    assert_equal(insert_of(ix, put("a/2", 3, at(1, 20, 10))), ok())
    assert_equal(insert_of(ix, put("b/1", 4, at(1, 30, 10))), ok())
    assert_equal(keys_after(ix, "a/", "a/15"), "a/2")
    assert_equal(keys_after(ix, "a", "a"), "a/1,a/2")
    assert_equal(keys_after(ix, "a/", "a/zzz"), "")
    assert_equal(keys_after(ix, "a/", "b"), "")


def test_the_records_under_a_prefix_count_every_record_of_every_key_under_it() raises:
    """The count under `t/p/` is every put and delete of each key under it,
    a kept one too, and nothing of `t/pq/a`, `t/p` or `t/o/a`; the empty
    prefix counts all; a pass lowers it by one.
    Catches: a count of keys, not records; a count that leaves out a kept
    record, takes a key that only begins with the prefix's letters, or keeps a
    passed record."""
    var ix = new_index()
    assert_equal(ix.records_under("t/p/"), 0)
    assert_equal(insert_of(ix, put("t/p/a", 1, at(1, 0, 10))), ok())
    assert_equal(insert_of(ix, put("t/p/a", 2, at(1, 10, 10))), ok())
    assert_equal(insert_of(ix, delete("t/p/b", 3, at(1, 20, 5))), ok())
    assert_equal(insert_of(ix, put("t/p/c/d", 4, at(1, 25, 10))), ok())
    # Outside the prefix: a key of a longer name beside it, the prefix's own name without its
    # slash, and a key before it.
    assert_equal(insert_of(ix, put("t/pq/a", 5, at(1, 35, 10))), ok())
    assert_equal(insert_of(ix, put("t/p", 6, at(1, 45, 10))), ok())
    assert_equal(insert_of(ix, put("t/o/a", 7, at(1, 55, 10))), ok())
    assert_equal(ix.records_under("t/p/"), 4)
    assert_equal(ix.records_under("t/"), 7)
    assert_equal(ix.records_under(""), 7)
    assert_equal(ix.records_under("u/"), 0)

    # A kept record has not passed: it still counts.
    assert_equal(start_copy_of(ix, 4), ok_at(at(1, 25, 10)))
    assert_equal(keep_of(ix, 4), ok())
    assert_equal(ix.records_under("t/p/"), 4)
    # A record that passed does not.
    assert_equal(pass_of(ix, 1), ok_none())
    assert_equal(ix.records_under("t/p/"), 3)
    assert_equal(pass_of(ix, 2), ok_none())
    assert_equal(pass_of(ix, 3), ok_none())
    assert_equal(pass_of(ix, 4), ok_none())
    assert_equal(ix.records_under("t/p/"), 0)
    assert_equal(ix.records_under("t/"), 3)


def test_a_new_record_past_max_records_is_refused_and_a_replayed_one_is_not() raises:
    """With a bound of two, tombstones count, the third new record is refused
    with `Full` and not indexed; a restore takes it past the bound; an insert
    is refused again at three records and at two, until a pass brings the index
    below the bound, and then it is taken.
    Catches: a bound that does not count tombstones, an off-by-one at the
    bound, a replay that drops an acknowledged record, a refusal that indexes
    the record."""
    var ix = OutboxIndex(2)
    assert_equal(ix.max_records(), 2)
    assert_true(ix.is_empty())
    assert_equal(insert_of(ix, put("a", 1, at(1, 0, 10))), ok())
    assert_equal(insert_of(ix, delete("b", 2, at(1, 10, 5))), ok())
    # Tombstones count: the index holds two records, its bound.
    assert_equal(insert_of(ix, put("c", 3, at(1, 15, 10))), err(OutboxIndexError.full(2)))
    assert_equal(len(ix), 2)
    assert_equal(lookup_of(ix, "c"), absent())

    # Replay indexes every acknowledged record, past the bound.
    assert_equal(restore_of(ix, put("c", 3, at(1, 15, 10))), ok())
    assert_equal(len(ix), 3)
    assert_equal(lookup_of(ix, "c"), live(3, at(1, 15, 10)))
    assert_equal(insert_of(ix, put("d", 4, at(1, 25, 10))), err(OutboxIndexError.full(2)))
    # A new record is taken again only once the index is below its bound.
    assert_equal(pass_of(ix, 1), ok_none())
    assert_equal(insert_of(ix, put("d", 4, at(1, 25, 10))), err(OutboxIndexError.full(2)))
    assert_equal(pass_of(ix, 2), ok_none())
    assert_equal(insert_of(ix, put("d", 4, at(1, 25, 10))), ok())
    assert_equal(len(ix), 2)


def test_a_sequence_number_is_indexed_once() raises:
    """A second record with a held sequence number is refused with
    `DuplicateSeq` by insert and by restore, whatever its key and lane; the
    first stays where it was and the second's key is not indexed.
    Catches: a duplicate that replaces the first record, or leaves its key
    behind."""
    var ix = new_index()
    assert_equal(insert_of(ix, put("a", 1, at(1, 0, 10))), ok())
    assert_equal(
        insert_of(ix, put("b", 1, at(1, 10, 10))),
        err(OutboxIndexError.duplicate_seq(OutboxSeq(UInt64(1)))),
    )
    # Replay meets a record twice when a compaction was cut short: the first copy stays.
    assert_equal(
        restore_of(ix, put("a", 1, at(2, 0, 10))),
        err(OutboxIndexError.duplicate_seq(OutboxSeq(UInt64(1)))),
    )
    assert_equal(lookup_of(ix, "b"), absent())
    assert_equal(location_of(ix, 1), String(at(1, 0, 10)))
    assert_equal(len(ix), 1)


def test_a_record_moves_through_its_copy_states_and_refuses_a_change_from_the_wrong_one() raises:
    """A delete waits, is copied, fails and waits again, is copied and kept;
    each change from a wrong state is refused with the state it is in and the
    one the change needs; a kept record is not copied again and still answers
    as a tombstone until its pass; changes to a record that passed raise
    `UnknownSeq`.
    Catches: a state change allowed from a wrong state, a refusal that changes
    the state, a kept record copied again, a passed record that still takes a
    change."""
    var ix = new_index()
    assert_equal(insert_of(ix, delete("k", 1, at(1, 0, 5))), ok())
    assert_equal(state_of(ix, 1), "waiting")
    assert_equal(kind_of(ix, 1), "Delete")
    assert_equal(start_copy_of(ix, 1), ok_at(at(1, 0, 5)))
    assert_equal(
        start_copy_of(ix, 1),
        err(OutboxIndexError.wrong_state(OutboxSeq(UInt64(1)), IndexState.COPYING, IndexState.WAITING)),
    )
    # A failure that can pass: waiting again, and copied again.
    assert_equal(fail_copy_of(ix, 1), ok())
    assert_equal(
        fail_copy_of(ix, 1),
        err(OutboxIndexError.wrong_state(OutboxSeq(UInt64(1)), IndexState.WAITING, IndexState.COPYING)),
    )
    assert_equal(
        keep_of(ix, 1),
        err(OutboxIndexError.wrong_state(OutboxSeq(UInt64(1)), IndexState.WAITING, IndexState.COPYING)),
    )
    assert_equal(start_copy_of(ix, 1), ok_at(at(1, 0, 5)))
    assert_equal(keep_of(ix, 1), ok())
    assert_equal(state_of(ix, 1), "kept")
    # A kept record is never copied again by itself; the operator's drop passes it.
    assert_equal(
        start_copy_of(ix, 1),
        err(OutboxIndexError.wrong_state(OutboxSeq(UInt64(1)), IndexState.KEPT, IndexState.WAITING)),
    )
    assert_equal(lookup_of(ix, "k"), tombstone(1))
    assert_equal(pass_of(ix, 1), ok_none())
    assert_equal(state_of(ix, 1), absent())

    var unknown = err(OutboxIndexError.unknown_seq(OutboxSeq(UInt64(1))))
    assert_equal(start_copy_of(ix, 1), unknown)
    assert_equal(fail_copy_of(ix, 1), unknown)
    assert_equal(keep_of(ix, 1), unknown)
    assert_equal(pass_of(ix, 1), unknown)


def _says(error: OutboxIndexError, message: String) raises:
    assert_equal(String(error), message)


def test_every_refusal_names_what_it_refused() raises:
    """Each of the eight refusals writes the Rust release's text with its
    fields, a state as `waiting`, `copying`, `kept` or `fenced`, a key in
    Rust's quotes of `{:?}`.
    Catches: a refusal whose text names the wrong field or has changed words,
    a key shown without its quotes."""
    _says(OutboxIndexError.full(7), "the outbox index holds 7 records, its max_records")
    _says(OutboxIndexError.duplicate_seq(OutboxSeq(UInt64(3))), "record 3 is already in the outbox index")
    _says(OutboxIndexError.unknown_seq(OutboxSeq(UInt64(4))), "record 4 is not in the outbox index")
    _says(
        OutboxIndexError.wrong_state(OutboxSeq(UInt64(5)), IndexState.COPYING, IndexState.WAITING),
        "record 5 is copying, not waiting",
    )
    _says(
        OutboxIndexError.wrong_state(OutboxSeq(UInt64(5)), IndexState.KEPT, IndexState.COPYING),
        "record 5 is kept, not copying",
    )
    _says(
        OutboxIndexError.wrong_state(OutboxSeq(UInt64(5)), IndexState.FENCED, IndexState.WAITING),
        "record 5 is fenced, not waiting",
    )
    _says(
        OutboxIndexError.out_of_key_order(OutboxSeq(UInt64(9)), "a/b", OutboxSeq(UInt64(2))),
        "record 9 of key \"a/b\" cannot pass before the key's older record 2",
    )
    _says(OutboxIndexError.lane_sealed(LaneId(UInt64(6))), "lane 6 is sealed")
    _says(OutboxIndexError.no_compaction(), "no lane is being compacted")
    _says(
        OutboxIndexError.move_into_compacted_lane(OutboxSeq(UInt64(8)), LaneId(UInt64(1))),
        "record 8 cannot move into lane 1, the lane being compacted",
    )


def test_a_record_keeps_its_generation_and_get_shows_it() raises:
    """A record's generation (7, 0 for none, the largest count for a restored
    record) shows in `get` as it was written, and stays through a copy, a keep,
    a fence and a compaction that moves it to another lane; a record not held
    shows none.
    Catches: a generation dropped, reset or taken from another record by a
    state change or a move."""
    var ix = new_index()
    assert_equal(insert_of(ix, put_at("k/a", 1, at(1, 0, 10), 7)), ok())
    assert_equal(insert_of(ix, put("k/b", 2, at(1, 10, 10))), ok())
    assert_equal(restore_of(ix, put_at("k/c", 3, at(1, 20, 10), UInt64.MAX)), ok())
    assert_equal(generation_of(ix, 1), "7")
    assert_equal(generation_of(ix, 2), "0")
    assert_equal(generation_of(ix, 3), String(UInt64.MAX))
    assert_equal(generation_of(ix, 4), absent())

    assert_equal(start_copy_of(ix, 1), ok_at(at(1, 0, 10)))
    assert_equal(generation_of(ix, 1), "7")
    assert_equal(keep_of(ix, 1), ok())
    assert_equal(generation_of(ix, 1), "7")
    assert_equal(fence_of(ix, 3), ok())
    assert_equal(generation_of(ix, 3), String(UInt64.MAX))

    assert_equal(seal_of(ix, 1, 1600), ok_none())
    assert_equal(plan_lane_of(ix), "LaneId(1)")
    var moves = List[IndexPlaced]()
    add_move(moves, 1, at(2, 0, 10))
    add_move(moves, 3, at(2, 10, 10))
    assert_equal(finish_of(ix, moves), ok_none())
    assert_equal(generation_of(ix, 1), "7")
    assert_equal(generation_of(ix, 3), String(UInt64.MAX))
    assert_equal(location_of(ix, 3), String(at(2, 10, 10)))


def test_the_index_reserves_room_for_max_records_and_grows_only_when_replay_passes_it() raises:
    """An index of eight records has room for eight in every list at start;
    eight inserts over eight keys and eight lanes (one sealed and freed, one
    compacted) leave the room as it was; a replayed ninth record, past the
    bound, makes the lists grow; an index of none has no room and refuses the
    first insert.
    Catches: lists that start empty and reallocate with every record, and
    lists that outgrow `max_records` while only `insert` fills them."""
    var ix = OutboxIndex(8)
    var room = ix.capacity()
    assert_true(room >= 8)
    for n in range(1, 9):
        var lane = UInt64(n)
        assert_equal(insert_of(ix, put("k" + String(n), UInt64(n), at(lane, 0, 10))), ok())
        assert_equal(ix.capacity(), room)
    assert_equal(len(ix), 8)
    # A lane freed and a compaction move do not grow it either.
    assert_equal(seal_of(ix, 1, 100), ok_none())
    assert_equal(pass_of(ix, 1), ok_lane(1))
    assert_equal(insert_of(ix, put("m", 9, at(2, 10, 10))), ok())
    assert_equal(seal_of(ix, 3, 1000), ok_none())
    assert_equal(plan_lane_of(ix), "LaneId(3)")
    var moves = List[IndexPlaced]()
    add_move(moves, 3, at(9, 0, 10))
    assert_equal(finish_of(ix, moves), ok_lane(3))
    assert_equal(len(ix), 8)
    assert_equal(ix.capacity(), room)

    # Replay takes a ninth record past the bound, and the lists grow.
    assert_equal(restore_of(ix, put("n", 10, at(9, 10, 10))), ok())
    assert_equal(len(ix), 9)
    assert_true(ix.capacity() > room)

    var none = OutboxIndex(0)
    assert_equal(none.capacity(), 0)
    assert_equal(insert_of(none, put("a", 1, at(1, 0, 10))), err(OutboxIndexError.full(0)))
    assert_true(none.is_empty())


def test_the_records_of_keys_that_begin_with_one_another_stay_apart() raises:
    """Keys a, a/1 and ab hold records with interleaved sequence numbers (a:
    1 and 3, a/1: 2, ab: 4): each key answers its own newest record, a prefix
    counts exactly the records under it, a key's records pass oldest first
    whatever lies between them in sequence order, and a listing walks the
    three keys in byte order.
    Catches: records of one key taken for another's because its name is a
    prefix of the other's, a key's older record missed because other keys'
    records lie between, a prefix count or listing that stops at the first
    key that does not match."""
    var ix = new_index()
    assert_equal(insert_of(ix, put("a", 1, at(1, 0, 10))), ok())
    assert_equal(insert_of(ix, put("a/1", 2, at(1, 10, 10))), ok())
    assert_equal(insert_of(ix, put("a", 3, at(1, 20, 10))), ok())
    assert_equal(insert_of(ix, put("ab", 4, at(1, 30, 10))), ok())
    assert_equal(lookup_of(ix, "a"), live(3, at(1, 20, 10)))
    assert_equal(lookup_of(ix, "a/1"), live(2, at(1, 10, 10)))
    assert_equal(lookup_of(ix, "ab"), live(4, at(1, 30, 10)))
    assert_equal(lookup_of(ix, "a/"), absent())
    assert_equal(ix.records_under("a"), 4)
    assert_equal(ix.records_under("a/"), 1)
    assert_equal(ix.records_under("ab"), 1)
    assert_equal(keys_under(ix, "a"), "a,a/1,ab")
    assert_equal(
        pass_of(ix, 3),
        err(OutboxIndexError.out_of_key_order(OutboxSeq(UInt64(3)), "a", OutboxSeq(UInt64(1)))),
    )
    assert_equal(pass_of(ix, 2), ok_none())
    assert_equal(pass_of(ix, 1), ok_none())
    assert_equal(lookup_of(ix, "a"), live(3, at(1, 20, 10)))
    assert_equal(pass_of(ix, 3), ok_none())
    assert_equal(keys_under(ix, "a"), "ab")
    assert_equal(ix.records_under("a"), 1)


def main() raises:
    test_a_tombstone_hides_its_key_until_the_delete_passes()
    test_the_records_of_one_key_pass_oldest_first()
    test_a_range_lists_the_keys_under_a_prefix_in_key_order_with_their_newest_records()
    test_a_listing_starts_after_a_key_that_is_not_held_after_the_prefix_itself_or_past_it()
    test_the_records_under_a_prefix_count_every_record_of_every_key_under_it()
    test_a_new_record_past_max_records_is_refused_and_a_replayed_one_is_not()
    test_a_sequence_number_is_indexed_once()
    test_a_record_moves_through_its_copy_states_and_refuses_a_change_from_the_wrong_one()
    test_every_refusal_names_what_it_refused()
    test_a_record_keeps_its_generation_and_get_shows_it()
    test_the_index_reserves_room_for_max_records_and_grows_only_when_replay_passes_it()
    test_the_records_of_keys_that_begin_with_one_another_stay_apart()
    print("test_outbox_index_records: PASS")
