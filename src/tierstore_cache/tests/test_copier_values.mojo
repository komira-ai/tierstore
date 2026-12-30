# =============================================================================
# test_copier_values.mojo: the copier's values and checks on their own: the body
# and read-back checks of crates/tierstore/src/put_sha256.rs (`checked`,
# `read_and_compare`), the errors and the answers, how each value is written and
# compared, and what the copier does with an answer it did not ask for.
# =============================================================================

from std.testing import assert_equal, assert_false, assert_not_equal, assert_true
from tstr_codec import TreeDigest
from tierstore_cache.outbox_seq import OrderGroup, OutboxSeq

from tierstore_cache.copier_actions import (
    ANSWER_NOTICED,
    CALL_HEAD,
    CALL_PUT,
    ANSWER_PUT_MADE,
    COND_ABSENT,
    COND_TAG,
    CopyAnswer,
    CopyCall,
    CopyHeadMeta,
)
from tierstore_cache.copier_copy import AttemptEnd
from tierstore_cache.copier_check import BodyCheck, CompareCheck
from tierstore_cache.copier_error import (
    COPY_ERR_BAD_DIGEST,
    COPY_ERR_CONFLICT,
    COPY_ERR_DENIED,
    COPY_ERR_FULL,
    COPY_ERR_KINDS,
    COPY_ERR_NOT_FOUND,
    COPY_ERR_OTHER,
    COPY_ERR_SLOW_DOWN,
    COPY_ERR_UNAVAILABLE,
    COPY_ERR_UNSUPPORTED,
    CopyError,
)
from tierstore_cache.copier_testing import CopierRig, copier_every_error, copier_put_of, copier_rig_config, copier_run_attempt, copier_seq
from tierstore_cache.copier_testing_upstream import (
    CopierStore,
    CopierUpstream,
    COPIER_OP_DELETE_IF_MATCH,
    COPIER_OP_GET,
    COPIER_OP_HEAD,
    COPIER_OP_PUT,
    CopierShelf,
    copier_op_name,
    copier_text_bytes,
)
from tierstore_cache.copier_values import (
    BarrierHold,
    BarrierScope,
    BarrierWaits,
    CopierCommitError,
    CopierConfig,
    CopierCounts,
    CopierDropError,
    CopyAction,
    CopyRecord,
    CopyWriteMode,
    KeptRecord,
    KeptWhy,
    Passed,
    PassedRecord,
    PutRecord,
)

comptime BODY = "mine!!"


def _digest(text: String) -> TreeDigest:
    var bytes = copier_text_bytes(text)
    return TreeDigest.of(Span(bytes))


def _taking(mut check: BodyCheck, text: String) -> Optional[CopyError]:
    var bytes = copier_text_bytes(text)
    return check.take(Span(bytes))


def _comparing(mut check: CompareCheck, text: String) -> Bool:
    var bytes = copier_text_bytes(text)
    return check.take(Span(bytes))


def test_a_body_that_is_its_record_passes_its_check() raises:
    """A body of the record's length and SHA-256, in any chunks, passes: no
    chunk gives an error, and `finish` after the last one gives none.
    Catches a check that refuses a body that is its record's."""
    var check = BodyCheck("k", 6, _digest(BODY))
    assert_false(Bool(_taking(check, "min")))
    assert_false(Bool(_taking(check, "e!!")))
    assert_false(Bool(check.finish()))
    var empty = BodyCheck("k", 0, _digest(""))
    assert_false(Bool(empty.finish()))


def test_a_body_of_other_bytes_or_another_length_fails_its_check_naming_the_key() raises:
    """A body of the record's length and other bytes fails at the chunk that
    completes the length; a body longer than the length fails at the chunk that
    passes it; a body that ends short fails at `finish`; each error is the
    bad digest naming the key, and a check says so once only.
    Catches a body that is stored with bytes that are not the record's."""
    var bad = CopyError(COPY_ERR_BAD_DIGEST, "a/key")
    var other = BodyCheck("a/key", 6, _digest(BODY))
    assert_false(Bool(_taking(other, "mine")))
    assert_equal(_taking(other, "??").value(), bad)

    var long = BodyCheck("a/key", 6, _digest(BODY))
    assert_equal(_taking(long, "mine!!!").value(), bad)

    var short = BodyCheck("a/key", 6, _digest(BODY))
    assert_false(Bool(_taking(short, "mine")))
    assert_equal(short.finish().value(), bad)
    assert_false(Bool(short.finish()), "the hash is checked once")

    var after = BodyCheck("a/key", 6, _digest(BODY))
    assert_false(Bool(_taking(after, BODY)))
    assert_equal(_taking(after, "x").value(), bad)


def test_an_object_that_is_its_record_compares_the_same() raises:
    """An object of the record's length and SHA-256, in any chunks, is the
    same; one of the length and other bytes is not; one that ends short is
    not.
    Catches a comparison that takes the length for the bytes."""
    var same = CompareCheck(6, _digest(BODY))
    assert_true(_comparing(same, "min"))
    assert_true(_comparing(same, "e!!"))
    assert_true(same.same())

    var other = CompareCheck(6, _digest(BODY))
    assert_true(_comparing(other, "theirs"))
    assert_false(other.same())

    var short = CompareCheck(6, _digest(BODY))
    assert_true(_comparing(short, "min"))
    assert_false(short.same())


def test_an_object_longer_than_its_record_stops_the_comparison() raises:
    """The first byte past the record's length ends the read: `take` says stop,
    whatever came before.
    Catches a read of an object that is not the record's to its end."""
    var check = CompareCheck(6, _digest(BODY))
    assert_true(_comparing(check, "mine!!"))
    assert_false(_comparing(check, "!"))
    assert_false(check.same(), "an object that ran past its length is not the record's")
    var huge = CompareCheck(UInt64.MAX, _digest(BODY))
    assert_true(_comparing(huge, "mine"))
    assert_false(huge.same())


def test_an_error_names_its_kind_in_the_order_of_the_rust_variants() raises:
    """Each of the 16 kinds is named as its Rust variant is spelled, in the
    order of the Rust `Error`, and written with its text.
    Catches a kind named as another, and a text that is not written."""
    var names: List[String] = [
        "NotFound",
        "AlreadyExists",
        "Conflict",
        "PreconditionFailed",
        "Full",
        "Reserved",
        "InvalidKey",
        "InvalidSegment",
        "BadDigest",
        "TooLarge",
        "InvalidPart",
        "Unsupported",
        "SlowDown",
        "Denied",
        "Unavailable",
        "Other",
    ]
    var errors = copier_every_error()
    assert_equal(len(errors), COPY_ERR_KINDS)
    for i in range(len(errors)):
        assert_equal(errors[i].name(), names[i])
        assert_equal(String(errors[i]), String(names[i], "(\"k\")"))
    assert_true(CopyError(COPY_ERR_DENIED, "a") != CopyError(COPY_ERR_DENIED, "b"))
    assert_true(CopyError(COPY_ERR_DENIED, "a") != CopyError(COPY_ERR_OTHER, "a"))
    assert_true(CopyError(COPY_ERR_DENIED, "a") == CopyError(COPY_ERR_DENIED, "a"))


def test_each_value_is_written_as_the_rust_value_is() raises:
    """The records, how they passed, why they are kept, what a barrier waits
    for, the counts, the settings and the two errors are written in the text
    a test or a log reads.
    Catches a value whose text hides what it holds."""
    var digest = _digest("")
    var put = PutRecord(CopyWriteMode.create(), 3, digest)
    assert_equal(String(CopyWriteMode.create()), "Create")
    assert_equal(String(CopyWriteMode.replace()), "Replace")
    assert_equal(String(put), String("Put(Create, 3, ", digest, ")"))
    assert_equal(String(CopyAction.delete()), "Delete")
    assert_equal(String(CopyAction.put(put)), String(put))
    var record = CopyRecord(copier_seq(4), "k", OrderGroup("g"), CopyAction.delete(), 2)
    assert_equal(String(record), String(copier_seq(4), " k ", OrderGroup("g"), " Delete gen 2"))

    var passed: List[Passed] = [
        Passed.created(),
        Passed.same(),
        Passed.cancelled(),
        Passed.deleted(),
        Passed.lost(),
        Passed.dropped(),
        Passed.fenced(7),
    ]
    var names: List[String] = ["Created", "Same", "Cancelled", "Deleted", "Lost", "Dropped", "Fenced(7)"]
    for i in range(len(passed)):
        assert_equal(String(passed[i]), names[i])
        assert_equal(Int(passed[i].kind()), i)
        assert_equal(passed[i].is_fenced(), i == 6)
    assert_equal(String(PassedRecord(copier_seq(2), Passed.same())), String("(", copier_seq(2), ", Same)"))

    var error = CopyError(COPY_ERR_DENIED, "no")
    assert_equal(String(KeptWhy.conflict()), "Conflict")
    assert_equal(String(KeptWhy.refused(error.copy())), "Refused(Denied(\"no\"))")
    assert_equal(String(KeptWhy.read_back(error.copy())), "ReadBack(Denied(\"no\"))")
    assert_equal(String(KeptWhy.fenced(3, 4)), "Fenced { generation: 3, higher: 4 }")
    assert_equal(String(KeptRecord(copier_seq(1), "k", KeptWhy.conflict())), String(copier_seq(1), " k Conflict"))
    assert_equal(String(BarrierHold.kept()), "Kept")
    assert_equal(String(BarrierHold.waiting()), "Waiting")
    var waits = BarrierWaits(1)
    waits.kept.append(KeptRecord(copier_seq(1), "k", KeptWhy.conflict()))
    assert_equal(String(waits), String("unpassed 1, kept [", KeptRecord(copier_seq(1), "k", KeptWhy.conflict()), "]"))
    var counts = CopierCounts()
    counts.count(Passed.created())
    assert_true(String(counts).startswith("created 1, same 0, cancelled 0, deleted 0, lost 0, dropped 0, fenced 0"))
    assert_equal(
        String(CopierConfig(2, 3, 4, 5)), "copy_parallel 2, retry_min_ms 3, retry_max_ms 4, max_records 5"
    )
    assert_equal(String(CopierDropError.not_kept()), "the record is not kept: only a kept record is dropped")
    assert_equal(String(CopierDropError.not_held()), "no record of that number that has not passed")
    assert_equal(
        String(CopierCommitError.out_of_order(copier_seq(1), "k", copier_seq(2))),
        "record Seq(1) of k is not after the last record committed, Seq(2)",
    )
    assert_equal(
        String(CopierCommitError.full(copier_seq(1), "k", 9)),
        "the copier holds 9 records that have not passed; record Seq(1) of k is refused",
    )


def test_each_value_is_equal_only_to_itself() raises:
    """Two values are equal when every field the kind carries is, and not
    otherwise: a put and a delete, two modes, two reasons, two counts.
    Catches an equality that ignores a field, which would let a test pass on
    the wrong value."""
    var digest = _digest("a")
    var put = PutRecord(CopyWriteMode.create(), 3, digest)
    assert_true(put != PutRecord(CopyWriteMode.replace(), 3, digest))
    assert_true(put != PutRecord(CopyWriteMode.create(), 4, digest))
    assert_true(put != PutRecord(CopyWriteMode.create(), 3, _digest("b")))
    assert_true(CopyWriteMode.create() != CopyWriteMode.replace())
    assert_true(CopyAction.put(put) != CopyAction.delete())
    assert_true(CopyAction.delete() != CopyAction.put(put))
    assert_true(CopyAction.delete() == CopyAction.delete())
    assert_true(CopyAction.put(put) == CopyAction.put(put))
    assert_true(CopyAction.put(put).put_record() == put)
    assert_true(CopyAction.put(put).is_delete() == False)

    var record = CopyRecord(copier_seq(1), "k", OrderGroup("g"), CopyAction.delete(), 0)
    assert_true(record == record.copy())
    assert_true(record != CopyRecord(copier_seq(2), "k", OrderGroup("g"), CopyAction.delete(), 0))
    assert_true(record != CopyRecord(copier_seq(1), "j", OrderGroup("g"), CopyAction.delete(), 0))
    assert_true(record != CopyRecord(copier_seq(1), "k", OrderGroup("h"), CopyAction.delete(), 0))
    assert_true(record != CopyRecord(copier_seq(1), "k", OrderGroup("g"), CopyAction.put(put), 0))
    assert_true(record != CopyRecord(copier_seq(1), "k", OrderGroup("g"), CopyAction.delete(), 1))
    assert_true(record.is_delete())

    assert_true(Passed.fenced(1) != Passed.fenced(2))
    assert_true(Passed.created() != Passed.same())
    var error = CopyError(COPY_ERR_DENIED, "x")
    assert_true(KeptWhy.refused(error.copy()) != KeptWhy.read_back(error.copy()))
    assert_true(KeptWhy.refused(error.copy()) != KeptWhy.refused(CopyError(COPY_ERR_DENIED, "y")))
    assert_true(KeptWhy.fenced(1, 2) != KeptWhy.fenced(1, 3))
    assert_true(KeptWhy.fenced(1, 2) != KeptWhy.fenced(2, 2))
    assert_true(KeptWhy.fenced(1, 2).is_fenced())
    assert_true(KeptWhy.conflict().is_conflict())
    assert_true(KeptWhy.conflict() != KeptWhy.fenced(0, 0))
    assert_true(KeptRecord(copier_seq(1), "k", KeptWhy.conflict()) != KeptRecord(copier_seq(2), "k", KeptWhy.conflict()))
    assert_true(KeptRecord(copier_seq(1), "k", KeptWhy.conflict()) != KeptRecord(copier_seq(1), "j", KeptWhy.conflict()))
    assert_true(
        KeptRecord(copier_seq(1), "k", KeptWhy.conflict()) != KeptRecord(copier_seq(1), "k", KeptWhy.refused(error.copy()))
    )
    assert_true(PassedRecord(copier_seq(1), Passed.same()) != PassedRecord(copier_seq(2), Passed.same()))
    assert_true(PassedRecord(copier_seq(1), Passed.same()) != PassedRecord(copier_seq(1), Passed.created()))
    assert_true(BarrierHold.kept() != BarrierHold.waiting())

    var waits = BarrierWaits(1)
    assert_true(waits != BarrierWaits(2))
    var with_kept = BarrierWaits(1)
    with_kept.kept.append(KeptRecord(copier_seq(1), "k", KeptWhy.conflict()))
    assert_true(waits != with_kept)
    var other_kept = BarrierWaits(1)
    other_kept.kept.append(KeptRecord(copier_seq(2), "k", KeptWhy.conflict()))
    assert_true(with_kept != other_kept)

    var counts = CopierCounts()
    assert_true(counts == CopierCounts())
    var changed: List[CopierCounts] = [
        CopierCounts(),
        CopierCounts(),
        CopierCounts(),
        CopierCounts(),
        CopierCounts(),
        CopierCounts(),
        CopierCounts(),
        CopierCounts(),
        CopierCounts(),
    ]
    changed[0].created = 1
    changed[1].same = 1
    changed[2].cancelled = 1
    changed[3].deleted = 1
    changed[4].lost = 1
    changed[5].dropped = 1
    changed[6].fenced = 1
    changed[7].failed_attempts = 1
    changed[8].failures[3] = 1
    for i in range(len(changed)):
        assert_true(counts != changed[i], String(i))
    assert_equal(changed[8].failure_total(), UInt64(1))

    var config = CopierConfig(2, 3, 4, 5)
    assert_true(config != CopierConfig(3, 3, 4, 5))
    assert_true(config != CopierConfig(2, 4, 4, 5))
    assert_true(config != CopierConfig(2, 3, 5, 5))
    assert_true(config != CopierConfig(2, 3, 4, 6))
    assert_true(config == CopierConfig(2, 3, 4, 5))
    assert_true(CopierDropError.not_kept() != CopierDropError.not_held())
    assert_true(CopierDropError.not_kept().is_not_kept())
    var out = CopierCommitError.out_of_order(copier_seq(1), "k", copier_seq(2))
    assert_true(out != CopierCommitError.full(copier_seq(1), "k", 2))
    assert_true(out != CopierCommitError.out_of_order(copier_seq(3), "k", copier_seq(2)))
    assert_true(out != CopierCommitError.out_of_order(copier_seq(1), "j", copier_seq(2)))
    assert_true(out != CopierCommitError.out_of_order(copier_seq(1), "k", copier_seq(4)))
    assert_true(CopierCommitError.full(copier_seq(1), "k", 2) != CopierCommitError.full(copier_seq(1), "k", 3))
    assert_true(CopierCommitError.full(copier_seq(1), "k", 2).is_full())
    assert_false(out.is_full())


def test_a_config_below_one_is_taken_as_one() raises:
    """A count of copies or records below 1 is taken as 1, so that a copier
    that is told 0 still copies; the waits are as given.
    Catches a copier that is made unable to start a copy."""
    var config = CopierConfig(0, 5, 6, -3)
    assert_equal(config.copy_parallel, 1)
    assert_equal(config.max_records, 1)
    assert_equal(config.retry_min_ms, UInt64(5))
    assert_equal(config.retry_max_ms, UInt64(6))


def test_each_call_and_each_answer_is_written_by_its_kind() raises:
    """A call is written with its kind's name, its record and its key; an answer
    with its kind's name, and the error where it carries one.
    Catches a call or an answer whose text names another kind."""
    var digest = _digest("a")
    assert_equal(String(CopyCall.notice(copier_seq(1), "k", 3)), String("notice ", copier_seq(1), " k"))
    assert_equal(String(CopyCall.head(copier_seq(1), "k", True)), String("head ", copier_seq(1), " k"))
    assert_equal(
        String(CopyCall.put(copier_seq(1), "k", 1, digest, COND_TAG, "t", 2)), String("put ", copier_seq(1), " k")
    )
    assert_equal(String(CopyCall.delete(copier_seq(1), "k")), String("delete ", copier_seq(1), " k"))
    assert_equal(String(CopyCall.delete_if_match(copier_seq(1), "k", "t")), String("delete_if_match ", copier_seq(1), " k"))
    assert_equal(String(CopyCall.read_compare(copier_seq(1), "k", 1, digest)), String("read_compare ", copier_seq(1), " k"))
    var put = CopyCall.put(copier_seq(1), "k", 1, digest, COND_TAG, "t", 2)
    assert_equal(put.tag, "t")
    assert_equal(put.generation, UInt64(2))
    assert_equal(put.len, UInt64(1))

    var error = CopyError(COPY_ERR_DENIED, "no")
    var shown = String(error)
    assert_equal(String(CopyAnswer.noticed()), "noticed")
    assert_equal(String(CopyAnswer.head_found(CopyHeadMeta(1, "t", Optional[UInt64]()))), "head_found")
    assert_equal(String(CopyAnswer.head_failed(error.copy())), String("head_failed ", shown))
    assert_equal(String(CopyAnswer.put_made()), "put_made")
    assert_equal(String(CopyAnswer.put_failed(error.copy())), String("put_failed ", shown))
    assert_equal(String(CopyAnswer.body_failed(error.copy())), String("body_failed ", shown))
    assert_equal(String(CopyAnswer.delete_made()), "delete_made")
    assert_equal(String(CopyAnswer.delete_failed(error.copy())), String("delete_failed ", shown))
    assert_equal(String(CopyAnswer.compared(True)), "compared")
    assert_equal(String(CopyAnswer.compare_failed(error.copy())), String("compare_failed ", shown))
    assert_true(CopyAnswer.compared(True).same)
    assert_false(CopyAnswer.compared(False).same)


def test_a_barrier_scope_holds_its_group_every_record_or_its_key() raises:
    """A barrier of a group holds the records of that group and of its key; a
    barrier of every record holds all; a barrier of no key holds only its
    group.
    Catches a scope that holds a record of another group with another key."""
    var g = BarrierScope.group(OrderGroup("g"))
    assert_true(g.holds(OrderGroup("g"), Optional[String](), "x"))
    assert_false(g.holds(OrderGroup("h"), Optional[String](), "x"))
    assert_true(g.holds(OrderGroup("h"), Optional[String]("x"), "x"))
    assert_false(g.holds(OrderGroup("h"), Optional[String]("y"), "x"))
    assert_false(g.is_all())
    assert_equal(g.members(), OrderGroup("g"))
    var every = BarrierScope.every()
    assert_true(every.is_all())
    assert_true(every.holds(OrderGroup("h"), Optional[String](), "x"))


def test_an_answer_the_attempt_does_not_wait_for_is_not_taken() raises:
    """An answer for a record with no attempt in flight, of a kind the attempt
    does not wait for, or after the copier cut its copies, changes nothing and
    says so.
    Catches a stray answer that passes a record that was never copied, or one
    that moves an attempt on out of its order."""
    var rig = CopierRig.replacing(copier_rig_config())
    assert_false(rig.copier.answered(copier_seq(1), CopyAnswer.put_made()))
    rig.put(1, "k", BODY, CopyWriteMode.create())
    assert_false(rig.copier.answered(copier_seq(1), CopyAnswer.put_made()), "not polled yet")
    var call = rig.copier.poll()
    assert_true(Bool(call))
    assert_equal(call.value().kind, CALL_PUT)
    assert_false(rig.copier.answered(copier_seq(1), CopyAnswer.delete_made()), "not the answer to a put")
    assert_false(rig.copier.answered(copier_seq(1), CopyAnswer.noticed()))
    assert_false(rig.copier.answered(copier_seq(2), CopyAnswer.put_made()))
    assert_false(Bool(rig.copier.poll()), "the put is not answered: nothing more is asked")
    assert_true(rig.copier.answered(copier_seq(1), CopyAnswer.put_made()))
    assert_false(rig.copier.answered(copier_seq(1), CopyAnswer.put_made()), "answered once")
    assert_equal(rig.copier.counts().created, 1)

    rig.put(2, "j", BODY, CopyWriteMode.create())
    var second = rig.copier.poll()
    assert_true(Bool(second))
    rig.copier.cut()
    assert_false(rig.copier.answered(copier_seq(2), CopyAnswer.put_made()), "the copy was cut")
    assert_equal(rig.copier.unpassed(), 1)


def test_the_wait_until_a_retry_counts_down_with_the_clock() raises:
    """The copier tells how long until a record waiting for a retry may start:
    the wait itself at first, less as the clock moves, and 0 once it is due;
    none when nothing waits.
    Catches a wait that does not shrink with the clock, or that wraps once the
    clock is past it."""
    var rig = CopierRig.replacing(copier_rig_config())
    assert_false(Bool(rig.copier.wait_ms()))
    rig.upstream.fail_next(COPIER_OP_PUT, 1)
    rig.put(1, "k", BODY, CopyWriteMode.create())
    rig.run()
    assert_equal(rig.copier.wait_ms().value(), UInt64(1000))
    rig.clock.advance_ns(400_000_000)
    assert_equal(rig.copier.wait_ms().value(), UInt64(600))
    rig.clock.advance_ns(900_000_000)
    assert_equal(rig.copier.wait_ms().value(), UInt64(0))
    rig.run()
    assert_equal(rig.copier.unpassed(), 0)
    assert_false(Bool(rig.copier.wait_ms()))


def test_a_copier_is_told_what_to_do_with_what_it_holds() raises:
    """A copier gives the number of its last record, the records a barrier
    waits for, the hold of a barrier and the watermark of a group as its queue
    does.
    Catches a method of the copier that does not reach its queue."""
    var rig = CopierRig.replacing(copier_rig_config())
    assert_equal(rig.copier.last(), OutboxSeq.ZERO)
    rig.store().put("x", "theirs")
    rig.put(1, "x", BODY, CopyWriteMode.create())
    rig.put(2, "y", BODY, CopyWriteMode.create())
    assert_equal(rig.copier.last(), copier_seq(2))
    var scope = BarrierScope.group(OrderGroup("g"))
    assert_equal(rig.copier.waits(scope, Optional[String](), copier_seq(2)), BarrierWaits(2))
    assert_equal(String(rig.copier.hold(scope, Optional[String](), copier_seq(2)).value()), "Waiting")
    rig.run()
    var waits = rig.copier.waits(scope, Optional[String](), copier_seq(2))
    assert_equal(waits.unpassed, 1)
    assert_equal(len(waits.kept), 1)
    assert_equal(String(rig.copier.hold(scope, Optional[String](), copier_seq(2)).value()), "Kept")
    assert_true(rig.copier.lose(copier_seq(1)), "a kept record is lost like a waiting one")
    assert_equal(len(rig.copier.kept()), 0)
    assert_false(rig.copier.lose(copier_seq(1)), "already passed")
    rig.put(3, "z", BODY, CopyWriteMode.create())
    rig.copier.stop()
    assert_true(rig.copier.lose(copier_seq(3)))


def test_the_doubles_name_their_operations_and_refuse_what_is_not_shelved() raises:
    """The upstream double names its operations, gives the bytes of an object
    and its generation, and a put whose record has no body shelved is an error of
    the test, not an answer.
    Catches a double that gives an answer where the test did not set one up."""
    assert_equal(copier_op_name(COPIER_OP_PUT), "Put")
    assert_equal(copier_op_name(COPIER_OP_GET), "Get")
    var store = CopierStore()
    store.seed("k", "text", 5)
    assert_equal(store.generation_of("k").value(), UInt64(5))
    store.put("j", "text")
    assert_false(Bool(store.generation_of("j")))
    var absent = False
    try:
        _ = store.generation_of("missing")
    except e:
        absent = True
        assert_equal(String(e), "CopierError: no object under missing")
    assert_true(absent)
    var up = CopierUpstream(store.copy())
    var shelf = CopierShelf()
    var call = CopyCall.put(copier_seq(1), "n", 1, _digest("a"), COND_TAG, "", 0)
    var raised = False
    try:
        _ = up.serve(call, shelf)
    except e:
        raised = True
        assert_equal(String(e), String("CopierError: no body shelved for ", copier_seq(1)))
    assert_true(raised)


def test_an_attempts_end_is_equal_only_to_the_same_end_and_is_written() raises:
    """Two ends of an attempt are equal when they are of one kind and hold the
    same; each is written with its kind.
    Catches an end taken for another, which would let a test pass on the wrong
    end of an attempt."""
    var error = CopyError(COPY_ERR_DENIED, "no")
    assert_true(AttemptEnd.passed(Passed.same()) != AttemptEnd.retry(error.copy()))
    assert_true(AttemptEnd.retry(error.copy()) != AttemptEnd.kept(KeptWhy.conflict()))
    assert_true(AttemptEnd.kept(KeptWhy.conflict()) != AttemptEnd.passed(Passed.same()))
    assert_true(AttemptEnd.passed(Passed.same()) != AttemptEnd.passed(Passed.created()))
    assert_true(AttemptEnd.retry(error.copy()) != AttemptEnd.retry(CopyError(COPY_ERR_DENIED, "x")))
    assert_true(AttemptEnd.kept(KeptWhy.conflict()) != AttemptEnd.kept(KeptWhy.fenced(1, 2)))
    assert_equal(String(AttemptEnd.passed(Passed.same())), "Passed(Same)")
    assert_equal(String(AttemptEnd.retry(error.copy())), "Retry(Denied(\"no\"))")
    assert_equal(String(AttemptEnd.kept(KeptWhy.conflict())), "Kept(Conflict)")


def test_the_upstream_double_answers_as_the_memory_backend_does() raises:
    """The double refuses a tag put or a delete on a tag where the key is not
    there (404), a tag put where the backend keeps no generations
    (unsupported), a read of an object that is not the record's length at the
    first or the second chunk, and a release of a gate that holds nothing; a
    plan of failures for one kind is replaced by a new one for it and kept for
    the others.
    Catches a double that answers a call it should refuse, which would hide a
    copier that sends the wrong call."""
    var store = CopierStore()
    var up = CopierUpstream(store.copy())
    var shelf = CopierShelf()
    shelf.body(copier_seq(1), BODY)
    var digest = _digest(BODY)
    var tagged = CopyCall.put(copier_seq(1), "n", 6, digest, COND_TAG, "tag", 0)
    var served = up.serve(tagged, shelf)
    assert_equal(served.answer.error, CopyError(COPY_ERR_NOT_FOUND, "n"))
    var gone = up.serve(CopyCall.delete_if_match(copier_seq(1), "n", "tag"), shelf)
    assert_equal(gone.answer.error, CopyError(COPY_ERR_NOT_FOUND, "n"))

    var plain = CopierUpstream(store.copy(), replaces=False, generations=False)
    store.put("n", BODY)
    var refused = plain.serve(tagged, shelf)
    assert_equal(refused.answer.error.kind, COPY_ERR_UNSUPPORTED)
    var absent = plain.serve(CopyCall.put(copier_seq(1), "m", 6, digest, COND_ABSENT, "", 2), shelf)
    assert_equal(absent.answer.error.kind, COPY_ERR_UNSUPPORTED)

    # An object of the record's length and other bytes, and a longer one.
    store.put("o", "theirs")
    var other = up.serve(CopyCall.read_compare(copier_seq(1), "o", 6, digest), shelf)
    assert_false(other.answer.same)
    store.put("long", "much longer than the record")
    var first = up.serve(CopyCall.read_compare(copier_seq(1), "long", 2, digest), shelf)
    assert_false(first.answer.same)
    var second = up.serve(CopyCall.read_compare(copier_seq(1), "long", 20, digest), shelf)
    assert_false(second.answer.same)

    var planned = CopierUpstream(store.copy())
    planned.fail_next(COPIER_OP_PUT, 2)
    planned.fail_next_with(COPIER_OP_HEAD, CopyError(COPY_ERR_DENIED, "h"))
    planned.fail_next(COPIER_OP_PUT, 1)
    var head = planned.serve(CopyCall.head(copier_seq(1), "n", False), shelf)
    assert_equal(head.answer.error, CopyError(COPY_ERR_DENIED, "h"))
    var put = planned.serve(CopyCall.put(copier_seq(1), "z", 6, digest, COND_ABSENT, "", 0), shelf)
    assert_equal(put.answer.error.kind, COPY_ERR_UNAVAILABLE)
    var after = planned.serve(CopyCall.put(copier_seq(1), "z", 6, digest, COND_ABSENT, "", 0), shelf)
    assert_equal(after.answer.kind, ANSWER_PUT_MADE, "the later plan replaced the earlier one")

    var held = planned.gate(COPIER_OP_DELETE_IF_MATCH, "n")
    assert_false(planned.release(held))
    assert_false(planned.release_with(held, CopyError(COPY_ERR_DENIED, "x")))
    var taken = planned.serve(CopyCall.delete_if_match(copier_seq(1), "n", "t"), shelf)
    assert_true(taken.parked)
    assert_true(planned.release(held))
    assert_false(planned.release(held), "released once")


def test_an_attempt_run_alone_fails_where_a_gate_holds_its_call() raises:
    """`copier_run_attempt` is for an attempt nothing holds: a gate that takes one of
    its calls is an error of the test.
    Catches an attempt run alone that goes on with a call that never
    answered."""
    var up = CopierUpstream(CopierStore())
    _ = up.gate(COPIER_OP_PUT, "k")
    var shelf = CopierShelf()
    shelf.body(copier_seq(1), BODY)
    var record = CopyRecord(copier_seq(1), "k", OrderGroup("g"), copier_put_of(BODY, CopyWriteMode.create()), 0)
    var raised = False
    try:
        _ = copier_run_attempt(up, shelf, record^)
    except e:
        raised = True
        assert_equal(String(e), "CopierError: a gate held a call of an attempt run alone")
    assert_true(raised)


def test_a_missing_object_is_an_error_of_the_test() raises:
    """The bytes of an object that is not there are an error of the test.
    Catches a double that gives empty bytes for a key that was never
    written."""
    var store = CopierStore()
    var raised = False
    try:
        _ = store.bytes_of("missing")
    except e:
        raised = True
        assert_equal(String(e), "CopierError: no object under missing")
    assert_true(raised)


def main() raises:
    test_a_body_that_is_its_record_passes_its_check()
    test_a_body_of_other_bytes_or_another_length_fails_its_check_naming_the_key()
    test_an_object_that_is_its_record_compares_the_same()
    test_an_object_longer_than_its_record_stops_the_comparison()
    test_an_error_names_its_kind_in_the_order_of_the_rust_variants()
    test_each_value_is_written_as_the_rust_value_is()
    test_each_value_is_equal_only_to_itself()
    test_a_config_below_one_is_taken_as_one()
    test_each_call_and_each_answer_is_written_by_its_kind()
    test_a_barrier_scope_holds_its_group_every_record_or_its_key()
    test_an_answer_the_attempt_does_not_wait_for_is_not_taken()
    test_the_wait_until_a_retry_counts_down_with_the_clock()
    test_a_copier_is_told_what_to_do_with_what_it_holds()
    test_the_doubles_name_their_operations_and_refuse_what_is_not_shelved()
    test_an_attempts_end_is_equal_only_to_the_same_end_and_is_written()
    test_the_upstream_double_answers_as_the_memory_backend_does()
    test_an_attempt_run_alone_fails_where_a_gate_holds_its_call()
    test_a_missing_object_is_an_error_of_the_test()
    print("test_copier_values: PASS")
