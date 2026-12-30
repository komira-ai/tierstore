# =============================================================================
# test_copier.mojo: the outbox copier against an in-process upstream
# (docs/design/ack-levels.md 12.1, slice 3): a memory bucket, under a counter of
# the calls that reach it and a gate that holds a chosen call until the test
# releases it, with a clock the test moves by hand.
#
# Ports crates/tierstore/src/outbox_copier_tests.rs, one test for one with the
# same names (prefixed test_) and every assertion. The Rust tests run the
# copier's loop on a runtime and wait on its progress; the copier here is
# driven by `CopierRig.run()`, which answers every call it asks for until
# nothing more can happen, so a test commits, runs, and reads what is left.
# Where the Rust test read the waits its sleeper was asked for, this one reads
# `wait_ms()`: how long the owner would sleep until the next retry. The Rust
# `Timer` never sleeps either: the clock is moved with `advance(ms)`.
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true
from tierstore_cache.outbox_seq import OrderGroup, OutboxSeq

from tierstore_cache.copier_error import (
    COPY_ERR_DENIED,
    COPY_ERR_OTHER,
    COPY_ERR_UNAVAILABLE,
    CopyError,
)
from tierstore_cache.copier_failure import CopyFailure
from tierstore_cache.copier_testing import (
    CopierRig,
    CopierTold,
    copier_failed,
    copier_group,
    copier_put_of,
    copier_rig_config,
    copier_seq,
)
from tierstore_cache.copier_testing_upstream import (
    CopierStore,
    CopierUpstream,
    COPIER_OP_DELETE,
    COPIER_OP_GET,
    COPIER_OP_HEAD,
    COPIER_OP_PUT,
    CopierShelf,
    copier_text_bytes,
)
from tierstore_cache.copier_values import (
    CopierConfig,
    CopierCounts,
    CopyAction,
    CopyWriteMode,
    KeptRecord,
    KeptWhy,
    Passed,
    PassedRecord,
)


def _create() -> CopyWriteMode:
    return CopyWriteMode.create()


def _replace() -> CopyWriteMode:
    return CopyWriteMode.replace()


def _drop_refusal(mut rig: CopierRig, n: Int) -> String:
    """The text of the error the copier refuses to drop record `n` with."""
    try:
        _ = rig.copier.drop_kept(copier_seq(n))
    except e:
        return String(e)
    return String("dropped")


def _wait(rig: CopierRig) -> Int:
    """The wait until the next retry, in milliseconds, or -1 for none."""
    var wait = rig.copier.wait_ms()
    if not wait:
        return -1
    return Int(wait.value())


def test_the_watermark_moves_only_over_passed_records() raises:
    """5.2: copies that finish out of order (3 before 2) move the group's
    watermark to 1, then to 3; a record that passes as `same` or `cancelled`
    moves it too, and a held record of another group does not hold it.
    Catches a watermark that moves over a record that has not passed, one that
    does not move over a record that passed out of order, and one that is held
    by another group's record."""
    var rig = CopierRig.replacing(copier_rig_config())
    var second = rig.gate(COPIER_OP_PUT, "w/2")
    var third = rig.gate(COPIER_OP_PUT, "w/3")
    rig.put(1, "w/1", "one", _create())
    rig.put(2, "w/2", "two", _create())
    rig.put(3, "w/3", "three", _create())
    rig.run()
    assert_true(rig.parked(second))
    assert_true(rig.parked(third))
    assert_equal(rig.copier.counts().created, 1)
    assert_equal(rig.copier.watermark(copier_group("g")), copier_seq(1))

    assert_true(rig.release(third))
    rig.run()
    assert_equal(rig.copier.counts().created, 2)
    assert_equal(rig.copier.watermark(copier_group("g")), copier_seq(1))

    assert_true(rig.release(second))
    rig.run()
    assert_equal(rig.copier.counts().created, 3)
    assert_equal(rig.copier.watermark(copier_group("g")), copier_seq(3))

    # Record 4, of group h, is held; 5 finds its own bytes upstream; 6 is
    # cancelled by 7.
    var other_group = rig.gate(COPIER_OP_PUT, "h/4")
    rig.shelf.body(copier_seq(4), "four")
    rig.commit(4, "h/4", "h", copier_put_of("four", _create()))
    rig.store().put("w/5", "five")
    rig.put(5, "w/5", "five", _create())
    rig.put(6, "w/6", "six", _create())
    rig.delete(7, "w/6")
    rig.run()
    assert_true(rig.parked(other_group))
    var counts = rig.copier.counts()
    assert_equal(counts.same, 1)
    assert_equal(counts.cancelled, 1)
    assert_equal(counts.deleted, 1)
    assert_equal(rig.copier.watermark(copier_group("g")), copier_seq(7))
    assert_equal(rig.copier.watermark(copier_group("h")), copier_seq(3))

    assert_true(rig.release(other_group))
    rig.run()
    assert_equal(rig.copier.unpassed(), 0)
    assert_equal(rig.copier.watermark(copier_group("h")), copier_seq(7))


def test_a_delete_of_an_uncopied_key_cancels_its_copy() raises:
    """7.5: a delete of a key whose put has not started cancels the put: the
    upstream sees one `DELETE` and no `PUT` of the key. A put of a key behind
    one in flight is cancelled the same way, and the delete is sent after the
    copy in flight.
    Catches a put sent that a delete was to cancel, and a delete sent before
    the copy it follows has answered."""
    var rig = CopierRig.replacing(copier_rig_config())
    rig.put(1, "d/k", "body", _create())
    rig.delete(2, "d/k")
    rig.run()
    assert_equal(rig.copier.unpassed(), 0)
    assert_equal(rig.upstream.ops_on("d/k"), [COPIER_OP_DELETE])
    var expected = CopierCounts()
    expected.cancelled = 1
    expected.deleted = 1
    assert_equal(rig.copier.counts(), expected)

    var held = rig.gate(COPIER_OP_PUT, "d/j")
    rig.put(3, "d/j", "first", _create())
    rig.run()
    assert_true(rig.parked(held))
    rig.put(4, "d/j", "second", _replace())
    rig.delete(5, "d/j")
    assert_equal(rig.copier.counts().cancelled, 2)
    assert_true(rig.release(held))
    rig.run()
    assert_equal(rig.copier.unpassed(), 0)
    assert_equal(rig.upstream.ops_on("d/j"), [COPIER_OP_PUT, COPIER_OP_DELETE])
    assert_false(rig.store().held("d/j"))


def test_the_records_of_one_key_land_upstream_in_order() raises:
    """7.1: a put, a delete and a put of one key land upstream as put, delete,
    put; neither later record is sent while the first is in flight, though a
    record of another key committed after them is copied meanwhile.
    Catches two records of one key in flight at once, and a record of another
    key held up by them."""
    var rig = CopierRig.replacing(copier_rig_config())
    var first = rig.gate(COPIER_OP_PUT, "o/k")
    rig.put(1, "o/k", "one", _create())
    rig.run()
    assert_true(rig.parked(first))
    rig.delete(2, "o/k")
    rig.put(3, "o/k", "three", _create())
    rig.put(4, "o/x", "other", _create())
    rig.run()
    assert_equal(rig.copier.counts().created, 1)
    assert_equal(rig.store().bytes_of("o/x"), copier_text_bytes("other"))
    assert_equal(len(rig.upstream.ops_on("o/k")), 0)

    assert_true(rig.release(first))
    rig.run()
    assert_equal(rig.copier.unpassed(), 0)
    assert_equal(rig.upstream.ops_on("o/k"), [COPIER_OP_PUT, COPIER_OP_DELETE, COPIER_OP_PUT])
    assert_equal(rig.store().bytes_of("o/k"), copier_text_bytes("three"))
    assert_equal(rig.copier.counts().cancelled, 0)


def test_a_create_only_node_key_found_upstream_with_other_bytes_is_a_conflict_and_a_plain_one_overwrites() raises:
    """7.4 and 4.3: a create-only copy that finds other bytes under its key
    upstream is kept as a conflict, named in the kept list, holding its group,
    and neither retried nor written over; a plain copy of a key that exists
    replaces it; a record of another key goes on.
    Catches a conflict that overwrites, one that is retried, one that does not
    hold its group's watermark, and a plain copy that is not written."""
    var rig = CopierRig.replacing(copier_rig_config())
    rig.store().put("n/a", "theirs")
    rig.store().put("n/b", "theirs")
    rig.put(1, "n/a", "mine!!", _create())
    rig.put(2, "n/b", "mine!!", _replace())
    rig.put(3, "n/c", "c", _create())
    rig.run()
    assert_equal(rig.copier.unpassed(), 1)
    var conflict: List[KeptRecord] = [KeptRecord(copier_seq(1), "n/a", KeptWhy.conflict())]
    assert_equal(rig.copier.kept(), conflict)
    assert_equal(rig.store().bytes_of("n/a"), copier_text_bytes("theirs"))
    assert_equal(rig.store().bytes_of("n/b"), copier_text_bytes("mine!!"))
    assert_equal(rig.store().bytes_of("n/c"), copier_text_bytes("c"))
    assert_equal(rig.copier.watermark(copier_group("g")), copier_seq(0))

    # Not retried: no wait is asked for, and a later record passes without
    # another put of n/a.
    rig.advance(3_600_000)
    rig.put(4, "n/d", "d", _create())
    rig.run()
    assert_equal(rig.copier.counts().created, 3)
    assert_equal(rig.upstream.ops_on("n/a"), [COPIER_OP_PUT, COPIER_OP_HEAD, COPIER_OP_GET])
    assert_equal(_wait(rig), -1)


def test_a_create_only_node_key_found_upstream_with_its_own_bytes_passes_same() raises:
    """7.4: an upstream object with the record's SHA-256 passes the copy as
    `same`; one of equal size and other bytes is a conflict, so the size alone
    does not decide; one of another size is a conflict with no read of its
    body.
    Catches a size taken for the bytes, a read of an object whose size is not
    the record's, and an object of the record's own bytes taken as a
    conflict."""
    var rig = CopierRig.replacing(copier_rig_config())
    rig.store().put("s/same", "mine!!")
    rig.store().put("s/other", "theirs")
    rig.store().put("s/size", "longer bytes")
    rig.put(1, "s/same", "mine!!", _create())
    rig.put(2, "s/other", "mine!!", _create())
    rig.put(3, "s/size", "mine!!", _create())
    rig.run()
    assert_equal(rig.copier.counts().same, 1)
    var kept: List[KeptRecord] = [
        KeptRecord(copier_seq(2), "s/other", KeptWhy.conflict()),
        KeptRecord(copier_seq(3), "s/size", KeptWhy.conflict()),
    ]
    assert_equal(rig.copier.kept(), kept)
    assert_equal(rig.upstream.ops_on("s/same"), [COPIER_OP_PUT, COPIER_OP_HEAD, COPIER_OP_GET])
    assert_equal(rig.upstream.ops_on("s/other"), [COPIER_OP_PUT, COPIER_OP_HEAD, COPIER_OP_GET])
    assert_equal(rig.upstream.ops_on("s/size"), [COPIER_OP_PUT, COPIER_OP_HEAD])
    assert_equal(rig.store().bytes_of("s/other"), copier_text_bytes("theirs"))
    assert_equal(rig.store().bytes_of("s/size"), copier_text_bytes("longer bytes"))


def test_a_create_only_node_key_gone_before_its_read_back_is_retried() raises:
    """7.4 and 7.2: a `412` and then a `404` on the read-back, of the HEAD or of
    the read, is a failed attempt retried after `retry_min`, not a conflict; the
    next attempt's put is created.
    Catches an object that vanished taken for a conflict, and a retry that is
    not after `retry_min`."""
    var rig = CopierRig.replacing(copier_rig_config())
    rig.store().put("r/head", "theirs")
    rig.store().put("r/read", "theirs")
    var head = rig.gate(COPIER_OP_HEAD, "r/head")
    var read = rig.gate(COPIER_OP_GET, "r/read")
    rig.put(1, "r/head", "mine!!", _create())
    rig.put(2, "r/read", "mine!!", _create())
    rig.run()
    assert_true(rig.parked(head))
    assert_true(rig.parked(read))
    rig.store().remove("r/head")
    rig.store().remove("r/read")
    assert_true(rig.release(head))
    assert_true(rig.release(read))
    rig.run()
    assert_equal(rig.copier.counts().failed_attempts, 2)
    assert_equal(_wait(rig), 1000)
    assert_equal(len(rig.copier.kept()), 0)
    assert_false(rig.store().held("r/head"))

    rig.advance(1000)
    assert_equal(rig.copier.unpassed(), 0)
    assert_equal(rig.copier.counts().created, 2)
    assert_equal(rig.store().bytes_of("r/head"), copier_text_bytes("mine!!"))
    assert_equal(rig.store().bytes_of("r/read"), copier_text_bytes("mine!!"))
    assert_equal(rig.upstream.ops_on("r/head"), [COPIER_OP_PUT, COPIER_OP_HEAD, COPIER_OP_PUT])
    assert_equal(rig.upstream.ops_on("r/read"), [COPIER_OP_PUT, COPIER_OP_HEAD, COPIER_OP_GET, COPIER_OP_PUT])


def test_a_failed_copy_is_retried_from_retry_min_doubling_to_retry_max_with_no_limit() raises:
    """7.2: a copy that fails for a reason that can pass is tried again after
    `retry_min`, doubling to `retry_max`, for as many attempts as it takes, and
    is not sent again before its wait has passed (a record of another key is
    copied meanwhile).
    Catches a retry that comes early, a wait that does not double or does not
    stop at the longest, and a limit on attempts."""
    var config = CopierConfig(16, 1000, 3000, 100)
    var rig = CopierRig.replacing(config)
    rig.upstream.fail_next(COPIER_OP_PUT, 4)
    rig.put(1, "t/k", "body", _create())
    rig.run()
    assert_equal(_wait(rig), 1000)
    rig.advance(999)
    assert_equal(_wait(rig), 1)
    rig.delete(2, "t/other")
    rig.run()
    assert_equal(rig.copier.counts().deleted, 1)
    assert_equal(rig.upstream.calls_on(COPIER_OP_PUT, "t/k"), 1)

    rig.advance(1)
    assert_equal(_wait(rig), 2000)
    rig.advance(2000)
    assert_equal(_wait(rig), 3000)
    rig.advance(3000)
    assert_equal(_wait(rig), 3000)
    rig.advance(3000)
    assert_equal(rig.copier.unpassed(), 0)
    assert_equal(_wait(rig), -1)
    assert_equal(rig.upstream.calls_on(COPIER_OP_PUT, "t/k"), 5)
    assert_equal(rig.copier.counts().failed_attempts, 4)
    assert_equal(rig.store().bytes_of("t/k"), copier_text_bytes("body"))


def test_a_refusal_that_will_not_pass_is_kept_and_later_keys_go_on() raises:
    """7.2: a refusal that will not pass (a 403 to a put or to a delete) keeps
    its record: it is listed, not retried, holds its group and its key's later
    records, and later records of other keys go on.
    Catches a refusal that is retried, one that is not listed, and one that
    holds records of other keys."""
    var rig = CopierRig.replacing(copier_rig_config())
    var denied = CopyError(COPY_ERR_DENIED, "AccessDenied")
    rig.upstream.fail_next_on(COPIER_OP_PUT, "f/put", denied.copy())
    rig.upstream.fail_next_on(COPIER_OP_DELETE, "f/gone", denied.copy())
    rig.put(1, "f/put", "body", _create())
    rig.delete(2, "f/gone")
    rig.put(3, "f/other", "other", _create())
    rig.put(4, "f/put", "again", _replace())
    rig.run()
    assert_equal(rig.copier.counts().created, 1)
    var expected: List[KeptRecord] = [
        KeptRecord(copier_seq(1), "f/put", KeptWhy.refused(denied.copy())),
        KeptRecord(copier_seq(2), "f/gone", KeptWhy.refused(denied.copy())),
    ]
    assert_equal(rig.copier.kept(), expected)
    assert_equal(rig.copier.unpassed(), 3)
    assert_equal(rig.upstream.ops_on("f/put"), [COPIER_OP_PUT])
    assert_equal(rig.copier.watermark(copier_group("g")), copier_seq(0))
    assert_equal(_wait(rig), -1)


def test_a_plain_copy_the_upstream_will_not_replace_is_kept_as_a_refusal() raises:
    """4.3 and 7.2: a plain copy to an upstream that does not replace a key (it
    answers 412) is kept as a refusal, with no read-back: a plain put has no
    "exists" outcome.
    Catches a plain copy that is read back as a create-only one is, and one
    that is retried."""
    var rig = CopierRig.refusing(copier_rig_config())
    rig.store().put("p/k", "theirs")
    rig.put(1, "p/k", "mine", _replace())
    rig.run()
    assert_equal(len(rig.copier.kept()), 1)
    var refused = KeptWhy.refused(CopyError(1, "p/k"))
    assert_equal(rig.copier.kept()[0].why, refused)
    assert_equal(rig.upstream.ops_on("p/k"), [COPIER_OP_PUT])
    assert_equal(rig.store().bytes_of("p/k"), copier_text_bytes("theirs"))


def test_copies_run_at_most_copy_parallel_at_once_in_sequence_order() raises:
    """7.1: at most `copy_parallel` copies are in flight, taken in sequence
    order; the next starts when one ends.
    Catches a limit that is not kept, a copy taken out of order, and a copy
    that does not start when a place is free."""
    var config = CopierConfig(2, 1000, 60_000, 100)
    var rig = CopierRig.replacing(config)
    var gates = List[Int]()
    for n in range(1, 4):
        gates.append(rig.gate(COPIER_OP_PUT, String("c/", n)))
    rig.put(1, "c/1", "one", _create())
    rig.put(2, "c/2", "two", _create())
    rig.put(3, "c/3", "three", _create())
    rig.run()
    assert_true(rig.parked(gates[0]))
    assert_true(rig.parked(gates[1]))
    assert_false(rig.parked(gates[2]))

    assert_true(rig.release(gates[1]))
    rig.run()
    assert_true(rig.parked(gates[2]))
    assert_true(rig.release(gates[0]))
    assert_true(rig.release(gates[2]))
    rig.run()
    assert_equal(rig.copier.unpassed(), 0)
    assert_equal(rig.copier.counts().created, 3)


def test_a_body_that_is_not_its_record_is_never_stored_and_is_kept() raises:
    """7.2: a body read back from the outbox that is not the record's length and
    SHA-256 (short, or other bytes), that cannot be read, or whose read fails
    part way, ends the upstream put before it completes: nothing is stored, and
    the record is kept, not retried.
    Catches a body that does not match its record and is stored, and one that
    is retried as if the upstream had failed."""
    var rig = CopierRig.replacing(copier_rig_config())
    rig.shelf.body(copier_seq(1), "mine")
    rig.commit(1, "b/short", "g", copier_put_of("mine!!", _create()))
    rig.shelf.body(copier_seq(2), "mine??")
    rig.commit(2, "b/other", "g", copier_put_of("mine!!", _replace()))
    var unreadable = CopyError(COPY_ERR_OTHER, "the lane cannot be read")
    rig.shelf.unreadable(copier_seq(3), unreadable.copy())
    rig.commit(3, "b/unreadable", "g", copier_put_of("mine!!", _create()))
    var torn = CopyError(COPY_ERR_OTHER, "the lane ends part way")
    rig.shelf.breaks_after(copier_seq(4), "min", torn.copy())
    rig.commit(4, "b/broken", "g", copier_put_of("mine!!", _create()))
    rig.run()
    var why = List[KeptWhy]()
    var kept = rig.copier.kept()
    assert_equal(len(kept), 4)
    for i in range(len(kept)):
        why.append(kept[i].why.copy())
    var expected: List[KeptWhy] = [
        KeptWhy.read_back(CopyError(8, "b/short")),
        KeptWhy.read_back(CopyError(8, "b/other")),
        KeptWhy.read_back(unreadable^),
        KeptWhy.read_back(torn^),
    ]
    assert_equal(why, expected)
    var keys: List[String] = ["b/short", "b/other", "b/unreadable", "b/broken"]
    for i in range(len(keys)):
        assert_false(rig.store().held(keys[i]), keys[i])
    assert_equal(_wait(rig), -1)


def test_a_put_that_fails_with_a_delete_behind_it_is_cancelled() raises:
    """7.5: a put whose attempt fails while a delete of its key waits behind it
    is cancelled rather than retried: the delete is sent next, and the put
    never again.
    Catches a put retried after the delete that cancels it, and a failure not
    counted."""
    var rig = CopierRig.replacing(copier_rig_config())
    var held = rig.gate(COPIER_OP_PUT, "x/k")
    rig.put(1, "x/k", "body", _create())
    rig.run()
    assert_true(rig.parked(held))
    rig.delete(2, "x/k")
    assert_true(rig.release_with(held, CopyError(COPY_ERR_UNAVAILABLE, "reset")))
    rig.run()
    assert_equal(rig.copier.unpassed(), 0)
    var expected = CopierCounts()
    expected.cancelled = 1
    expected.deleted = 1
    expected.failed_attempts = 1
    expected.failures = copier_failed(CopyFailure.unavailable())
    assert_equal(rig.copier.counts(), expected)
    assert_equal(rig.upstream.ops_on("x/k"), [COPIER_OP_DELETE])
    assert_equal(_wait(rig), -1)


def test_a_stopped_copier_starts_no_copy_and_ends_once_its_copies_in_flight_answer() raises:
    """6.5: a copier told to stop starts no copy from then on (a record waiting
    for its turn and one waiting for its retry are left), and it is stopped only
    once the copy in flight has answered; the records it did not copy stay
    unpassed, for the process that replays the outbox next.
    Catches a hand-over that passes the cache lock while a copy is in flight,
    and a copier that goes on copying in a process that handed its lock over."""
    var config = CopierConfig(1, 1000, 60_000, 100)
    var rig = CopierRig.replacing(config)
    var failing = rig.gate(COPIER_OP_PUT, "s/0")
    var held = rig.gate(COPIER_OP_PUT, "s/1")
    rig.put(1, "s/0", "zero", _create())
    rig.put(2, "s/1", "one", _create())
    rig.put(3, "s/2", "two", _create())
    rig.run()
    assert_true(rig.parked(failing))
    assert_true(rig.release_with(failing, CopyError(COPY_ERR_UNAVAILABLE, "reset")))
    rig.run()
    # `s/0` waits for its retry, `s/1` is in flight, `s/2` waits for its turn.
    assert_equal(_wait(rig), 1000)
    assert_true(rig.parked(held))

    rig.copier.stop()
    assert_false(rig.copier.stopped())
    rig.run()
    assert_false(rig.copier.stopped(), "a copy is in flight")
    assert_equal(_wait(rig), -1)
    assert_true(rig.release(held))
    rig.run()
    assert_true(rig.copier.stopped())

    # The copier has stopped: the retry that falls due and the record behind
    # start nothing.
    rig.advance(60_000)
    assert_equal(rig.copier.unpassed(), 2)
    var expected = CopierCounts()
    expected.created = 1
    expected.failed_attempts = 1
    expected.failures = copier_failed(CopyFailure.unavailable())
    assert_equal(rig.copier.counts(), expected)
    assert_equal(len(rig.upstream.ops_on("s/0")), 0)
    assert_equal(rig.upstream.ops_on("s/1"), [COPIER_OP_PUT])
    assert_equal(len(rig.upstream.ops_on("s/2")), 0)
    assert_false(rig.store().held("s/0"))
    assert_false(rig.store().held("s/2"))
    assert_true(rig.copier.stopped(), "stopped already")


def test_a_copier_whose_loop_is_cut_or_never_ran_is_stopped_at_once() raises:
    """6.5: a stopped copier whose copies in flight are cut (the drain's end
    cuts them) is stopped at once, its record unpassed; one that never ran is
    stopped at once too, and polled after the stop, it copies nothing.
    Catches a hand-over that waits for ever on a copy that is gone or was never
    started."""
    var rig = CopierRig.replacing(copier_rig_config())
    var held = rig.gate(COPIER_OP_PUT, "t/1")
    rig.put(1, "t/1", "one", _create())
    rig.run()
    assert_true(rig.parked(held))
    rig.copier.stop()
    assert_false(rig.copier.stopped())
    rig.copier.cut()
    assert_true(rig.copier.stopped())
    assert_equal(rig.copier.unpassed(), 1)
    assert_equal(rig.copier.counts(), CopierCounts())

    var idle = CopierRig.over(rig.store(), "one", copier_rig_config())
    idle.commit(1, "t/2", "g", copier_put_of("one", _create()))
    idle.copier.stop()
    assert_true(idle.copier.stopped())
    idle.run()
    assert_equal(idle.copier.unpassed(), 1)
    assert_equal(idle.upstream.call_count(), 0)
    assert_equal(len(rig.upstream.ops_on("t/2")), 0)


def test_the_default_settings_are_those_of_the_design() raises:
    """Section 14: the copier's settings default to 16 copies in flight,
    retries from 1 s doubling to 60 s, and 1,000,000 records held.
    Catches a default that is not the design's."""
    var config = CopierConfig()
    assert_equal(config.copy_parallel, 16)
    assert_equal(config.retry_min_ms, UInt64(1000))
    assert_equal(config.retry_max_ms, UInt64(60_000))
    assert_equal(config.max_records, 1_000_000)


def test_a_dropped_kept_record_lets_the_next_record_of_its_key_land() raises:
    """5.2: a kept record is dropped by the operator: it passes as dropped,
    never sent again, and the record of its key that waited behind it starts and
    lands upstream; a record that is waiting, one that has passed and one never
    committed are refused. Catches a drop that leaves the records behind the
    dropped one waiting for the next commit.
    Catches a dropped record that is sent again, and one that holds the
    record behind it."""
    var rig = CopierRig.replacing(copier_rig_config())
    rig.store().put("d/k", "theirs")
    rig.put(1, "d/k", "mine!!", _create())
    rig.run()
    assert_equal(len(rig.copier.kept()), 1)
    rig.put(2, "d/k", "after", _replace())

    assert_equal(_drop_refusal(rig, 2), "the record is not kept: only a kept record is dropped")
    assert_equal(_drop_refusal(rig, 3), "no record of that number that has not passed")
    var dropped = rig.copier.drop_kept(copier_seq(1))
    assert_equal(dropped, KeptRecord(copier_seq(1), "d/k", KeptWhy.conflict()))
    rig.run()
    assert_equal(rig.copier.unpassed(), 0)
    assert_equal(rig.store().bytes_of("d/k"), copier_text_bytes("after"))
    assert_equal(_drop_refusal(rig, 1), "no record of that number that has not passed")
    var counts = rig.copier.counts()
    assert_equal(counts.dropped, 1)
    assert_equal(counts.created, 1)
    assert_equal(counts.failures, copier_failed(CopyFailure.exists()))
    var passed: List[PassedRecord] = [PassedRecord(copier_seq(1), Passed.dropped()), PassedRecord(copier_seq(2), Passed.created())]
    assert_equal(rig.copier.take_passed(), passed)


def main() raises:
    test_the_watermark_moves_only_over_passed_records()
    test_a_delete_of_an_uncopied_key_cancels_its_copy()
    test_the_records_of_one_key_land_upstream_in_order()
    test_a_create_only_node_key_found_upstream_with_other_bytes_is_a_conflict_and_a_plain_one_overwrites()
    test_a_create_only_node_key_found_upstream_with_its_own_bytes_passes_same()
    test_a_create_only_node_key_gone_before_its_read_back_is_retried()
    test_a_failed_copy_is_retried_from_retry_min_doubling_to_retry_max_with_no_limit()
    test_a_refusal_that_will_not_pass_is_kept_and_later_keys_go_on()
    test_a_plain_copy_the_upstream_will_not_replace_is_kept_as_a_refusal()
    test_copies_run_at_most_copy_parallel_at_once_in_sequence_order()
    test_a_body_that_is_not_its_record_is_never_stored_and_is_kept()
    test_a_put_that_fails_with_a_delete_behind_it_is_cancelled()
    test_a_stopped_copier_starts_no_copy_and_ends_once_its_copies_in_flight_answer()
    test_a_copier_whose_loop_is_cut_or_never_ran_is_stopped_at_once()
    test_the_default_settings_are_those_of_the_design()
    test_a_dropped_kept_record_lets_the_next_record_of_its_key_land()
    print("test_copier: PASS")
