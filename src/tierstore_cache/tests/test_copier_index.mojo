# =============================================================================
# test_copier_index.mojo: the two indexes of the copier's queue, `CopyRun` and
# `CopyDueHeap` (copier_index.mojo), by what they answer after
# numbers are taken out from the front, the middle and the end.
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true
from tierstore_cache.outbox_seq import OutboxSeq

from tierstore_cache.copier_index import CopyDue, CopyDueHeap, CopyRun


def _s(n: Int) -> OutboxSeq:
    return OutboxSeq(UInt64(n))


def _run_of(count: Int) -> CopyRun:
    """A run of the numbers 1 to `count`."""
    var run = CopyRun()
    for n in range(1, count + 1):
        run.append(_s(n))
    return run^


def _values(items: List[OutboxSeq]) -> List[Int]:
    var out = List[Int]()
    for i in range(len(items)):
        out.append(Int(items[i].value))
    return out^


def _walk(run: CopyRun) -> List[Int]:
    """Every number the run holds, in order, found by its places."""
    var out = List[Int]()
    var at = run.next_held(run.begin())
    while at < run.end():
        out.append(Int(run.at(at).value))
        at = run.next_held(at + 1)
    return out^


def test_a_run_gives_its_numbers_in_order_after_numbers_are_taken_out() raises:
    """After the first, a middle and the last number are taken out, the run
    holds the rest in order, `first` is the least of them, a number taken out
    twice or never held changes nothing, and `upto` stops at its bound.
    Catches a taken number that is still given, and a first that stays on a
    number taken out."""
    var run = _run_of(10)
    assert_equal(run.count(), 10)
    run.remove(_s(1))
    assert_equal(run.first().value(), _s(2))
    run.remove(_s(5))
    run.remove(_s(5))
    run.remove(_s(99))
    run.remove(_s(10))
    assert_equal(run.count(), 7)
    assert_equal(_walk(run), [2, 3, 4, 6, 7, 8, 9])
    assert_equal(_values(run.upto(_s(7))), [2, 3, 4, 6, 7])
    assert_equal(len(run.upto(_s(1))), 0)
    run.remove(_s(3))
    run.remove(_s(2))
    assert_equal(run.first().value(), _s(4), "the first moves over the numbers taken out before it")


def test_a_run_that_is_emptied_starts_again() raises:
    """A run whose every number is taken out holds none, has no first, and
    takes new numbers (greater than those before) as a new run.
    Catches a first or a count that outlives the last number."""
    var run = _run_of(3)
    run.remove(_s(2))
    run.remove(_s(1))
    run.remove(_s(3))
    assert_equal(run.count(), 0)
    assert_false(Bool(run.first()))
    assert_equal(run.end(), 0)
    assert_equal(run.next_held(run.begin()), 0)
    run.append(_s(4))
    run.append(_s(5))
    assert_equal(run.first().value(), _s(4))
    assert_equal(_walk(run), [4, 5])


def test_a_run_finds_the_places_of_numbers_taken_out_or_never_held() raises:
    """`lower` is the place of the first number not before the one asked, and
    `upper` of the first after it, whether or not it is still held;
    `next_held` goes over the places of numbers taken out.
    Catches a search that lands on a number taken out, or past one held."""
    var run = _run_of(8)
    run.remove(_s(5))
    run.remove(_s(6))
    assert_equal(run.at(run.lower(_s(5))), _s(5))
    assert_equal(run.at(run.next_held(run.lower(_s(5)))), _s(7))
    assert_equal(run.at(run.upper(_s(4))), _s(5))
    assert_equal(run.at(run.next_held(run.upper(_s(4)))), _s(7))
    assert_equal(run.upper(_s(8)), run.end())
    assert_equal(run.lower(_s(9)), run.end())
    assert_equal(run.at(run.lower(_s(0))), _s(1))
    assert_equal(run.next_held(run.upper(_s(8))), run.end())


def test_a_run_is_rebuilt_without_the_numbers_taken_out_once_they_outnumber_the_rest() raises:
    """When the numbers taken out from the middle are more than those held (and
    more than a few), the run is rebuilt: its places end where the numbers
    held end, and everything it answers is as before.
    Catches a rebuild that drops or doubles a number, and a run that keeps the
    places of numbers taken out for ever."""
    var run = _run_of(100)
    for n in range(2, 52):
        run.remove(_s(n))
    assert_equal(run.count(), 50)
    assert_equal(run.end(), 100, "as many taken out as held: not rebuilt yet")
    run.remove(_s(52))
    assert_equal(run.count(), 49)
    assert_equal(run.end(), 49, "more taken out than held: rebuilt")
    assert_equal(run.first().value(), _s(1))
    var expected = List[Int]()
    expected.append(1)
    for n in range(53, 101):
        expected.append(n)
    assert_equal(_walk(run), expected)
    assert_equal(run.at(run.lower(_s(70))), _s(70))
    run.append(_s(101))
    assert_equal(run.count(), 50)
    assert_equal(Int(run.at(run.upper(_s(100))).value), 101)


def test_a_run_with_few_numbers_taken_out_is_not_rebuilt() raises:
    """A handful of numbers taken out from the middle leave the places in
    place (the rebuild is for many), and the numbers held are still right.
    Catches a rebuild at every take, which would cost the whole run each
    time."""
    var run = _run_of(10)
    for n in range(2, 9):
        run.remove(_s(n))
    assert_equal(run.end(), 10)
    assert_equal(_walk(run), [1, 9, 10])


def test_a_heap_gives_the_earliest_time_first_and_the_lowest_number_among_equals() raises:
    """Pairs come out by time, then by number; `peek` shows the next without
    taking it; an empty heap has none.
    Catches ties broken by arrival, and times out of order."""
    var heap = CopyDueHeap()
    assert_false(Bool(heap.peek()))
    assert_false(Bool(heap.pop()))
    heap.push(5, _s(3))
    heap.push(5, _s(1))
    heap.push(2, _s(9))
    heap.push(7, _s(2))
    assert_equal(heap.count(), 4)
    assert_equal(heap.peek().value().seq, _s(9))
    assert_equal(heap.count(), 4)
    var order = List[Int]()
    var times = List[Int]()
    while heap.count() > 0:
        var one = heap.pop().value()
        order.append(Int(one.seq.value))
        times.append(Int(one.due))
    assert_equal(order, [9, 1, 3, 2])
    assert_equal(times, [2, 5, 5, 7])


def test_a_heap_holds_one_pair_for_a_number() raises:
    """A number pushed again while it is held keeps its first pair; once taken
    out it can be pushed with another time.
    Catches a number held twice, which would start its record twice."""
    var heap = CopyDueHeap()
    heap.push(4, _s(1))
    heap.push(1, _s(1))
    assert_equal(heap.count(), 1)
    assert_true(heap.contains(_s(1)))
    assert_equal(heap.peek().value().due, UInt64(4))
    heap.remove(_s(1))
    assert_false(heap.contains(_s(1)))
    heap.push(1, _s(1))
    assert_equal(heap.peek().value().due, UInt64(1))


def test_a_heap_takes_a_pair_out_from_any_place_and_keeps_its_order() raises:
    """Of 60 pairs pushed in a scrambled order, those of numbers divisible by
    three or by five are taken out (the earliest, the latest and many in the
    middle), a number not held is taken out as no change, and the rest come
    out in order of time and then number.
    Catches a pair left behind, an order broken by the pair that replaces the
    one taken out, and a number that is still held after it was taken out."""
    var heap = CopyDueHeap()
    var step = 0
    for k in range(60):
        step = (step + 37) % 60
        heap.push(UInt64(step % 7), _s(step + 1))
    assert_equal(heap.count(), 60)
    for n in range(1, 61):
        if n % 3 == 0 or n % 5 == 0:
            heap.remove(_s(n))
            assert_false(heap.contains(_s(n)))
    heap.remove(_s(500))
    var expected = List[Int]()
    for due in range(7):
        for n in range(1, 61):
            if n % 3 != 0 and n % 5 != 0 and (n - 1) % 7 == due:
                expected.append(n)
    var got = List[Int]()
    while heap.count() > 0:
        got.append(Int(heap.pop().value().seq.value))
    assert_equal(got, expected)


def test_a_pair_is_earlier_by_time_and_then_by_number() raises:
    """`before` compares the time first and the number only for equal times.
    Catches a comparison by number alone."""
    assert_true(CopyDue(1, _s(9)).before(CopyDue(2, _s(1))))
    assert_false(CopyDue(2, _s(1)).before(CopyDue(1, _s(9))))
    assert_true(CopyDue(2, _s(1)).before(CopyDue(2, _s(3))))
    assert_false(CopyDue(2, _s(3)).before(CopyDue(2, _s(3))))


def main() raises:
    test_a_run_gives_its_numbers_in_order_after_numbers_are_taken_out()
    test_a_run_that_is_emptied_starts_again()
    test_a_run_finds_the_places_of_numbers_taken_out_or_never_held()
    test_a_run_is_rebuilt_without_the_numbers_taken_out_once_they_outnumber_the_rest()
    test_a_run_with_few_numbers_taken_out_is_not_rebuilt()
    test_a_heap_gives_the_earliest_time_first_and_the_lowest_number_among_equals()
    test_a_heap_holds_one_pair_for_a_number()
    test_a_heap_takes_a_pair_out_from_any_place_and_keeps_its_order()
    test_a_pair_is_earlier_by_time_and_then_by_number()
    print("test_copier_index: PASS")
