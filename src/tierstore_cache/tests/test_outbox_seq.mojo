"""`OutboxSeq` and `OrderGroup` order and print as the Rust release's."""

from std.testing import assert_equal, assert_false, assert_true

from tierstore_cache.outbox_seq import OrderGroup, OutboxSeq


def test_sequence_numbers_order_by_value_and_zero_is_before_every_record() raises:
    """Catches a comparison that is not by value, or a ZERO that is not 0."""
    assert_true(OutboxSeq.ZERO < OutboxSeq(1))
    assert_true(OutboxSeq(2) > OutboxSeq(1))
    assert_true(OutboxSeq(2) >= OutboxSeq(2))
    assert_true(OutboxSeq(2) <= OutboxSeq(2))
    assert_false(OutboxSeq(2) != OutboxSeq(2))
    assert_equal(OutboxSeq(1).next().value, UInt64(2))
    assert_equal(String(OutboxSeq(7)), "Seq(7)")


def test_order_groups_order_by_name() raises:
    """Catches a comparison that is not by name."""
    var a = OrderGroup("order:a")
    var b = OrderGroup("prefix:a/")
    assert_true(a < b)
    assert_true(b > a)
    assert_true(a <= a.copy())
    assert_true(b >= b.copy())
    assert_true(a == OrderGroup("order:a"))
    assert_true(a != b)
    assert_equal(String(b), "prefix:a/")


def main() raises:
    test_sequence_numbers_order_by_value_and_zero_is_before_every_record()
    test_order_groups_order_by_name()
    print("test_outbox_seq: PASS")
