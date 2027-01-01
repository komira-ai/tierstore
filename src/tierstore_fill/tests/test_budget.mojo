# =============================================================================
# test_budget.mojo: the fill's budget: a fixed number of permits, handed out
# by class, the oldest of a class first, never to an asker that did not wait
# its turn.
# =============================================================================

from std.testing import assert_equal, assert_true

from tierstore_fetch import Charge, Class, DeviceRef, NodeId, Observation, Permit
from tierstore_fill import FillBudget


def _charge(class_: Class, parts: UInt32 = 1) -> Charge:
    return Charge(class_, parts, List[DeviceRef](), Optional[NodeId]())


def test_permits_are_given_while_they_are_free() raises:
    """A budget of two gives two permits, refuses the third asker, and gives
    it a permit once one is given back. Catches: a budget that gives more
    permits than it has, or none after a release."""
    var budget = FillBudget(2)
    var first = budget.acquire(1, _charge(Class.DEMAND))
    var second = budget.acquire(2, _charge(Class.DEMAND))
    assert_true(first and second)
    assert_equal(budget.free(), 0)
    assert_true(not budget.acquire(3, _charge(Class.DEMAND)))
    assert_equal(budget.waiting(), 1)
    budget.release(first.value())
    var third = budget.acquire(3, _charge(Class.DEMAND))
    assert_true(third)
    assert_equal(budget.waiting(), 0)
    assert_true(third.value().id != second.value().id)


def test_the_best_class_waiting_goes_first_and_the_oldest_of_a_class() raises:
    """Of the askers that wait, a permit given back goes to demand, then
    prepare, then background, the oldest of a class first; an asker that is
    not first is refused however often it asks. Catches: a FIFO that lets a
    background part pass a demand part."""
    var budget = FillBudget(1)
    var held = budget.acquire(1, _charge(Class.BACKGROUND)).value()
    assert_true(not budget.acquire(2, _charge(Class.BACKGROUND)))
    assert_true(not budget.acquire(3, _charge(Class.BACKGROUND)))
    assert_true(not budget.acquire(4, _charge(Class.PREPARE)))
    assert_true(not budget.acquire(5, _charge(Class.DEMAND)))
    budget.release(held)
    assert_true(not budget.acquire(2, _charge(Class.BACKGROUND)))
    assert_true(not budget.acquire(4, _charge(Class.PREPARE)))
    var demand = budget.acquire(5, _charge(Class.DEMAND)).value()
    budget.release(demand)
    assert_true(not budget.acquire(2, _charge(Class.BACKGROUND)))
    var prepare = budget.acquire(4, _charge(Class.PREPARE)).value()
    budget.release(prepare)
    assert_true(not budget.acquire(3, _charge(Class.BACKGROUND)))
    var oldest = budget.acquire(2, _charge(Class.BACKGROUND)).value()
    budget.release(oldest)
    assert_true(budget.acquire(3, _charge(Class.BACKGROUND)))


def test_a_new_asker_finds_no_permit_while_another_waits() raises:
    """Permits free go to the asker that waits, not to a newcomer; a part of
    two permits that does not fit keeps the head of the queue. Catches: a
    newcomer that passes a waiting part."""
    var budget = FillBudget(2)
    var one = budget.acquire(1, _charge(Class.DEMAND)).value()
    assert_true(not budget.acquire(2, _charge(Class.DEMAND, 2)))
    assert_true(not budget.acquire(3, _charge(Class.DEMAND)))
    assert_equal(budget.free(), 1)
    budget.release(one)
    assert_equal(budget.free(), 2)
    assert_true(not budget.acquire(3, _charge(Class.DEMAND)))
    var both = budget.acquire(2, _charge(Class.DEMAND, 2)).value()
    assert_equal(both.count, UInt32(2))
    assert_equal(budget.free(), 0)


def test_a_charge_is_never_more_than_the_whole_budget() raises:
    """A part charged more permits than the budget has takes them all (it
    could never be granted else), and a budget of none has one. Catches: a
    degraded read that waits for permits that do not exist."""
    var budget = FillBudget(2)
    var all = budget.acquire(1, _charge(Class.DEMAND, 5)).value()
    assert_equal(all.count, UInt32(2))
    budget.release(all)
    assert_equal(budget.free(), 2)
    assert_equal(FillBudget(0).total(), 1)
    budget.release(all)
    assert_equal(budget.free(), 2)


def test_the_part_size_is_the_design_size_of_the_size_class() raises:
    """32 MiB for a pack up to 512 MiB, 64 MiB above, and for the quantum of
    the class queues (`UInt64.MAX`). Catches: a part size of another class."""
    var budget = FillBudget(1)
    var mib = UInt64(1) << 20
    assert_equal(budget.part_size(0), 32 * mib)
    assert_equal(budget.part_size(512 * mib), 32 * mib)
    assert_equal(budget.part_size(512 * mib + 1), 64 * mib)
    assert_equal(budget.part_size(UInt64.MAX), 64 * mib)


def main() raises:
    test_permits_are_given_while_they_are_free()
    test_the_best_class_waiting_goes_first_and_the_oldest_of_a_class()
    test_a_new_asker_finds_no_permit_while_another_waits()
    test_a_charge_is_never_more_than_the_whole_budget()
    test_the_part_size_is_the_design_size_of_the_size_class()
