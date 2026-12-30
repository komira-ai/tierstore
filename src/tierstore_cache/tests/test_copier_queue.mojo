# =============================================================================
# test_copier_queue.mojo: the copier's queue on its own: what it refuses, what a
# delete cancels, and when a retry may start, with the time given by the test.
#
# Ports crates/tierstore/src/outbox_copier/queue_tests.rs, one test for one
# with the same names (prefixed test_) and every assertion, and the test of
# `retry_delay` of crates/tierstore/src/entry_reconciler_tests.rs
# (`the_delay_of_a_failing_item_doubles_to_the_longest`), which the queue's
# retry times are made with. The time is the test's: a number of milliseconds
# given to `start` and `finish`.
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true
from tstr_codec import TreeDigest
from tierstore_cache.outbox_seq import OrderGroup, OutboxSeq

from tierstore_cache.copier_copy import AttemptEnd
from tierstore_cache.copier_error import (
    COPY_ERR_CONFLICT,
    COPY_ERR_DENIED,
    COPY_ERR_FULL,
    COPY_ERR_NOT_FOUND,
    COPY_ERR_OTHER,
    COPY_ERR_SLOW_DOWN,
    COPY_ERR_UNAVAILABLE,
    CopyError,
)
from tierstore_cache.copier_failure import CopyFailure
from tierstore_cache.copier_queue import CopyQueue, copier_retry_delay_ms
from tierstore_cache.copier_values import (
    BarrierHold,
    BarrierScope,
    BarrierWaits,
    CopyAction,
    CopyRecord,
    CopyWriteMode,
    KeptRecord,
    KeptWhy,
    Passed,
    PassedRecord,
    PutRecord,
)

comptime MIN = UInt64(1000)
comptime MAX = UInt64(60_000)


def _s(n: Int) -> OutboxSeq:
    return OutboxSeq(UInt64(n))


def _record(n: Int, key: String, group: String, var action: CopyAction) -> CopyRecord:
    return CopyRecord(_s(n), key, OrderGroup(group), action^, 0)


def _put(n: Int, key: String) -> CopyRecord:
    """A create-only put of `key` in group `g`."""
    var body = PutRecord(CopyWriteMode.create(), 1, TreeDigest.of(String("x").as_bytes()))
    return _record(n, key, "g", CopyAction.put(body))


def _put_in(n: Int, key: String, group: String) -> CopyRecord:
    """A put of `key` numbered `n` in the group `group`."""
    var body = PutRecord(CopyWriteMode.create(), 1, TreeDigest.of(String("x").as_bytes()))
    return _record(n, key, group, CopyAction.put(body))


def _delete(n: Int, key: String) -> CopyRecord:
    return _record(n, key, "g", CopyAction.delete())


def _seqs(records: List[CopyRecord]) -> List[Int]:
    var out = List[Int]()
    for i in range(len(records)):
        out.append(Int(records[i].seq.value))
    return out^


def _retry() -> AttemptEnd:
    return AttemptEnd.retry(CopyError(COPY_ERR_UNAVAILABLE, "down"))


def _done(how: Passed) -> AttemptEnd:
    return AttemptEnd.passed(how)


def _kept_conflict() -> AttemptEnd:
    return AttemptEnd.kept(KeptWhy.conflict())


def _g() -> OrderGroup:
    return OrderGroup("g")


def _scope(group: String) -> BarrierScope:
    return BarrierScope.group(OrderGroup(group))


def _refusal(mut queue: CopyQueue, var record: CopyRecord) -> String:
    """The text of the error the queue refuses `record` with."""
    try:
        queue.commit(record^)
    except e:
        return String(e)
    return String("taken")


def _drop_refusal(mut queue: CopyQueue, seq: Int) -> String:
    """The text of the error the queue refuses to drop record `seq` with."""
    try:
        _ = queue.drop_kept(_s(seq))
    except e:
        return String(e)
    return String("dropped")


def _hold(held: Optional[BarrierHold]) -> String:
    """`kept`, `waiting` or `none`."""
    if not held:
        return String("none")
    return String("kept") if held.value().is_kept() else String("waiting")


def _none() -> Optional[String]:
    return Optional[String]()


def _some(key: String) -> Optional[String]:
    return Optional[String](key)


def test_a_record_not_after_the_last_is_refused() raises:
    """A record whose number is not after the last one taken is refused, and
    named in the error; nothing is taken.
    Catches a record taken out of order, which would break the sequence order
    the copier copies in, and an error that does not name the record."""
    var queue = CopyQueue(10)
    assert_equal(
        _refusal(queue, _put(0, "k")), "record Seq(0) of k is not after the last record committed, Seq(0)"
    )
    queue.commit(_put(2, "k"))
    for seq in [1, 2]:
        assert_equal(
            _refusal(queue, _put(seq, "j")),
            String("record Seq(", seq, ") of j is not after the last record committed, Seq(2)"),
        )
    assert_equal(queue.unpassed(), 1)


def test_a_record_past_max_records_is_refused_until_one_passes() raises:
    """The queue holds at most `max_records` records, kept ones included; a
    record that passes makes room.
    Catches a bound that lets the queue grow, a kept record that frees its
    place, and a place that is not freed when a record passes."""
    var queue = CopyQueue(2)
    queue.commit(_put(1, "a"))
    queue.commit(_put(2, "b"))
    assert_equal(
        _refusal(queue, _put(3, "c")),
        "the copier holds 2 records that have not passed; record Seq(3) of c is refused",
    )
    assert_equal(_seqs(queue.start(0, 16)), [1, 2])
    queue.finish(_s(1), _kept_conflict(), 0, MIN, MAX)
    assert_true(_refusal(queue, _put(3, "c")) != "taken")
    queue.finish(_s(2), _done(Passed.created()), 0, MIN, MAX)
    queue.commit(_put(3, "c"))
    assert_equal(queue.unpassed(), 2)


def test_a_delete_does_not_cancel_a_record_in_flight_or_kept() raises:
    """A delete cancels its key's waiting records, but not one in flight or
    kept: it waits behind those, and a later delete of the key cancels it in
    turn.
    Catches a delete that cancels a copy already sent, or a record the
    operator has yet to look at."""
    var queue = CopyQueue(10)
    queue.commit(_put(1, "k"))
    assert_equal(_seqs(queue.start(0, 16)), [1])
    queue.commit(_put(2, "k"))
    queue.commit(_delete(3, "k"))
    assert_equal(queue.counts().cancelled, 1)
    assert_equal(len(queue.start(0, 16)), 0)

    queue.finish(_s(1), _kept_conflict(), 0, MIN, MAX)
    assert_equal(len(queue.start(0, 16)), 0)
    queue.commit(_delete(4, "k"))
    assert_equal(queue.counts().cancelled, 2)
    var kept: List[KeptRecord] = [KeptRecord(_s(1), "k", KeptWhy.conflict())]
    assert_equal(queue.kept(), kept)
    assert_equal(queue.unpassed(), 2)
    assert_equal(queue.watermark(_g()), OutboxSeq.ZERO)


def test_a_retry_waits_its_time_and_a_delete_cancels_it_while_it_waits() raises:
    """A record whose attempt failed waits `retry_min`, then twice that, up to
    `retry_max`; a delete of its key cancels it while it waits, and the delete
    starts at once.
    Catches a retry that starts early, a wait that does not double, and a
    delete that leaves the waiting record to be sent after it."""
    var queue = CopyQueue(10)
    queue.commit(_put(1, "k"))
    assert_equal(_seqs(queue.start(0, 16)), [1])
    queue.finish(_s(1), _retry(), 0, MIN, MAX)
    assert_equal(queue.next_due().value(), UInt64(1000))
    assert_equal(len(queue.start(999, 16)), 0)
    assert_equal(_seqs(queue.start(1000, 16)), [1])
    queue.finish(_s(1), _retry(), 1000, MIN, MAX)
    assert_equal(queue.next_due().value(), UInt64(3000))
    assert_equal(queue.counts().failed_attempts, 2)

    queue.commit(_delete(2, "k"))
    assert_false(Bool(queue.next_due()))
    assert_equal(_seqs(queue.start(0, 16)), [2])
    assert_equal(queue.counts().cancelled, 1)


def test_the_end_of_an_attempt_not_in_flight_changes_nothing() raises:
    """The end of an attempt for a record that is not in flight (unknown, or
    not started) changes nothing.
    Catches a stray end that passes a record that was never sent."""
    var queue = CopyQueue(10)
    queue.finish(_s(7), _done(Passed.created()), 0, MIN, MAX)
    queue.commit(_put(1, "k"))
    queue.finish(_s(1), _done(Passed.created()), 0, MIN, MAX)
    assert_equal(queue.unpassed(), 1)
    assert_equal(_seqs(queue.start(0, 1)), [1])


def test_records_start_in_sequence_order_one_per_key_up_to_the_parallel_limit() raises:
    """At most `parallel` records are in flight, the lowest numbers first; a
    key's second record starts only after its first has passed.
    Catches two records of one key in flight at once, and a limit that is not
    kept."""
    var queue = CopyQueue(10)
    queue.commit(_put(1, "a"))
    queue.commit(_put(2, "a"))
    queue.commit(_put(3, "b"))
    queue.commit(_put(4, "c"))
    assert_equal(_seqs(queue.start(0, 2)), [1, 3])
    assert_equal(len(queue.start(0, 2)), 0)
    queue.finish(_s(1), _done(Passed.same()), 0, MIN, MAX)
    assert_equal(_seqs(queue.start(0, 2)), [2])
    queue.finish(_s(3), _done(Passed.created()), 0, MIN, MAX)
    assert_equal(_seqs(queue.start(0, 2)), [4])


def test_the_watermark_of_a_group_is_before_its_first_unpassed_record() raises:
    """The watermark of a group is the number before its first record that has
    not passed, or the last number committed when none is left.
    Catches a watermark that moves over a gap, or that is stuck after the last
    record of its group passed."""
    var queue = CopyQueue(10)
    var g = _g()
    var h = OrderGroup("h")
    assert_equal(queue.watermark(g), OutboxSeq.ZERO)
    queue.commit(_put(1, "a"))
    queue.commit(_put_in(2, "b", "h"))
    queue.commit(_put(3, "c"))
    assert_equal(queue.watermark(g), _s(0))
    assert_equal(queue.watermark(h), _s(1))
    assert_equal(_seqs(queue.start(0, 16)), [1, 2, 3])
    queue.finish(_s(3), _done(Passed.created()), 0, MIN, MAX)
    assert_equal(queue.watermark(g), _s(0))
    queue.finish(_s(1), _done(Passed.created()), 0, MIN, MAX)
    assert_equal(queue.watermark(g), _s(3))
    assert_equal(queue.watermark(h), _s(1))
    queue.finish(_s(2), _done(Passed.deleted()), 0, MIN, MAX)
    assert_equal(queue.watermark(h), _s(3))
    assert_equal(queue.counts().deleted, 1)


def test_a_lost_record_passes_as_lost_unless_its_copy_is_in_flight() raises:
    """A record the node lost passes as lost and is never started, whether it
    waits for its first attempt or for a retry; one in flight, or one not
    held, is not lost.
    Catches a lost record that is sent, and a copy in flight that is passed
    under the feet of its attempt."""
    var queue = CopyQueue(10)
    queue.commit(_put(1, "a"))
    queue.commit(_put(2, "b"))
    queue.commit(_put(3, "c"))
    assert_equal(_seqs(queue.start(0, 2)), [1, 2])
    queue.finish(_s(2), _retry(), 0, MIN, MAX)
    assert_false(queue.lose(_s(1)))
    assert_true(queue.lose(_s(2)))
    assert_true(queue.lose(_s(3)))
    assert_false(queue.lose(_s(3)))
    assert_false(queue.lose(_s(9)))
    assert_false(Bool(queue.next_due()))
    assert_equal(len(queue.start(MAX, 16)), 0)
    var passed: List[PassedRecord] = [PassedRecord(_s(2), Passed.lost()), PassedRecord(_s(3), Passed.lost())]
    assert_equal(queue.take_passed(), passed)
    assert_equal(len(queue.take_passed()), 0)
    assert_equal(queue.counts().lost, 2)
    assert_equal(queue.unpassed(), 1)


def test_the_upstream_refuses_from_a_failed_attempt_until_one_is_answered() raises:
    """The upstream refuses the copies from an attempt that fails for a reason
    that can pass until one ends with the upstream's answer: a copy made or
    found the same, or a record kept for an answer that will not change. A
    body that does not read back is not the upstream's answer.
    Catches a refusal state that outlives the upstream's recovery, and one
    that a body of the node's own failing sets or clears."""
    var queue = CopyQueue(10)
    assert_false(queue.refusing())
    queue.commit(_put(1, "a"))
    queue.commit(_put(2, "b"))
    queue.commit(_put(3, "c"))
    queue.commit(_put(4, "d"))
    assert_equal(_seqs(queue.start(0, 16)), [1, 2, 3, 4])
    queue.finish(_s(1), _retry(), 0, MIN, MAX)
    assert_true(queue.refusing())
    var unread = KeptWhy.read_back(CopyError(COPY_ERR_OTHER, "short"))
    queue.finish(_s(2), AttemptEnd.kept(unread^), 0, MIN, MAX)
    assert_true(queue.refusing(), "a body that does not read back")
    queue.finish(_s(3), _kept_conflict(), 0, MIN, MAX)
    assert_false(queue.refusing(), "a conflict is the upstream's answer")
    assert_equal(_seqs(queue.start(1000, 16)), [1])
    queue.finish(_s(1), _retry(), 1000, MIN, MAX)
    assert_true(queue.refusing())
    queue.finish(_s(4), _done(Passed.created()), 1000, MIN, MAX)
    assert_false(queue.refusing())


def test_a_barrier_is_held_by_the_records_of_its_group_and_its_key_up_to_its_number() raises:
    """5.2 and 5.3: a barrier numbered `n` is held by the records of its group,
    or by every record, and by those of its own key in any group, numbered up
    to `n`, and by none after it; a kept record among them holds it as kept,
    and the count names every one that has not passed.
    Catches a barrier held by a record committed after it, one that is not held
    by a record of its own key in another group, and a kept record taken for
    one that is only waiting."""
    var queue = CopyQueue(10)
    assert_equal(queue.last(), OutboxSeq.ZERO)
    queue.commit(_put_in(1, "k1", "g"))
    queue.commit(_put_in(2, "k2", "h"))
    queue.commit(_put_in(3, "k3", "g"))
    assert_equal(queue.last(), _s(3))
    var g = _scope("g")
    var h = _scope("h")
    var every = BarrierScope.every()
    assert_equal(_hold(queue.hold(g, _none(), _s(3))), "waiting")
    assert_equal(_hold(queue.hold(g, _none(), OutboxSeq.ZERO)), "none")
    assert_equal(_hold(queue.hold(_scope("none"), _none(), _s(3))), "none")
    assert_equal(_hold(queue.hold(_scope("none"), _some("k2"), _s(3))), "waiting")
    assert_equal(_hold(queue.hold(_scope("none"), _some("k2"), _s(1))), "none")
    assert_equal(_hold(queue.hold(_scope("none"), _some("absent"), _s(3))), "none")
    assert_equal(_hold(queue.hold(every, _none(), _s(3))), "waiting")
    assert_equal(queue.waits(g, _none(), _s(3)), BarrierWaits(2))
    assert_equal(queue.waits(g, _none(), _s(2)), BarrierWaits(1))
    assert_equal(queue.waits(g, _some("k2"), _s(3)).unpassed, 3)
    assert_equal(queue.waits(every, _none(), _s(2)).unpassed, 2)

    assert_equal(_seqs(queue.start(0, 10)), [1, 2, 3])
    queue.finish(_s(1), _done(Passed.created()), 0, MIN, MAX)
    queue.finish(_s(2), _kept_conflict(), 0, MIN, MAX)
    var kept = KeptRecord(_s(2), "k2", KeptWhy.conflict())
    assert_equal(_hold(queue.hold(g, _none(), _s(3))), "waiting")
    assert_equal(queue.waits(g, _none(), _s(3)), BarrierWaits(1))
    assert_equal(_hold(queue.hold(g, _some("k2"), _s(3))), "kept")
    assert_equal(_hold(queue.hold(h, _none(), _s(3))), "kept")
    assert_equal(_hold(queue.hold(h, _none(), _s(1))), "none")
    assert_equal(_hold(queue.hold(every, _none(), _s(3))), "kept")
    var all = BarrierWaits(2)
    all.kept.append(kept^)
    assert_equal(queue.waits(every, _none(), _s(3)), all)

    queue.finish(_s(3), _done(Passed.created()), 0, MIN, MAX)
    assert_equal(_hold(queue.hold(g, _none(), _s(3))), "none")
    assert_equal(_hold(queue.hold(h, _none(), _s(3))), "kept")
    assert_equal(queue.last(), _s(3))


def test_a_barrier_of_every_record_on_an_empty_queue_is_not_held() raises:
    """A queue whose every record has passed holds no barrier, of every record
    or of a key.
    Catches a barrier held by a record that has passed."""
    var queue = CopyQueue(10)
    queue.commit(_put_in(1, "k1", "g"))
    assert_equal(_seqs(queue.start(0, 10)), [1])
    queue.finish(_s(1), _done(Passed.created()), 0, MIN, MAX)
    assert_equal(_hold(queue.hold(BarrierScope.every(), _some("k1"), _s(1))), "none")
    assert_equal(queue.waits(BarrierScope.every(), _some("k1"), _s(1)), BarrierWaits())


def test_a_kept_record_is_dropped_and_lets_the_next_record_of_its_key_start() raises:
    """5.2: a kept record is dropped: it passes as dropped (counted so, and
    handed to the outbox that writes its passing), is out of the kept list and
    the groups, and the next record of its key starts. The answer is the record
    as it was kept.
    Catches a dropped record that stays in the kept list or holds its group,
    and a key whose next record never starts."""
    var queue = CopyQueue(10)
    queue.commit(_put(1, "k"))
    queue.commit(_put(2, "k"))
    assert_equal(_seqs(queue.start(0, 16)), [1])
    var refused = KeptWhy.refused(CopyError(COPY_ERR_DENIED, "no"))
    queue.finish(_s(1), AttemptEnd.kept(refused.copy()), 0, MIN, MAX)
    assert_equal(len(queue.start(0, 16)), 0)

    var dropped = queue.drop_kept(_s(1))
    assert_equal(dropped, KeptRecord(_s(1), "k", refused^))
    assert_equal(len(queue.kept()), 0)
    var passed: List[PassedRecord] = [PassedRecord(_s(1), Passed.dropped())]
    assert_equal(queue.take_passed(), passed)
    assert_equal(queue.counts().dropped, 1)
    assert_equal(queue.unpassed(), 1)
    assert_equal(_hold(queue.hold(_scope("g"), _none(), _s(1))), "none")
    assert_equal(_seqs(queue.start(0, 16)), [2])


def test_only_a_kept_record_is_dropped() raises:
    """Only a kept record is dropped: a record waiting or in flight is refused
    as not kept and stays as it was, and a number the queue does not hold, or
    one that passed, is refused as not held.
    Catches a drop of a record that is still being copied or has yet to be, and
    an error that does not say which of the two it is."""
    var queue = CopyQueue(10)
    queue.commit(_put(1, "a"))
    queue.commit(_put(2, "a"))
    var not_kept = "the record is not kept: only a kept record is dropped"
    var not_held = "no record of that number that has not passed"
    assert_equal(_drop_refusal(queue, 2), not_kept)
    assert_equal(_seqs(queue.start(0, 16)), [1])
    assert_equal(_drop_refusal(queue, 1), not_kept)
    assert_equal(_drop_refusal(queue, 9), not_held)
    queue.finish(_s(1), _done(Passed.created()), 0, MIN, MAX)
    assert_equal(_drop_refusal(queue, 1), not_held)
    assert_equal(queue.unpassed(), 1)
    assert_equal(queue.counts().dropped, 0)


def test_each_failed_attempt_is_counted_once_by_its_reason() raises:
    """7.2: each attempt that does not pass its record is counted once by why:
    the answers that are tried again by their own reasons, and the three ways a
    record is kept.
    Catches an attempt counted twice or not at all, and one counted under
    another reason."""
    var queue = CopyQueue(20)
    var attempts = List[AttemptEnd]()
    attempts.append(AttemptEnd.retry(CopyError(COPY_ERR_UNAVAILABLE, "a")))
    attempts.append(AttemptEnd.retry(CopyError(COPY_ERR_SLOW_DOWN, "a")))
    attempts.append(AttemptEnd.retry(CopyError(COPY_ERR_CONFLICT, "a")))
    attempts.append(AttemptEnd.retry(CopyError(COPY_ERR_FULL, "a")))
    attempts.append(AttemptEnd.retry(CopyError(COPY_ERR_NOT_FOUND, "a")))
    attempts.append(AttemptEnd.kept(KeptWhy.refused(CopyError(COPY_ERR_DENIED, "a"))))
    attempts.append(AttemptEnd.kept(KeptWhy.read_back(CopyError(COPY_ERR_OTHER, "a"))))
    attempts.append(_kept_conflict())
    var reasons: List[CopyFailure] = [
        CopyFailure.unavailable(),
        CopyFailure.slow_down(),
        CopyFailure.upstream_conflict(),
        CopyFailure.full(),
        CopyFailure.not_found(),
        CopyFailure.refused(),
        CopyFailure.read_back(),
        CopyFailure.exists(),
    ]
    for at in range(len(attempts)):
        var n = at + 1
        queue.commit(_put(n, String("k", n)))
        assert_equal(_seqs(queue.start(0, 16)), [n])
        queue.finish(_s(n), attempts[at].copy(), 0, MIN, MAX)
    queue.commit(_put(9, "ok"))
    assert_equal(_seqs(queue.start(0, 16)), [9])
    queue.finish(_s(9), _done(Passed.created()), 0, MIN, MAX)
    var counts = queue.counts()
    assert_equal(counts.failures, List[UInt64](length=8, fill=1))
    for i in range(len(reasons)):
        assert_equal(counts.failures[reasons[i].index()], UInt64(1), reasons[i].label())
    assert_equal(counts.failed_attempts, 5)
    assert_equal(counts.created, 1)


def test_a_fenced_record_passes_and_lets_the_next_record_of_its_key_start() raises:
    """A record that passes as fenced is counted as fenced, leaves the queue
    with no failure counted and nothing kept, moves the group's watermark, and
    lets the next record of its key start; the upstream's answer (a HEAD) was
    not a refusal.
    Catches a fenced record counted as a failure, or kept, or one that holds
    the records behind it."""
    var queue = CopyQueue(10)
    queue.commit(_put(1, "a"))
    queue.commit(_put(2, "k"))
    queue.commit(_put(3, "k"))
    assert_equal(_seqs(queue.start(0, 2)), [1, 2])
    queue.finish(_s(1), _retry(), 0, MIN, MAX)
    assert_true(queue.refusing())

    queue.finish(_s(2), _done(Passed.fenced(4)), 0, MIN, MAX)
    assert_false(queue.refusing())
    var counts = queue.counts()
    assert_equal(counts.fenced, 1)
    assert_equal(counts.created, 0)
    assert_equal(counts.failure_total(), 1)
    var passed: List[PassedRecord] = [PassedRecord(_s(2), Passed.fenced(4))]
    assert_equal(queue.take_passed(), passed)
    assert_equal(len(queue.kept()), 0)
    assert_equal(_seqs(queue.start(0, 16)), [3])
    queue.finish(_s(3), _done(Passed.created()), 0, MIN, MAX)
    assert_equal(queue.unpassed(), 1)


def test_the_delay_of_a_failing_item_doubles_to_the_longest() raises:
    """Asserts the delay of a failing item: one second, doubling to a minute,
    and a minute from then on, however many times it failed.
    Catches a delay that does not double, one that passes the longest, and one
    that overflows for a count of failures that has no end."""
    var delays = List[UInt64]()
    for n in range(1, 9):
        delays.append(copier_retry_delay_ms(1000, 60_000, UInt32(n)))
    var expected: List[UInt64] = [1000, 2000, 4000, 8000, 16_000, 32_000, 60_000, 60_000]
    assert_equal(delays, expected)
    assert_equal(copier_retry_delay_ms(1000, 60_000, 0), UInt64(1000))
    assert_equal(copier_retry_delay_ms(1000, 60_000, UInt32.MAX), UInt64(60_000))
    assert_equal(copier_retry_delay_ms(UInt64.MAX, UInt64.MAX, 21), UInt64.MAX)


def test_a_record_that_fails_without_end_waits_the_longest_time() raises:
    """A record whose attempt fails again and again is tried again after the
    longest wait, from the eighth failure on, however many times it failed.
    Catches a retry time that wraps round, which would start the record at
    once."""
    var queue = CopyQueue(10)
    queue.commit(_put(1, "k"))
    var now = UInt64(0)
    for _ in range(12):
        assert_equal(_seqs(queue.start(now, 16)), [1])
        queue.finish(_s(1), _retry(), now, MIN, MAX)
        now = queue.next_due().value()
    assert_equal(queue.next_due().value(), UInt64(1000 + 2000 + 4000 + 8000 + 16_000 + 32_000 + 6 * 60_000))


def test_records_of_many_keys_and_groups_keep_their_order() raises:
    """Records of keys and groups that arrive in no sorted order are found
    again: each key's records start in turn, and a group's watermark is that of
    its own records.
    Catches an index that finds a key or a group only when it arrives in
    order."""
    var queue = CopyQueue(10)
    queue.commit(_put_in(1, "m", "q"))
    queue.commit(_put_in(2, "c", "b"))
    queue.commit(_put_in(3, "x", "q"))
    queue.commit(_put_in(4, "m", "b"))
    assert_equal(_seqs(queue.start(0, 16)), [1, 2, 3])
    assert_equal(queue.watermark(OrderGroup("b")), _s(1))
    assert_equal(queue.watermark(OrderGroup("q")), _s(0))
    queue.finish(_s(1), _done(Passed.created()), 0, MIN, MAX)
    assert_equal(queue.watermark(OrderGroup("q")), _s(2))
    assert_equal(_seqs(queue.start(0, 16)), [4])
    assert_equal(queue.watermark(OrderGroup("b")), _s(1))


def test_records_that_fail_at_one_time_are_tried_again_in_sequence_order() raises:
    """Records whose retries fall due at the same time start lowest number
    first, however the attempts ended.
    Catches a tie that is broken by the order the attempts ended in."""
    var queue = CopyQueue(10)
    queue.commit(_put(1, "a"))
    queue.commit(_put(2, "b"))
    queue.commit(_put(3, "c"))
    assert_equal(_seqs(queue.start(0, 16)), [1, 2, 3])
    queue.finish(_s(3), _retry(), 0, MIN, MAX)
    queue.finish(_s(1), _retry(), 0, MIN, MAX)
    queue.finish(_s(2), _retry(), 0, MIN, MAX)
    assert_equal(queue.next_due().value(), UInt64(1000))
    assert_equal(_seqs(queue.start(1000, 2)), [1, 2])
    assert_equal(_seqs(queue.start(1000, 3)), [3])


def test_a_record_of_the_group_and_of_the_key_of_a_barrier_is_counted_once() raises:
    """A record that is in the group a barrier waits for and has the key it
    waits for is one record that it waits for, not two.
    Catches a count that adds a record twice."""
    var queue = CopyQueue(10)
    queue.commit(_put_in(1, "k1", "g"))
    queue.commit(_put_in(2, "k2", "h"))
    queue.commit(_put_in(3, "k3", "g"))
    assert_equal(queue.waits(_scope("g"), _some("k1"), _s(3)), BarrierWaits(2))
    assert_equal(queue.waits(_scope("g"), _some("k2"), _s(3)), BarrierWaits(3))
    assert_equal(queue.waits(_scope("g"), _some("k3"), _s(2)), BarrierWaits(1))


def main() raises:
    test_a_record_not_after_the_last_is_refused()
    test_a_record_past_max_records_is_refused_until_one_passes()
    test_a_delete_does_not_cancel_a_record_in_flight_or_kept()
    test_a_retry_waits_its_time_and_a_delete_cancels_it_while_it_waits()
    test_the_end_of_an_attempt_not_in_flight_changes_nothing()
    test_records_start_in_sequence_order_one_per_key_up_to_the_parallel_limit()
    test_the_watermark_of_a_group_is_before_its_first_unpassed_record()
    test_a_lost_record_passes_as_lost_unless_its_copy_is_in_flight()
    test_the_upstream_refuses_from_a_failed_attempt_until_one_is_answered()
    test_a_barrier_is_held_by_the_records_of_its_group_and_its_key_up_to_its_number()
    test_a_barrier_of_every_record_on_an_empty_queue_is_not_held()
    test_a_kept_record_is_dropped_and_lets_the_next_record_of_its_key_start()
    test_only_a_kept_record_is_dropped()
    test_each_failed_attempt_is_counted_once_by_its_reason()
    test_a_fenced_record_passes_and_lets_the_next_record_of_its_key_start()
    test_the_delay_of_a_failing_item_doubles_to_the_longest()
    test_a_record_that_fails_without_end_waits_the_longest_time()
    test_records_of_many_keys_and_groups_keep_their_order()
    test_records_that_fail_at_one_time_are_tried_again_in_sequence_order()
    test_a_record_of_the_group_and_of_the_key_of_a_barrier_is_counted_once()
    print("test_copier_queue: PASS")
