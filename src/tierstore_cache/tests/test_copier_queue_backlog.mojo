# =============================================================================
# test_copier_queue_backlog.mojo: the copier's queue with many records, which
# the Rust queue (crates/tierstore/src/outbox_copier/queue.rs) holds in
# BTreeMaps and BTreeSets: a backlog drains in sequence order whatever the order
# its records pass in, a place freed by a key, a group or a record is reused,
# and a record taken out from the middle of a key's records, of the records
# waiting for a retry or of the records kept leaves the rest as they were.
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true
from tstr_codec import TreeDigest
from tierstore_cache.outbox_seq import OrderGroup, OutboxSeq

from tierstore_cache.copier_copy import AttemptEnd
from tierstore_cache.copier_error import COPY_ERR_UNAVAILABLE, CopyError
from tierstore_cache.copier_queue import CopyQueue
from tierstore_cache.copier_values import (
    BarrierHold,
    BarrierScope,
    CopyAction,
    CopyRecord,
    CopyWriteMode,
    KeptWhy,
    Passed,
    PutRecord,
)

comptime MIN = UInt64(1000)
comptime MAX = UInt64(60_000)


def _s(n: Int) -> OutboxSeq:
    return OutboxSeq(UInt64(n))


def _put(n: Int, key: String, group: String) -> CopyRecord:
    """A create-only put of `key` numbered `n` in the group `group`."""
    var body = PutRecord(CopyWriteMode.create(), 1, TreeDigest.of(String("x").as_bytes()))
    return CopyRecord(_s(n), key, OrderGroup(group), CopyAction.put(body), 0)


def _delete(n: Int, key: String, group: String) -> CopyRecord:
    return CopyRecord(_s(n), key, OrderGroup(group), CopyAction.delete(), 0)


def _seqs(records: List[CopyRecord]) -> List[Int]:
    var out = List[Int]()
    for i in range(len(records)):
        out.append(Int(records[i].seq.value))
    return out^


def _created() -> AttemptEnd:
    return AttemptEnd.passed(Passed.created())


def _retry() -> AttemptEnd:
    return AttemptEnd.retry(CopyError(COPY_ERR_UNAVAILABLE, "down"))


def _hold(held: Optional[BarrierHold]) -> String:
    """`kept`, `waiting` or `none`."""
    if not held:
        return String("none")
    return String("kept") if held.value().is_kept() else String("waiting")


def _none() -> Optional[String]:
    return Optional[String]()


def test_a_backlog_of_many_records_drains_in_sequence_order() raises:
    """2400 records of 40 keys in 3 groups drain 40 at a time: each round
    starts its records in sequence order, a record only after the one before it
    of its key has passed, and the groups' watermarks stand before their first
    record that has not passed; at the end every record has passed in the order
    it was started in, and the queue and its barriers are clear.
    Catches a start out of order, a record of a key started before the one
    before it passed, a watermark over a record not passed, and a record
    lost or passed twice in a long drain."""
    var total = 2400
    var queue = CopyQueue(total)
    for n in range(1, total + 1):
        queue.commit(_put(n, String("key") + String(n % 40), String("g") + String(n % 3)))
    assert_equal(queue.unpassed(), total)
    var last = List[Int](length=40, fill=0)
    var rounds = 0
    var passed_in_order = 0
    while queue.unpassed() > 0:
        var started = queue.start(0, 64)
        assert_equal(len(started), 40)
        var before = 0
        for i in range(len(started)):
            var n = Int(started[i].seq.value)
            assert_true(n > before, "a round starts in sequence order")
            before = n
            var behind = n - 40 if n > 40 else 0
            assert_equal(last[n % 40], behind, "the record before it of its key passed first")
        for i in range(len(started)):
            queue.finish(started[i].seq, _created(), 0, MIN, MAX)
            last[Int(started[i].seq.value) % 40] = Int(started[i].seq.value)
        rounds += 1
        if rounds == 1:
            assert_equal(queue.watermark(OrderGroup("g0")), _s(41))
            assert_equal(queue.watermark(OrderGroup("g1")), _s(42))
            assert_equal(queue.watermark(OrderGroup("g2")), _s(40))
            assert_equal(_hold(queue.hold(BarrierScope.every(), _none(), _s(total))), "waiting")
        passed_in_order += len(started)
    assert_equal(rounds, 60)
    assert_equal(passed_in_order, total)
    assert_equal(queue.counts().created, UInt64(total))
    assert_equal(queue.watermark(OrderGroup("g1")), _s(total))
    assert_equal(_hold(queue.hold(BarrierScope.every(), _none(), _s(total))), "none")
    var passed = queue.take_passed()
    assert_equal(len(passed), total)
    for i in range(40):
        assert_equal(passed[i].seq, _s(i + 1))
    assert_equal(len(queue.start(MAX, 64)), 0)


def test_records_that_pass_in_the_reverse_or_the_odd_even_order_leave_the_watermark_right() raises:
    """Of 200 records in flight that pass from the last to the first, the
    watermark stays at 0 and the barrier waits until the first passes, when the
    watermark is the last number; of 100 that pass the even ones first and then
    the odd ones in order, the watermark follows the first that has not
    passed.
    Catches a watermark or a barrier that looks at a record that passed, and
    an index that loses its first record when the records behind it go."""
    var queue = CopyQueue(200)
    for n in range(1, 201):
        queue.commit(_put(n, String("k") + String(n), "g"))
    assert_equal(len(queue.start(0, 200)), 200)
    for n in range(200, 1, -1):
        queue.finish(_s(n), _created(), 0, MIN, MAX)
        assert_equal(queue.watermark(OrderGroup("g")), _s(0))
        assert_equal(queue.waits(BarrierScope.every(), _none(), _s(200)).unpassed, n - 1)
    assert_equal(_hold(queue.hold(BarrierScope.every(), _none(), _s(200))), "waiting")
    assert_equal(queue.waits(BarrierScope.group(OrderGroup("g")), _none(), _s(200)).unpassed, 1)
    queue.finish(_s(1), _created(), 0, MIN, MAX)
    assert_equal(queue.watermark(OrderGroup("g")), _s(200))
    assert_equal(_hold(queue.hold(BarrierScope.every(), _none(), _s(200))), "none")
    assert_equal(queue.unpassed(), 0)
    var passed = queue.take_passed()
    assert_equal(len(passed), 200)
    assert_equal(passed[0].seq, _s(200))
    assert_equal(passed[199].seq, _s(1))

    var evens = CopyQueue(100)
    for n in range(1, 101):
        evens.commit(_put(n, String("k") + String(n), "g"))
    assert_equal(len(evens.start(0, 100)), 100)
    for n in range(2, 101, 2):
        evens.finish(_s(n), _created(), 0, MIN, MAX)
    assert_equal(evens.watermark(OrderGroup("g")), _s(0))
    assert_equal(evens.waits(BarrierScope.every(), _none(), _s(100)).unpassed, 50)
    for n in range(1, 99, 2):
        evens.finish(_s(n), _created(), 0, MIN, MAX)
        assert_equal(evens.watermark(OrderGroup("g")), _s(n + 1))
    evens.finish(_s(99), _created(), 0, MIN, MAX)
    assert_equal(evens.watermark(OrderGroup("g")), _s(100))
    assert_equal(evens.unpassed(), 0)


def test_the_records_of_a_key_go_on_after_records_in_the_middle_of_its_chain_are_lost() raises:
    """Of 60 records of one key, with the first in flight, 39 in the middle
    are lost: the next to start is the 41st when the first passes, and a retry
    of it is cancelled by a delete committed behind it, which cancels the
    records waiting before it: the counts are exact.
    Catches a chain whose first record is wrong after records in its middle
    are taken out, and a delete that does not see the records behind its
    key's first."""
    var queue = CopyQueue(100)
    for n in range(1, 61):
        queue.commit(_put(n, "a", "g"))
    assert_equal(_seqs(queue.start(0, 16)), [1])
    for n in range(2, 41):
        assert_true(queue.lose(_s(n)))
    queue.finish(_s(1), _created(), 0, MIN, MAX)
    assert_equal(_seqs(queue.start(0, 16)), [41])
    queue.commit(_delete(61, "a", "g"))
    assert_equal(queue.counts().cancelled, UInt64(19))
    queue.finish(_s(41), _retry(), 0, MIN, MAX)
    var counts = queue.counts()
    assert_equal(counts.lost, UInt64(39))
    assert_equal(counts.cancelled, UInt64(20))
    assert_equal(counts.created, UInt64(1))
    assert_equal(counts.failed_attempts, UInt64(1))
    assert_equal(queue.unpassed(), 1)
    assert_false(Bool(queue.next_due()))
    assert_equal(_seqs(queue.start(0, 16)), [61])


def test_a_key_and_a_group_that_have_passed_start_again_in_the_place_they_left() raises:
    """Ten records of ten keys in ten groups pass; ten more of the same keys
    and groups, in the other order, are taken: each starts, each group's
    watermark is before its record, a group that has no record has the last
    number as its watermark, and five records of new keys and groups go on
    beside them.
    Catches a key or a group that keeps the records of its earlier life, and a
    place freed that is used for two names."""
    var queue = CopyQueue(30)
    for n in range(1, 11):
        queue.commit(_put(n, String("k") + String(n), String("g") + String(n)))
    assert_equal(len(queue.start(0, 16)), 10)
    for n in range(1, 11):
        queue.finish(_s(n), _created(), 0, MIN, MAX)
    assert_equal(queue.unpassed(), 0)
    assert_equal(queue.watermark(OrderGroup("g1")), _s(10))
    for n in range(11, 21):
        var of = 21 - n
        queue.commit(_put(n, String("k") + String(of), String("g") + String(of)))
    assert_equal(queue.watermark(OrderGroup("g10")), _s(10))
    assert_equal(queue.watermark(OrderGroup("g1")), _s(19))
    assert_equal(_seqs(queue.start(0, 16)), [11, 12, 13, 14, 15, 16, 17, 18, 19, 20])
    for n in range(21, 26):
        queue.commit(_put(n, String("new") + String(n), String("fresh") + String(n)))
    assert_equal(queue.watermark(OrderGroup("fresh21")), _s(20))
    assert_equal(queue.watermark(OrderGroup("g11")), _s(25))
    assert_equal(queue.unpassed(), 15)
    assert_equal(_seqs(queue.start(0, 16)), [21, 22, 23, 24, 25])
    for n in range(11, 26):
        queue.finish(_s(n), _created(), 0, MIN, MAX)
    assert_equal(queue.unpassed(), 0)
    assert_equal(queue.watermark(OrderGroup("g10")), _s(25))
    assert_equal(queue.watermark(OrderGroup("fresh25")), _s(25))


def test_records_kept_in_any_order_are_listed_in_sequence_order_and_dropped_from_any_place() raises:
    """Records kept for the operator in the order 4, 2, 5, 1 are listed as 1, 2,
    4, 5; a barrier holds on them; dropping one from the middle, the last and
    the first leaves the others listed in order.
    Catches a list of the kept in the order they were kept in, and a drop that
    takes another record out."""
    var queue = CopyQueue(10)
    for n in range(1, 6):
        queue.commit(_put(n, String("k") + String(n), "g"))
    assert_equal(len(queue.start(0, 16)), 5)
    var order: List[Int] = [4, 2, 5, 1]
    for i in range(len(order)):
        queue.finish(_s(order[i]), AttemptEnd.kept(KeptWhy.conflict()), 0, MIN, MAX)
    var listed = List[Int]()
    var kept = queue.kept()
    for i in range(len(kept)):
        listed.append(Int(kept[i].seq.value))
    assert_equal(listed, [1, 2, 4, 5])
    assert_equal(_hold(queue.hold(BarrierScope.every(), _none(), _s(5))), "kept")
    assert_equal(queue.waits(BarrierScope.every(), _none(), _s(5)).kept[2].seq, _s(4))
    assert_equal(queue.drop_kept(_s(2)).seq, _s(2))
    assert_equal(queue.drop_kept(_s(5)).seq, _s(5))
    assert_equal(queue.drop_kept(_s(1)).seq, _s(1))
    var rest = queue.kept()
    assert_equal(len(rest), 1)
    assert_equal(rest[0].seq, _s(4))
    assert_equal(queue.counts().dropped, UInt64(3))
    assert_equal(queue.unpassed(), 2)


def test_records_that_wait_for_a_retry_start_by_their_time_whichever_is_lost() raises:
    """Six records that fail at different times wait for their retries; the
    earliest, and one in the middle, are lost: `next_due` is the time of the
    earliest that remains, and the records start by their times and, for those
    due together, by number.
    Catches a lost record that still starts, and a retry that starts before
    its time or after one due later."""
    var queue = CopyQueue(10)
    for n in range(1, 7):
        queue.commit(_put(n, String("k") + String(n), "g"))
    assert_equal(len(queue.start(0, 16)), 6)
    for n in range(1, 7):
        queue.finish(_s(n), _retry(), UInt64(70 - 10 * n), MIN, MAX)
    assert_equal(queue.next_due().value(), UInt64(1010))
    assert_true(queue.lose(_s(6)))
    assert_equal(queue.next_due().value(), UInt64(1020))
    assert_true(queue.lose(_s(3)))
    assert_equal(len(queue.start(1019, 16)), 0)
    assert_equal(_seqs(queue.start(1030, 16)), [4, 5])
    assert_equal(queue.next_due().value(), UInt64(1050))
    queue.finish(_s(4), _created(), 1030, MIN, MAX)
    queue.finish(_s(5), _created(), 1030, MIN, MAX)
    assert_equal(_seqs(queue.start(1060, 16)), [1, 2])
    assert_false(Bool(queue.next_due()))


def main() raises:
    test_a_backlog_of_many_records_drains_in_sequence_order()
    test_records_that_pass_in_the_reverse_or_the_odd_even_order_leave_the_watermark_right()
    test_the_records_of_a_key_go_on_after_records_in_the_middle_of_its_chain_are_lost()
    test_a_key_and_a_group_that_have_passed_start_again_in_the_place_they_left()
    test_records_kept_in_any_order_are_listed_in_sequence_order_and_dropped_from_any_place()
    test_records_that_wait_for_a_retry_start_by_their_time_whichever_is_lost()
    print("test_copier_queue_backlog: PASS")
