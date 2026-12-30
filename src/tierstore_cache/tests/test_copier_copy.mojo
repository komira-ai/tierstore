# =============================================================================
# test_copier_copy.mojo: one attempt of a copy against a bucket that fails the
# calls a test names: which answers are retried and which keep the record
# (docs/design/ack-levels.md 7.2), the failures of the read-back of 7.4, and the
# attempt of a record with a generation (docs/design/write-behind-ownership.md
# 5.1 and 5.2): what it sends, in which order, and what it does with each
# answer.
#
# Ports crates/tierstore/src/outbox_copier/copy_tests.rs, one test for one with
# the same names (prefixed test_) and every assertion. The Rust tests call
# `attempt` on a store; `copier_run_attempt` (copier_testing.mojo) runs a `CopyAttempt`
# on a `CopierUpstream` and gives how it ended. The Rust `Same` bodies (the
# record's body, given back for every record) are the shelf's body of record 1;
# `Failing` is a shelf whose body of record 1 cannot be opened, breaks, or
# ends short.
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true
from tierstore_cache.outbox_seq import OrderGroup, OutboxSeq

from tierstore_cache.copier_copy import AttemptEnd
from tierstore_cache.copier_error import (
    COPY_ERR_ALREADY_EXISTS,
    COPY_ERR_CONFLICT,
    COPY_ERR_DENIED,
    COPY_ERR_NOT_FOUND,
    COPY_ERR_OTHER,
    COPY_ERR_PRECONDITION_FAILED,
    COPY_ERR_UNAVAILABLE,
    COPY_ERR_UNSUPPORTED,
    CopyError,
)
from tierstore_cache.copier_failure import CopyFailure
from tierstore_cache.copier_testing import (
    CopierTold,
    copier_every_error,
    copier_every_error_retried,
    copier_put_of,
    copier_run_attempt,
    copier_seq,
)
from tierstore_cache.copier_testing_upstream import (
    CopierStore,
    CopierUpstream,
    COPIER_OP_DELETE,
    COPIER_OP_DELETE_IF_MATCH,
    COPIER_OP_GET,
    COPIER_OP_HEAD,
    COPIER_OP_PUT,
    COPIER_OP_PUT_IF_MATCH,
    CopierShelf,
    copier_text_bytes,
)
from tierstore_cache.copier_values import (
    CopyAction,
    CopyRecord,
    CopyWriteMode,
    KeptWhy,
    Passed,
)

comptime BODY = "mine!!"
comptime OTHER = "theirs"


def _record(var action: CopyAction) -> CopyRecord:
    """Record 1 of the key `k` in group `g`, at no generation."""
    return CopyRecord(copier_seq(1), "k", OrderGroup("g"), action^, 0)


def _put(mode: CopyWriteMode) -> CopyRecord:
    return _record(copier_put_of(BODY, mode))


def _delete() -> CopyRecord:
    return _record(CopyAction.delete())


def _at(generation: UInt64, var record: CopyRecord) -> CopyRecord:
    """The record `record`, at `generation`."""
    record.generation = generation
    return record^


def _shelf() -> CopierShelf:
    """The body of record 1 is `BODY`."""
    var shelf = CopierShelf()
    shelf.body(copier_seq(1), BODY)
    return shelf^


def _upstream() -> CopierUpstream:
    """A memory bucket under a counter of the calls that reach it."""
    return CopierUpstream(CopierStore())


def _judged(var error: CopyError, retried: Bool) -> AttemptEnd:
    """How an attempt ends that meets `error`."""
    if retried:
        return AttemptEnd.retry(error^)
    return AttemptEnd.kept(KeptWhy.refused(error^))


def _gen_of(store: CopierStore, key: String) raises -> Int:
    """The generation of the object under `key`, or -1 for none."""
    var held = store.generation_of(key)
    if not held:
        return -1
    return Int(held.value())


def _is_read_back(end: AttemptEnd) -> Bool:
    return end.is_kept() and end.why.is_read_back()


def _is_refused(end: AttemptEnd, kind: UInt8) -> Bool:
    return end.is_kept() and end.why.is_refused() and end.why.error.kind == kind


def test_each_failure_of_a_put_or_a_delete_is_retried_or_kept() raises:
    """7.2: a plain put or a delete that fails is retried when the failure can
    pass (404, 409, full, busy, unavailable) and kept as a refusal when it will
    not (412, 403, 400s, a call the store does not do); a delete of a key that
    is not there has passed.
    Catches an answer that will not change that is retried for ever, one that
    can pass that keeps a record, and a delete of an absent key that is not
    taken as done."""
    var errors = copier_every_error()
    var retried = copier_every_error_retried()
    for i in range(len(errors)):
        var error = errors[i].copy()
        var up = _upstream()
        up.fail_next_with(COPIER_OP_PUT, error.copy())
        var got = copier_run_attempt(up, _shelf(), _put(CopyWriteMode.replace()))
        assert_equal(got, _judged(error.copy(), retried[i]), String("put: ", error))

        var gone = _upstream()
        gone.fail_next_with(COPIER_OP_DELETE, error.copy())
        var deleted = copier_run_attempt(gone, _shelf(), _delete())
        var expected = AttemptEnd.passed(Passed.deleted()) if error.kind == COPY_ERR_NOT_FOUND else _judged(
            error.copy(), retried[i]
        )
        assert_equal(deleted, expected, String("delete: ", error))


def test_a_failed_head_or_read_back_of_a_key_found_upstream_is_retried() raises:
    """7.4: a HEAD or a read of the key found upstream that fails is a failed
    attempt, retried, whatever its error.
    Catches a refusal kept as a conflict when the check of the key found was
    what failed."""
    var denied = CopyError(COPY_ERR_DENIED, "AccessDenied")
    var ops: List[UInt8] = [COPIER_OP_HEAD, COPIER_OP_GET]
    for i in range(len(ops)):
        var up = _upstream()
        up.store.put("k", OTHER)
        up.fail_next_with(ops[i], denied.copy())
        var got = copier_run_attempt(up, _shelf(), _put(CopyWriteMode.create()))
        assert_equal(got, AttemptEnd.retry(denied.copy()), String(ops[i]))


def test_an_acknowledged_copy_passes() raises:
    """A copy that is acknowledged passes as created, a put as a put and a
    delete as a delete.
    Catches a copy that is acknowledged and not passed, and one that sends
    other calls than its own."""
    var up = _upstream()
    var got = copier_run_attempt(up, _shelf(), _put(CopyWriteMode.create()))
    assert_equal(got, AttemptEnd.passed(Passed.created()))
    assert_equal(up.store.bytes_of("k"), copier_text_bytes(BODY))
    var gone = copier_run_attempt(up, _shelf(), _delete())
    assert_equal(gone, AttemptEnd.passed(Passed.deleted()))
    assert_equal(up.ops(), [COPIER_OP_PUT, COPIER_OP_DELETE])
    assert_equal(up.ops_on("k"), [COPIER_OP_PUT, COPIER_OP_DELETE])


def test_each_failure_of_a_generation_write_is_judged_or_sends_head_again() raises:
    """5.2: a plain put or a delete at a generation that fails is judged as
    one without: retried when the failure can pass and kept when it will not; a
    412, 404 or 409 (and for a put of an absent key the 412 of `If-None-Match`)
    says the key changed, so the HEAD is sent again and the second round makes
    the copy. A create-only copy judges every answer as a create-only copy does.
    Catches an answer that says the key changed that ends the attempt, one that
    does not that sends another round, and a create-only copy at a generation
    that sends a HEAD."""
    var errors = copier_every_error()
    var retried = copier_every_error_retried()
    for i in range(len(errors)):
        var error = errors[i].copy()
        var kind = error.kind
        var up = _upstream()
        up.fail_next_with(COPIER_OP_PUT, error.copy())
        var got = copier_run_attempt(up, _shelf(), _at(3, _put(CopyWriteMode.replace())))
        var again = (
            kind == COPY_ERR_NOT_FOUND
            or kind == COPY_ERR_ALREADY_EXISTS
            or kind == COPY_ERR_CONFLICT
            or kind == COPY_ERR_PRECONDITION_FAILED
        )
        var expected = AttemptEnd.passed(Passed.created()) if again else _judged(error.copy(), retried[i])
        assert_equal(got, expected, String("put: ", error))

        var gone = _upstream()
        gone.store.seed("k", OTHER, 3)
        gone.fail_next_with(COPIER_OP_DELETE_IF_MATCH, error.copy())
        var deleted = copier_run_attempt(gone, _shelf(), _at(3, _delete()))
        var delete_again = (
            kind == COPY_ERR_NOT_FOUND or kind == COPY_ERR_CONFLICT or kind == COPY_ERR_PRECONDITION_FAILED
        )
        var delete_expected = AttemptEnd.passed(Passed.deleted()) if delete_again else _judged(
            error.copy(), retried[i]
        )
        assert_equal(deleted, delete_expected, String("delete: ", error))

        if kind == COPY_ERR_ALREADY_EXISTS:
            continue
        var create = _upstream()
        create.fail_next_with(COPIER_OP_PUT, error.copy())
        var made = copier_run_attempt(create, _shelf(), _at(3, _put(CopyWriteMode.create())))
        assert_equal(made, _judged(error.copy(), retried[i]), String("create-only: ", error))
        assert_equal(create.ops(), [COPIER_OP_PUT], String("create-only: ", error))


def test_a_create_only_copy_at_a_generation_writes_it_with_no_head() raises:
    """5.1: a create-only copy at a generation is a put that fills an absent
    key and keeps the generation as the object's metadata; no HEAD comes before
    it.
    Catches a create-only copy that sends a HEAD first, and one that does not
    keep the generation."""
    var up = _upstream()
    var got = copier_run_attempt(up, _shelf(), _at(3, _put(CopyWriteMode.create())))
    assert_equal(got, AttemptEnd.passed(Passed.created()))
    assert_equal(up.ops(), [COPIER_OP_PUT])
    assert_equal(up.store.bytes_of("k"), copier_text_bytes(BODY))
    assert_equal(_gen_of(up.store, "k"), 3)


def test_a_create_only_copy_at_a_generation_finds_the_same_bytes_or_a_conflict() raises:
    """5.1 and 7.4: a create-only copy at a generation that finds its key held
    is copied whatever generation holds it: its own bytes pass it as the same,
    other bytes of the size or of another size are a conflict that is kept
    (never sent again, the object left as it was).
    Catches a generation that decides whether a key found is the record's own,
    and a conflict that overwrites."""
    var record = _at(3, _put(CopyWriteMode.create()))
    var same = _upstream()
    same.store.seed("k", BODY, 7)
    assert_equal(copier_run_attempt(same, _shelf(), record.copy()), AttemptEnd.passed(Passed.same()))
    assert_equal(same.ops(), [COPIER_OP_PUT, COPIER_OP_HEAD, COPIER_OP_GET])
    assert_equal(_gen_of(same.store, "k"), 7)

    var other = _upstream()
    other.store.seed("k", OTHER, 2)
    assert_equal(copier_run_attempt(other, _shelf(), record.copy()), AttemptEnd.kept(KeptWhy.conflict()))
    assert_equal(other.ops(), [COPIER_OP_PUT, COPIER_OP_HEAD, COPIER_OP_GET])
    assert_equal(other.store.bytes_of("k"), copier_text_bytes(OTHER))
    assert_equal(_gen_of(other.store, "k"), 2)

    var size = _upstream()
    size.store.seed("k", "another size", 2)
    assert_equal(copier_run_attempt(size, _shelf(), record.copy()), AttemptEnd.kept(KeptWhy.conflict()))
    assert_equal(size.ops(), [COPIER_OP_PUT, COPIER_OP_HEAD])
    assert_equal(size.store.bytes_of("k"), copier_text_bytes("another size"))


def test_a_failed_head_of_a_generation_write_is_retried_and_sends_nothing() raises:
    """5.2: a HEAD that fails is a failed attempt that is retried, whatever its
    error, and nothing is sent after it; a HEAD that finds no object is not a
    failure.
    Catches a write sent after a HEAD that failed, and a refusal of the HEAD
    kept as the record's."""
    var errors: List[CopyError] = [CopyError(COPY_ERR_DENIED, "AccessDenied"), CopyError(COPY_ERR_UNAVAILABLE, "down")]
    for i in range(len(errors)):
        var up = _upstream()
        up.store.seed("k", OTHER, 1)
        up.fail_next_with(COPIER_OP_HEAD, errors[i].copy())
        var put = copier_run_attempt(up, _shelf(), _at(3, _put(CopyWriteMode.replace())))
        assert_equal(put, AttemptEnd.retry(errors[i].copy()))
        assert_equal(up.ops(), [COPIER_OP_HEAD])

        up.fail_next_with(COPIER_OP_HEAD, errors[i].copy())
        var gone = copier_run_attempt(up, _shelf(), _at(3, _delete()))
        assert_equal(gone, AttemptEnd.retry(errors[i].copy()))
        assert_equal(up.ops(), [COPIER_OP_HEAD, COPIER_OP_HEAD])
        assert_equal(up.store.bytes_of("k"), copier_text_bytes(OTHER))


def test_a_plain_put_at_a_generation_of_an_absent_key_is_sent_create_only() raises:
    """5.2: a plain put at a generation whose HEAD finds no object is sent
    create-only.
    Catches a put of an absent key sent under a tag it does not have."""
    var up = _upstream()
    var got = copier_run_attempt(up, _shelf(), _at(3, _put(CopyWriteMode.replace())))
    assert_equal(got, AttemptEnd.passed(Passed.created()))
    assert_equal(up.ops(), [COPIER_OP_HEAD, COPIER_OP_PUT])
    assert_equal(up.store.bytes_of("k"), copier_text_bytes(BODY))
    assert_equal(_gen_of(up.store, "k"), 3)


def test_a_plain_put_at_a_generation_replaces_an_object_of_an_equal_or_lower_one() raises:
    """5.2: a plain put at a generation replaces the object its HEAD showed if
    that was written at the same generation, at a lower one, or at none, and
    the new object keeps the record's generation.
    Catches a put that is fenced by an equal or lower generation, and one that
    loses the generation."""
    var held: List[Int] = [3, 2, -1]
    for i in range(len(held)):
        var up = _upstream()
        if held[i] >= 0:
            up.store.seed("k", OTHER, UInt64(held[i]))
        else:
            up.store.put("k", OTHER)
        var got = copier_run_attempt(up, _shelf(), _at(3, _put(CopyWriteMode.replace())))
        assert_equal(got, AttemptEnd.passed(Passed.created()), String(held[i]))
        assert_equal(up.ops(), [COPIER_OP_HEAD, COPIER_OP_PUT_IF_MATCH], String(held[i]))
        assert_equal(up.store.bytes_of("k"), copier_text_bytes(BODY))
        assert_equal(_gen_of(up.store, "k"), 3)


def test_a_plain_put_at_a_generation_below_the_heads_is_fenced_and_sends_nothing() raises:
    """5.2: a plain put at a generation whose HEAD shows a higher one is passed
    as fenced with that generation: nothing is sent after the HEAD, and the
    object is as it was.
    Catches a lower generation that overwrites a higher one."""
    var up = _upstream()
    up.store.seed("k", OTHER, 4)
    var got = copier_run_attempt(up, _shelf(), _at(3, _put(CopyWriteMode.replace())))
    assert_equal(got, AttemptEnd.passed(Passed.fenced(4)))
    assert_equal(up.ops(), [COPIER_OP_HEAD])
    assert_equal(up.store.bytes_of("k"), copier_text_bytes(OTHER))
    assert_equal(_gen_of(up.store, "k"), 4)


def test_a_delete_at_a_generation_of_an_absent_key_passes_with_nothing_sent() raises:
    """5.2: a delete at a generation of a key that is not there has passed
    with no delete sent.
    Catches a delete sent for a key the HEAD found absent."""
    var up = _upstream()
    var got = copier_run_attempt(up, _shelf(), _at(3, _delete()))
    assert_equal(got, AttemptEnd.passed(Passed.deleted()))
    assert_equal(up.ops(), [COPIER_OP_HEAD])


def test_a_delete_at_a_generation_is_sent_on_the_tag_unless_the_head_shows_a_higher_one() raises:
    """5.2: a delete at a generation deletes the object its HEAD showed, on its
    tag, if that was written at an equal or lower generation or at none; one of
    a higher generation is fenced and stays.
    Catches a delete that is not on the tag, and one that removes an object of
    a higher generation."""
    var held: List[Int] = [3, 1, -1]
    for i in range(len(held)):
        var up = _upstream()
        if held[i] >= 0:
            up.store.seed("k", OTHER, UInt64(held[i]))
        else:
            up.store.put("k", OTHER)
        var got = copier_run_attempt(up, _shelf(), _at(3, _delete()))
        assert_equal(got, AttemptEnd.passed(Passed.deleted()), String(held[i]))
        assert_equal(up.ops(), [COPIER_OP_HEAD, COPIER_OP_DELETE_IF_MATCH], String(held[i]))
        assert_false(up.store.held("k"), String(held[i]))

    var fenced = _upstream()
    fenced.store.seed("k", OTHER, 5)
    var got = copier_run_attempt(fenced, _shelf(), _at(3, _delete()))
    assert_equal(got, AttemptEnd.passed(Passed.fenced(5)))
    assert_equal(fenced.ops(), [COPIER_OP_HEAD])
    assert_equal(fenced.store.bytes_of("k"), copier_text_bytes(OTHER))


def test_a_write_that_finds_the_key_changed_sends_head_again() raises:
    """5.2: a write that finds the key changed since the HEAD (412, 404 or 409;
    for a put of an absent key, the 412 of `If-None-Match`) sends HEAD again,
    then the write again.
    Catches a change of the key that ends the attempt, and a second round that
    does not look again."""
    var errors: List[CopyError] = [
        CopyError(COPY_ERR_PRECONDITION_FAILED, "k"),
        CopyError(COPY_ERR_NOT_FOUND, "k"),
        CopyError(COPY_ERR_CONFLICT, "k"),
    ]
    for i in range(len(errors)):
        var up = _upstream()
        up.store.seed("k", OTHER, 1)
        up.fail_next_with(COPIER_OP_PUT_IF_MATCH, errors[i].copy())
        var put = copier_run_attempt(up, _shelf(), _at(3, _put(CopyWriteMode.replace())))
        assert_equal(put, AttemptEnd.passed(Passed.created()), String(errors[i]))
        assert_equal(up.ops(), [COPIER_OP_HEAD, COPIER_OP_PUT_IF_MATCH, COPIER_OP_HEAD, COPIER_OP_PUT_IF_MATCH], String(errors[i]))

        var gone = _upstream()
        gone.store.seed("k", OTHER, 1)
        gone.fail_next_with(COPIER_OP_DELETE_IF_MATCH, errors[i].copy())
        var deleted = copier_run_attempt(gone, _shelf(), _at(3, _delete()))
        assert_equal(deleted, AttemptEnd.passed(Passed.deleted()), String(errors[i]))
        assert_equal(gone.ops(), [COPIER_OP_HEAD, COPIER_OP_DELETE_IF_MATCH, COPIER_OP_HEAD, COPIER_OP_DELETE_IF_MATCH], String(errors[i]))

    var absent = _upstream()
    absent.fail_next_with(COPIER_OP_PUT, CopyError(COPY_ERR_ALREADY_EXISTS, "k"))
    var got = copier_run_attempt(absent, _shelf(), _at(3, _put(CopyWriteMode.replace())))
    assert_equal(got, AttemptEnd.passed(Passed.created()))
    assert_equal(absent.ops(), [COPIER_OP_HEAD, COPIER_OP_PUT, COPIER_OP_HEAD, COPIER_OP_PUT])


def test_eight_rounds_that_never_settle_are_retried_as_a_conflict() raises:
    """5.2: eight rounds in which the key changes each time end the attempt as
    a conflict that is retried later; nothing was written or deleted.
    Catches a ninth round, an end that keeps the record, and one that counts
    under another reason than a conflict."""
    var changed = CopyError(COPY_ERR_PRECONDITION_FAILED, "k")
    var put = _upstream()
    put.store.seed("k", OTHER, 1)
    for _ in range(8):
        put.fail_next_with(COPIER_OP_PUT_IF_MATCH, changed.copy())
    var got = copier_run_attempt(put, _shelf(), _at(3, _put(CopyWriteMode.replace())))
    var unsettled = CopyError(COPY_ERR_CONFLICT, "k changed in each of 8 rounds of writing it")
    assert_equal(got, AttemptEnd.retry(unsettled.copy()))
    assert_equal(CopyFailure.of_retry(got.error), CopyFailure.upstream_conflict())
    var rounds = List[UInt8]()
    for _ in range(8):
        rounds.append(COPIER_OP_HEAD)
        rounds.append(COPIER_OP_PUT_IF_MATCH)
    assert_equal(put.ops(), rounds)
    assert_equal(put.store.bytes_of("k"), copier_text_bytes(OTHER))

    var gone = _upstream()
    gone.store.seed("k", OTHER, 1)
    for _ in range(8):
        gone.fail_next_with(COPIER_OP_DELETE_IF_MATCH, changed.copy())
    var deleted = copier_run_attempt(gone, _shelf(), _at(3, _delete()))
    assert_equal(deleted, AttemptEnd.retry(unsettled^))
    var delete_rounds = List[UInt8]()
    for _ in range(8):
        delete_rounds.append(COPIER_OP_HEAD)
        delete_rounds.append(COPIER_OP_DELETE_IF_MATCH)
    assert_equal(gone.ops(), delete_rounds)
    assert_equal(gone.store.bytes_of("k"), copier_text_bytes(OTHER))


def test_an_upstream_that_answers_unsupported_keeps_the_record_refused() raises:
    """5.2: an upstream that cannot keep a generation (or cannot delete on a
    tag) answers `Unsupported`, which will not change: the record is kept as
    refused, and nothing is written without its generation.
    Catches a write at a generation sent without it, and an unsupported call
    retried for ever."""
    var store = CopierStore()
    var plain = CopierUpstream(store.copy(), replaces=False, generations=False)
    var modes: List[CopyWriteMode] = [CopyWriteMode.create(), CopyWriteMode.replace()]
    for i in range(len(modes)):
        var got = copier_run_attempt(plain, _shelf(), _at(3, _put(modes[i])))
        assert_true(_is_refused(got, COPY_ERR_UNSUPPORTED), String(modes[i], ": ", got))
        assert_false(store.held("k"), String(modes[i]))
    store.put("k", OTHER)
    var got = copier_run_attempt(plain, _shelf(), _at(3, _delete()))
    assert_true(_is_refused(got, COPY_ERR_UNSUPPORTED), String(got))
    assert_equal(store.bytes_of("k"), copier_text_bytes(OTHER))


def _failing_shelf(how: Int) -> CopierShelf:
    """The body of record 1 cannot be opened (0), reads then ends with an
    error (1), or reads to its end, shorter than the record says (2)."""
    var shelf = CopierShelf()
    if how == 0:
        shelf.unreadable(copier_seq(1), CopyError(COPY_ERR_OTHER, "gone"))
    elif how == 1:
        shelf.breaks_after(copier_seq(1), "min", CopyError(COPY_ERR_OTHER, "torn"))
    else:
        shelf.body(copier_seq(1), "min")
    return shelf^


def test_a_body_that_does_not_read_back_keeps_a_generation_record() raises:
    """7.4 and 5.2: a body that does not read back keeps the record as a
    read-back failure in a create-only copy at a generation and in each round
    of a plain put, and nothing of it is stored.
    Catches a body that fails its check and is stored, or is retried as if the
    upstream had failed."""
    for how in range(3):
        var shelf = _failing_shelf(how)
        var up = _upstream()
        var created = copier_run_attempt(up, shelf, _at(3, _put(CopyWriteMode.create())))
        assert_true(_is_read_back(created), String(how, ": ", created))
        assert_false(up.store.held("k"))

        var replaced = copier_run_attempt(up, shelf, _at(3, _put(CopyWriteMode.replace())))
        assert_true(_is_read_back(replaced), String(how, ": ", replaced))
        assert_false(up.store.held("k"))

        up.store.seed("k", OTHER, 1)
        var over = copier_run_attempt(up, shelf, _at(3, _put(CopyWriteMode.replace())))
        assert_true(_is_read_back(over), String(how, ": ", over))
        assert_equal(up.store.bytes_of("k"), copier_text_bytes(OTHER))
    var torn = _failing_shelf(1)
    var up = _upstream()
    var got = copier_run_attempt(up, torn, _at(3, _put(CopyWriteMode.replace())))
    assert_equal(got, AttemptEnd.kept(KeptWhy.read_back(CopyError(COPY_ERR_OTHER, "torn"))))


def test_an_attempt_tells_claimed_once_for_a_record_with_a_generation_only() raises:
    """5.3: an attempt tells the node once, before it sends anything, when its
    record has a generation, whatever the record does and however the attempt
    ends (a failed one tells again when it is tried again); an attempt of a
    record with no generation tells nothing, and sends the calls it always
    did.
    Catches a notice sent after a call, sent for a record with no generation,
    sent twice by one attempt, or not sent again by the next."""
    var up = _upstream()
    var told = List[CopierTold]()
    var created = copier_run_attempt(up, _shelf(), _put(CopyWriteMode.create()), True, told)
    assert_equal(created, AttemptEnd.passed(Passed.created()))
    var deleted = copier_run_attempt(up, _shelf(), _delete(), True, told)
    assert_equal(deleted, AttemptEnd.passed(Passed.deleted()))
    var replaced = copier_run_attempt(up, _shelf(), _put(CopyWriteMode.replace()), True, told)
    assert_equal(replaced, AttemptEnd.passed(Passed.created()))
    assert_equal(len(told), 0)
    assert_equal(up.ops(), [COPIER_OP_PUT, COPIER_OP_DELETE, COPIER_OP_PUT])

    var reached = up.call_count()
    var first = _at(3, _put(CopyWriteMode.create()))
    assert_equal(copier_run_attempt(up, _shelf(), first^, True, told), AttemptEnd.passed(Passed.same()))
    up.fail_next_with(COPIER_OP_HEAD, CopyError(COPY_ERR_UNAVAILABLE, "down"))
    var second = _at(4, _put(CopyWriteMode.replace()))
    var retry = copier_run_attempt(up, _shelf(), second.copy(), True, told)
    assert_true(retry.is_retry(), String(retry))
    assert_equal(copier_run_attempt(up, _shelf(), second^, True, told), AttemptEnd.passed(Passed.created()))
    assert_equal(copier_run_attempt(up, _shelf(), _at(5, _delete()), True, told), AttemptEnd.passed(Passed.deleted()))
    var generations: List[UInt64] = [3, 4, 4, 5]
    var counts: List[Int] = [reached, reached + 3, reached + 4, reached + 6]
    assert_equal(len(told), 4)
    for i in range(len(told)):
        assert_equal(told[i].key, "k")
        assert_equal(told[i].generation, generations[i])
        assert_equal(told[i].reached, counts[i])


def main() raises:
    test_each_failure_of_a_put_or_a_delete_is_retried_or_kept()
    test_a_failed_head_or_read_back_of_a_key_found_upstream_is_retried()
    test_an_acknowledged_copy_passes()
    test_each_failure_of_a_generation_write_is_judged_or_sends_head_again()
    test_a_create_only_copy_at_a_generation_writes_it_with_no_head()
    test_a_create_only_copy_at_a_generation_finds_the_same_bytes_or_a_conflict()
    test_a_failed_head_of_a_generation_write_is_retried_and_sends_nothing()
    test_a_plain_put_at_a_generation_of_an_absent_key_is_sent_create_only()
    test_a_plain_put_at_a_generation_replaces_an_object_of_an_equal_or_lower_one()
    test_a_plain_put_at_a_generation_below_the_heads_is_fenced_and_sends_nothing()
    test_a_delete_at_a_generation_of_an_absent_key_passes_with_nothing_sent()
    test_a_delete_at_a_generation_is_sent_on_the_tag_unless_the_head_shows_a_higher_one()
    test_a_write_that_finds_the_key_changed_sends_head_again()
    test_eight_rounds_that_never_settle_are_retried_as_a_conflict()
    test_an_upstream_that_answers_unsupported_keeps_the_record_refused()
    test_a_body_that_does_not_read_back_keeps_a_generation_record()
    test_an_attempt_tells_claimed_once_for_a_record_with_a_generation_only()
    print("test_copier_copy: PASS")
