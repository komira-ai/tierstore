# =============================================================================
# test_obj_index.mojo: the in-memory index of `obj/`: its two budgets, its
# order of use, and the pass to the water marks.
#
# It ports, for the parts the Mojo cache keeps:
#   crates/tierstore/src/server/local_cache/index_bounds_tests.rs
#     the_count_is_due_above_the_high_mark_down_to_the_low_mark
#     objects_of_no_bytes_past_the_bound_evict_the_oldest
#     a_pass_over_the_mark_holds_one_batch_and_evicts_the_oldest_first
#   crates/tierstore/src/server/local_cache/evict_tests.rs
#     a_fill_past_high_water_evicts_the_oldest_down_to_low_water
#     the_bytes_freed_are_charged_to_the_budget_first_and_then_to_the_floor
#       (the budget and count reasons; the floor is not ported)
# and checks the constructor's refusals and `percent_of`'s boundaries by exact
# message and value.
#
# Catches: a budget that holds only before an insert; an insert that evicts
# the key it adds; an oversize entry that evicts others or changes the index;
# a replace that keeps the old size; a use that does not reorder; a removal
# that keeps its bytes; a high water mark that is due at equality; a pass that
# counts the wrong reason; a percentage that overflows.
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true

from tierstore_cache.obj_index import (
    MOST_CACHE_OBJECTS,
    ObjEntry,
    ObjIndex,
    ObjPass,
    PassNeed,
)
from tierstore_cache.sidecar import Origin

comptime BIG: UInt64 = 1_000_000


def _entry(hex: String, size: UInt64) -> ObjEntry:
    return ObjEntry(hex, size, String("t"), UInt64(7), Origin.OBJECT, UInt64(0), True)


def _join(names: List[String]) -> String:
    var out = String("")
    for i in range(len(names)):
        if i > 0:
            out += ","
        out += names[i]
    return out^


def _order(index: ObjIndex) -> String:
    var names = List[String]()
    for entry in index.oldest_first():
        names.append(entry.hex)
    return _join(names)


def _put(mut index: ObjIndex, hex: String, size: UInt64) raises -> String:
    """Insert and return the evicted names joined."""
    var evicted = List[String]()
    assert_true(index.insert(_entry(hex, size), evicted))
    return _join(evicted)


def _refusal(budget: UInt64, most: Int) -> String:
    try:
        _ = ObjIndex(budget, most)
    except e:
        return String(e)
    return String("made without a refusal")


def test_the_default_object_bound_is_the_rust_release_s() raises:
    """The object bound is 16,777,216 unless the caller lowers it: an index
    made with the budget alone has that bound."""
    assert_equal(MOST_CACHE_OBJECTS, 16_777_216)
    var default = ObjIndex(UInt64(100))
    assert_equal(default.most_objects(), MOST_CACHE_OBJECTS)
    var index = ObjIndex(UInt64(100), 5)
    assert_equal(index.most_objects(), 5)
    assert_equal(index.budget_bytes(), UInt64(100))
    assert_equal(len(index), 0)
    assert_equal(index.bytes(), UInt64(0))


def test_the_constructor_refuses_a_budget_it_cannot_hold() raises:
    """A zero budget, a bound below 1 and a budget past Int.MAX are refused by
    their exact text; the count is checked before the bytes."""
    assert_equal(
        _refusal(UInt64(0), 5),
        "ObjIndexError: LruIndex: the byte budget must be at least 1, got 0",
    )
    assert_equal(
        _refusal(UInt64(100), 0),
        "ObjIndexError: LruIndex: the count budget must be at least 1, got 0",
    )
    assert_equal(
        _refusal(UInt64(0), 0),
        "ObjIndexError: LruIndex: the count budget must be at least 1, got 0",
    )
    assert_equal(
        _refusal(UInt64(9_223_372_036_854_775_808), 5),
        "ObjIndexError: the byte budget must be at most 9223372036854775807,"
        " got 9223372036854775808",
    )


def test_the_byte_budget_holds_after_every_insert() raises:
    """An insert past the byte budget evicts the least recently used first,
    names them oldest first, and the bytes never pass the budget."""
    var index = ObjIndex(UInt64(100), 10)
    assert_equal(_put(index, "a", 40), "")
    assert_equal(_put(index, "b", 40), "")
    assert_equal(_put(index, "c", 20), "")
    assert_equal(index.bytes(), UInt64(100))
    assert_equal(_put(index, "d", 30), "a")
    assert_equal(index.bytes(), UInt64(90))
    assert_equal(_put(index, "e", 70), "b,c")
    assert_equal(index.bytes(), UInt64(100))
    assert_equal(_order(index), "d,e")
    assert_false("a" in index)
    assert_true("e" in index)


def test_the_count_budget_holds_after_every_insert() raises:
    """With room in bytes, an insert past the object bound evicts the oldest
    object, and a use protects an object from it."""
    var index = ObjIndex(BIG, 3)
    assert_equal(_put(index, "a", 0), "")
    assert_equal(_put(index, "b", 0), "")
    assert_equal(_put(index, "c", 0), "")
    assert_equal(_put(index, "d", 0), "a")
    assert_equal(len(index), 3)
    assert_true(index.used("b").__bool__())
    assert_equal(_put(index, "e", 0), "c")
    assert_equal(len(index), 3)
    assert_equal(_order(index), "d,b,e")


def test_the_new_key_is_never_its_own_victim() raises:
    """An entry as large as the whole budget evicts every other and stays."""
    var index = ObjIndex(UInt64(100), 10)
    _ = _put(index, "a", 30)
    _ = _put(index, "b", 30)
    assert_equal(_put(index, "c", 100), "a,b")
    assert_equal(_order(index), "c")
    assert_equal(index.bytes(), UInt64(100))
    assert_equal(_put(index, "c", 100), "")
    assert_equal(len(index), 1)


def test_an_entry_larger_than_the_budget_is_refused_and_changes_nothing() raises:
    """An oversize insert returns False, evicts nothing, and leaves a held
    entry of the same name with its old size and place."""
    var index = ObjIndex(UInt64(100), 10)
    _ = _put(index, "a", 60)
    _ = _put(index, "b", 10)
    var evicted = List[String]()
    assert_false(index.insert(_entry("c", 101), evicted))
    assert_false(index.insert(_entry("a", 101), evicted))
    assert_equal(len(evicted), 0)
    assert_equal(_order(index), "a,b")
    assert_equal(index.bytes(), UInt64(70))
    assert_equal(index.get("a").value().size, UInt64(60))
    assert_false("c" in index)
    assert_equal(_put(index, "d", 100), "a,b")


def test_a_replace_takes_the_new_size_and_the_newest_place() raises:
    """Inserting a held name keeps one entry, with the new fields, size and
    use; the old size is given back."""
    var index = ObjIndex(UInt64(100), 10)
    _ = _put(index, "a", 10)
    _ = _put(index, "b", 10)
    assert_equal(_put(index, "a", 50), "")
    assert_equal(len(index), 2)
    assert_equal(index.bytes(), UInt64(60))
    assert_equal(_order(index), "b,a")
    assert_equal(index.get("a").value().size, UInt64(50))
    assert_equal(_put(index, "a", 5), "")
    assert_equal(index.bytes(), UInt64(15))


def test_used_reorders_and_reports_the_size() raises:
    """A use makes the object the newest and returns its size; an unknown
    name returns none and changes nothing; get counts no use."""
    var index = ObjIndex(BIG, 10)
    _ = _put(index, "a", 1)
    _ = _put(index, "b", 2)
    _ = _put(index, "c", 3)
    assert_equal(index.used("a").value(), UInt64(1))
    assert_equal(_order(index), "b,c,a")
    assert_false(index.used("zz").__bool__())
    assert_equal(_order(index), "b,c,a")
    assert_true(index.get("b").__bool__())
    assert_equal(_order(index), "b,c,a")
    assert_false(index.get("zz").__bool__())


def test_remove_gives_back_the_bytes() raises:
    """A removal returns the entry, frees its bytes and place; an unknown
    name returns none."""
    var index = ObjIndex(UInt64(100), 10)
    _ = _put(index, "a", 40)
    _ = _put(index, "b", 40)
    var gone = index.remove("a")
    assert_equal(gone.value().size, UInt64(40))
    assert_equal(gone.value().hex, "a")
    assert_equal(index.bytes(), UInt64(40))
    assert_false("a" in index)
    assert_false(index.remove("a").__bool__())
    assert_equal(_put(index, "c", 60), "")
    assert_equal(_order(index), "b,c")


def test_oldest_first_keeps_every_field() raises:
    """The listing is least recently used first and carries each entry's
    tag, modified time, origin, seed and verified flag."""
    var index = ObjIndex(BIG, 10)
    var evicted = List[String]()
    assert_true(
        index.insert(
            ObjEntry("x", UInt64(3), String("tx"), UInt64(11), Origin.SPAN, UInt64(5), False),
            evicted,
        )
    )
    _ = _put(index, "y", 1)
    var listed = index.oldest_first()
    assert_equal(len(listed), 2)
    assert_equal(listed[0].hex, "x")
    assert_equal(listed[0].tag, "tx")
    assert_equal(listed[0].modified, UInt64(11))
    assert_true(listed[0].origin == Origin.SPAN)
    assert_equal(listed[0].seed, UInt64(5))
    assert_false(listed[0].verified)
    assert_equal(listed[1].hex, "y")
    assert_true(listed[1].verified)


def test_the_bytes_due_are_zero_at_the_high_mark_and_start_one_byte_past() raises:
    """With a budget of 1000 and marks 90 and 75, 900 bytes held is not due;
    901 is due down to 750."""
    var index = ObjIndex(UInt64(1000), 10)
    _ = _put(index, "a", 899)
    assert_equal(index.pass_need(UInt8(90), UInt8(75)).bytes, UInt64(0))
    _ = _put(index, "b", 1)
    assert_equal(index.bytes(), UInt64(900))
    assert_equal(index.pass_need(UInt8(90), UInt8(75)).bytes, UInt64(0))
    _ = _put(index, "c", 1)
    var need = index.pass_need(UInt8(90), UInt8(75))
    assert_equal(need.bytes, UInt64(151))
    assert_equal(need.objects, 0)


def test_the_marks_round_down() raises:
    """A mark of a budget that does not divide by 100 rounds down: 10% of 15
    bytes is 1, so 2 bytes held are due down to 7% of 15, which is 1."""
    var index = ObjIndex(UInt64(15), 10)
    _ = _put(index, "a", 1)
    assert_equal(index.pass_need(UInt8(10), UInt8(7)).bytes, UInt64(0))
    _ = _put(index, "b", 1)
    assert_equal(index.pass_need(UInt8(10), UInt8(7)).bytes, UInt64(1))


def test_the_percentage_of_a_huge_budget_does_not_overflow() raises:
    """A budget of Int.MAX with a mark past 100 saturates instead of
    wrapping: nothing is due below it; a zero mark makes everything due."""
    var index = ObjIndex(UInt64(9_223_372_036_854_775_807), 10)
    _ = _put(index, "a", 5)
    assert_equal(index.pass_need(UInt8(255), UInt8(0)).bytes, UInt64(0))
    assert_equal(index.pass_need(UInt8(100), UInt8(100)).bytes, UInt64(0))
    assert_equal(index.pass_need(UInt8(0), UInt8(0)).bytes, UInt64(5))


def test_the_objects_due_follow_the_marks_of_the_bound() raises:
    """With a bound of 20 and marks 90 and 75: 18 objects are not due, 19 are
    due 4, 20 are due 5; marks the wrong way round ask for no more than
    the count."""
    var index = ObjIndex(BIG, 20)
    for i in range(18):
        _ = _put(index, String("o", i), 0)
    assert_equal(index.pass_need(UInt8(90), UInt8(75)).objects, 0)
    _ = _put(index, "o18", 0)
    assert_equal(index.pass_need(UInt8(90), UInt8(75)).objects, 4)
    _ = _put(index, "o19", 0)
    assert_equal(index.pass_need(UInt8(90), UInt8(75)).objects, 5)
    assert_equal(index.pass_need(UInt8(10), UInt8(90)).objects, 2)
    var small = ObjIndex(BIG, 20)
    for i in range(19):
        _ = _put(small, String("o", i), 0)
    assert_equal(small.pass_need(UInt8(10), UInt8(90)).objects, 1)
    assert_equal(ObjIndex(BIG, 20).pass_need(UInt8(90), UInt8(75)).objects, 0)


def test_a_pass_with_nothing_due_removes_nothing() raises:
    """At the high mark in bytes and objects, the pass frees nothing."""
    var index = ObjIndex(UInt64(1000), 10)
    for i in range(9):
        _ = _put(index, String("o", i), 100)
    var done = index.evict_pass(UInt8(90), UInt8(50))
    assert_equal(len(done.evicted), 0)
    assert_equal(done.freed, UInt64(0))
    assert_equal(done.for_budget, 0)
    assert_equal(done.for_count, 0)
    assert_equal(len(index), 9)


def test_a_pass_over_the_budget_evicts_the_oldest_down_to_the_low_mark() raises:
    """Ten objects of 100 bytes in a budget of 1000, marks 90 and 50: the
    five oldest go, all for the budget."""
    var index = ObjIndex(UInt64(1000), 10)
    for i in range(10):
        _ = _put(index, String("o", i), 100)
    var done = index.evict_pass(UInt8(90), UInt8(50))
    assert_equal(_join(done.evicted), "o0,o1,o2,o3,o4")
    assert_equal(done.freed, UInt64(500))
    assert_equal(done.for_budget, 5)
    assert_equal(done.for_count, 0)
    assert_equal(index.bytes(), UInt64(500))
    assert_equal(_order(index), "o5,o6,o7,o8,o9")


def test_a_pass_over_the_count_alone_evicts_for_the_count() raises:
    """Ten small objects under the byte mark but past the count mark: the five
    oldest go, all for the count."""
    var index = ObjIndex(UInt64(1000), 10)
    for i in range(10):
        _ = _put(index, String("o", i), 10)
    var done = index.evict_pass(UInt8(90), UInt8(50))
    assert_equal(_join(done.evicted), "o0,o1,o2,o3,o4")
    assert_equal(done.freed, UInt64(50))
    assert_equal(done.for_budget, 0)
    assert_equal(done.for_count, 5)


def test_a_pass_charges_the_budget_first_and_then_the_count() raises:
    """Two objects of 450 bytes and eight of 1 byte (908 held, 408 due) with 5
    objects due: the oldest goes for the budget, the next four for the
    count."""
    var index = ObjIndex(UInt64(1000), 10)
    _ = _put(index, "big0", 450)
    _ = _put(index, "big1", 450)
    for i in range(8):
        _ = _put(index, String("s", i), 1)
    var need = index.pass_need(UInt8(90), UInt8(50))
    assert_equal(need.bytes, UInt64(408))
    assert_equal(need.objects, 5)
    var done = index.evict_pass(UInt8(90), UInt8(50))
    assert_equal(_join(done.evicted), "big0,big1,s0,s1,s2")
    assert_equal(done.freed, UInt64(903))
    assert_equal(done.for_budget, 1)
    assert_equal(done.for_count, 4)
    assert_equal(index.bytes(), UInt64(5))
    assert_equal(len(index), 5)


def test_a_pass_spares_what_was_used() raises:
    """The pass removes by recency of use, not of insertion."""
    var index = ObjIndex(UInt64(1000), 10)
    for i in range(10):
        _ = _put(index, String("o", i), 100)
    _ = index.used("o0")
    var done = index.evict_pass(UInt8(90), UInt8(50))
    assert_equal(_join(done.evicted), "o1,o2,o3,o4,o5")
    assert_true("o0" in index)


def test_objects_of_no_bytes_past_the_bound_evict_the_oldest() raises:
    """With a bound of 4 and objects of no bytes, a fifth insert evicts the
    oldest and a pass at marks 50 and 25 removes down to 1."""
    var index = ObjIndex(BIG, 4)
    for i in range(4):
        _ = _put(index, String("z", i), 0)
    assert_equal(_put(index, "z4", 0), "z0")
    var done = index.evict_pass(UInt8(50), UInt8(25))
    assert_equal(_join(done.evicted), "z1,z2,z3")
    assert_equal(done.for_count, 3)
    assert_equal(done.freed, UInt64(0))
    assert_equal(_order(index), "z4")


def main() raises:
    test_the_default_object_bound_is_the_rust_release_s()
    test_the_constructor_refuses_a_budget_it_cannot_hold()
    test_the_byte_budget_holds_after_every_insert()
    test_the_count_budget_holds_after_every_insert()
    test_the_new_key_is_never_its_own_victim()
    test_an_entry_larger_than_the_budget_is_refused_and_changes_nothing()
    test_a_replace_takes_the_new_size_and_the_newest_place()
    test_used_reorders_and_reports_the_size()
    test_remove_gives_back_the_bytes()
    test_oldest_first_keeps_every_field()
    test_the_bytes_due_are_zero_at_the_high_mark_and_start_one_byte_past()
    test_the_marks_round_down()
    test_the_percentage_of_a_huge_budget_does_not_overflow()
    test_the_objects_due_follow_the_marks_of_the_bound()
    test_a_pass_with_nothing_due_removes_nothing()
    test_a_pass_over_the_budget_evicts_the_oldest_down_to_the_low_mark()
    test_a_pass_over_the_count_alone_evicts_for_the_count()
    test_a_pass_charges_the_budget_first_and_then_the_count()
    test_a_pass_spares_what_was_used()
    test_objects_of_no_bytes_past_the_bound_evict_the_oldest()
    print("test_obj_index: PASS")
