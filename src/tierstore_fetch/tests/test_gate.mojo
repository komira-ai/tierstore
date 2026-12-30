# =============================================================================
# test_gate.mojo: the class-ordered byte gate (gate.mojo) alone, which the
# dirty-byte cap and the slots of the cell buffer pool are built on: the order
# of the classes, first come first served within a class, the head of the best
# class holding the others back, a gate with nothing taken admitting any
# request, cancelling a queued request, and the level's counters.
#
# The Rust release's gate (gate.rs and pool.rs) has no test of its own; its
# behaviour is proved there through the engine (tests/dirty_cap.rs and
# tests/single_flight.rs). These cases are new, so every line of gate.mojo
# runs, with no Rust counterpart.
# =============================================================================

from std.testing import assert_equal, assert_true

from tierstore_fetch import Class, Gate, Level


def _level(g: Gate) raises -> String:
    """The level as `used/peak/admitted/waiting/waits`."""
    return String(g.level())


def _ids(ids: List[UInt64]) raises -> String:
    var out = String()
    for i in range(len(ids)):
        out += String(ids[i]) + " "
    return out^


def test_an_empty_gate_admits_a_request_of_any_size() raises:
    """A gate with nothing taken lets a request in whatever its size, and then
    holds the next one that does not fit. Catches: a gate that refuses a
    request above its cap when nothing is taken, so the gate would stop
    every fill."""
    var g = Gate(10)
    assert_equal(g.cap(), UInt64(10))
    assert_true(g.request(1, Class.DEMAND, 100))
    assert_equal(_level(g), "100/100/100/0/0")
    assert_true(not g.request(2, Class.DEMAND, 1))
    assert_true(g.is_waiting(2))
    assert_equal(_level(g), "100/100/100/1/1")


def test_a_request_is_admitted_while_it_fits_under_the_cap() raises:
    """Requests are let in while the taken total plus the request is at most
    the cap; the first that would pass it waits, and a smaller one behind it
    waits too. Catches: a request let past the cap, or one refused that
    exactly fills it."""
    var g = Gate(10)
    assert_true(g.request(1, Class.DEMAND, 4))
    assert_true(g.request(2, Class.DEMAND, 4))
    assert_true(not g.request(3, Class.DEMAND, 4))
    assert_true(not g.request(4, Class.DEMAND, 1))
    assert_equal(_level(g), "8/8/8/2/2")
    assert_equal(_ids(g.release(4)), "3 4 ")
    assert_equal(_level(g), "9/9/13/0/2")


def test_release_lets_in_the_queued_requests_of_a_class_in_the_order_they_asked() raises:
    """Giving room back lets in the queued requests of one class first come
    first served, as many as fit, and names them in that order. Catches:
    requests of one class let in out of order, or one let in that does not
    fit."""
    var g = Gate(10)
    assert_true(g.request(1, Class.DEMAND, 10))
    assert_true(not g.request(2, Class.DEMAND, 4))
    assert_true(not g.request(3, Class.DEMAND, 4))
    assert_true(not g.request(4, Class.DEMAND, 4))
    assert_equal(_ids(g.release(10)), "2 3 ")
    assert_true(not g.is_waiting(2))
    assert_true(g.is_waiting(4))
    assert_equal(_level(g), "8/10/18/1/3")
    assert_equal(_ids(g.release(4)), "4 ")
    assert_equal(_level(g), "8/10/22/0/3")


def test_a_better_class_is_let_in_before_a_worse_one_that_asked_earlier() raises:
    """Queued requests are let in best class first: demand, then prepare, then
    background, whatever the order they asked in. Catches: classes served in
    the order the requests arrived instead of by class."""
    var g = Gate(10)
    assert_true(g.request(1, Class.DEMAND, 10))
    assert_true(not g.request(2, Class.BACKGROUND, 5))
    assert_true(not g.request(3, Class.PREPARE, 5))
    assert_true(not g.request(4, Class.DEMAND, 5))
    assert_equal(_ids(g.release(10)), "4 3 ")
    assert_true(g.is_waiting(2))
    assert_equal(_ids(g.release(5)), "2 ")


def test_a_demand_request_does_not_wait_behind_a_lower_class() raises:
    """A request of a class waits only for a waiting request of its own class
    or a better one: a demand request that fits is let in past a background
    request that waits. Catches: a demand request held up by a prepare or
    background one."""
    var g = Gate(10)
    assert_true(g.request(1, Class.DEMAND, 6))
    assert_true(not g.request(2, Class.BACKGROUND, 6))
    assert_true(not g.request(3, Class.PREPARE, 6))
    assert_true(g.request(4, Class.DEMAND, 4))
    assert_equal(_level(g), "10/10/10/2/2")


def test_a_request_waits_behind_a_waiting_request_of_its_class_or_a_better_one_even_if_it_fits() raises:
    """A request that would fit still waits when a request of its class or a
    better one is waiting: the order of asking is kept. Catches: a small
    request that overtakes a larger one of its class or better."""
    var g = Gate(10)
    assert_true(g.request(1, Class.DEMAND, 8))
    assert_true(not g.request(2, Class.PREPARE, 5))
    assert_true(not g.request(3, Class.PREPARE, 1))
    assert_true(not g.request(4, Class.BACKGROUND, 1))
    assert_true(not g.request(5, Class.DEMAND, 3))
    assert_equal(_level(g), "8/8/8/4/4")


def test_the_head_of_the_best_class_that_does_not_fit_holds_every_class_behind_it() raises:
    """When the head of the best waiting class does not fit, nothing behind it
    is let in, in its class or a worse one, though it would fit. Catches: a
    request let past a head that does not fit."""
    var g = Gate(10)
    assert_true(g.request(1, Class.DEMAND, 8))
    assert_true(not g.request(2, Class.DEMAND, 5))
    assert_true(not g.request(3, Class.DEMAND, 1))
    assert_true(not g.request(4, Class.BACKGROUND, 1))
    assert_equal(len(g.release(0)), 0)
    assert_equal(_level(g), "8/8/8/3/3")
    assert_equal(_ids(g.release(8)), "2 3 4 ")
    assert_equal(_level(g), "7/8/15/0/3")


def test_cancel_takes_a_queued_request_back_and_lets_in_the_ones_it_held_up() raises:
    """Taking back a queued head that held the others up lets in the requests
    behind it that now fit, and names them; taking back a request not queued
    does nothing. Catches: a cancelled head that still blocks the queue, or
    a cancel of an unknown request that changes the gate."""
    var g = Gate(10)
    assert_true(g.request(1, Class.DEMAND, 8))
    assert_true(not g.request(2, Class.DEMAND, 5))
    assert_true(not g.request(3, Class.DEMAND, 1))
    assert_equal(len(g.cancel(99)), 0)
    assert_equal(_level(g), "8/8/8/2/2")
    assert_equal(_ids(g.cancel(2)), "3 ")
    assert_true(not g.is_waiting(2))
    assert_true(not g.is_waiting(3))
    assert_equal(_level(g), "9/9/9/0/2")
    assert_equal(len(g.cancel(2)), 0)


def test_cancel_of_a_request_behind_the_head_leaves_the_head_waiting() raises:
    """Taking back a request that is not the head removes only it: the head
    still waits, and the level's waiting count falls by one. Catches: a
    cancel that removes the head or the wrong request."""
    var g = Gate(10)
    assert_true(g.request(1, Class.DEMAND, 8))
    assert_true(not g.request(2, Class.DEMAND, 5))
    assert_true(not g.request(3, Class.BACKGROUND, 5))
    assert_equal(len(g.cancel(3)), 0)
    assert_true(g.is_waiting(2))
    assert_true(not g.is_waiting(3))
    assert_equal(_level(g), "8/8/8/1/2")


def test_the_level_counts_what_is_taken_the_peak_the_total_and_the_waits() raises:
    """The level reports what is taken now, the most taken at once, the total
    let in, the requests waiting now and the requests that ever waited;
    giving back more than is taken leaves nothing taken and no more.
    Catches: a counter that is not updated by a request, a release or a
    grant, or a release that wraps below zero."""
    var g = Gate(10)
    assert_equal(_level(g), "0/0/0/0/0")
    assert_true(g.request(1, Class.DEMAND, 6))
    assert_equal(_level(g), "6/6/6/0/0")
    assert_true(not g.request(2, Class.DEMAND, 6))
    assert_equal(_level(g), "6/6/6/1/1")
    assert_equal(_ids(g.release(6)), "2 ")
    assert_equal(_level(g), "6/6/12/0/1")
    assert_equal(len(g.release(100)), 0)
    assert_equal(_level(g), "0/6/12/0/1")


def test_a_level_compares_by_value_and_prints_its_five_counters() raises:
    """A level equals one with the same five counters and differs when any one
    differs, and prints them as used/peak/admitted/waiting/waits. Catches: a
    comparison that ignores a counter, or a print in another order."""
    var l = Level(1, 2, 3, 4, 5)
    assert_true(l == Level(1, 2, 3, 4, 5))
    assert_true(l != Level(0, 2, 3, 4, 5))
    assert_true(l != Level(1, 0, 3, 4, 5))
    assert_true(l != Level(1, 2, 0, 4, 5))
    assert_true(l != Level(1, 2, 3, 0, 5))
    assert_true(l != Level(1, 2, 3, 4, 0))
    assert_equal(String(l), "1/2/3/4/5")


def main() raises:
    test_an_empty_gate_admits_a_request_of_any_size()
    print("test_an_empty_gate_admits_a_request_of_any_size: PASS")
    test_a_request_is_admitted_while_it_fits_under_the_cap()
    print("test_a_request_is_admitted_while_it_fits_under_the_cap: PASS")
    test_release_lets_in_the_queued_requests_of_a_class_in_the_order_they_asked()
    print("test_release_lets_in_the_queued_requests_of_a_class_in_the_order_they_asked: PASS")
    test_a_better_class_is_let_in_before_a_worse_one_that_asked_earlier()
    print("test_a_better_class_is_let_in_before_a_worse_one_that_asked_earlier: PASS")
    test_a_demand_request_does_not_wait_behind_a_lower_class()
    print("test_a_demand_request_does_not_wait_behind_a_lower_class: PASS")
    test_a_request_waits_behind_a_waiting_request_of_its_class_or_a_better_one_even_if_it_fits()
    print("test_a_request_waits_behind_a_waiting_request_of_its_class_or_a_better_one_even_if_it_fits: PASS")
    test_the_head_of_the_best_class_that_does_not_fit_holds_every_class_behind_it()
    print("test_the_head_of_the_best_class_that_does_not_fit_holds_every_class_behind_it: PASS")
    test_cancel_takes_a_queued_request_back_and_lets_in_the_ones_it_held_up()
    print("test_cancel_takes_a_queued_request_back_and_lets_in_the_ones_it_held_up: PASS")
    test_cancel_of_a_request_behind_the_head_leaves_the_head_waiting()
    print("test_cancel_of_a_request_behind_the_head_leaves_the_head_waiting: PASS")
    test_the_level_counts_what_is_taken_the_peak_the_total_and_the_waits()
    print("test_the_level_counts_what_is_taken_the_peak_the_total_and_the_waits: PASS")
    test_a_level_compares_by_value_and_prints_its_five_counters()
    print("test_a_level_compares_by_value_and_prints_its_five_counters: PASS")
