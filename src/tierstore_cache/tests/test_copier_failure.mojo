# =============================================================================
# test_copier_failure.mojo: the reasons an attempt to copy a record failed, and
# the words that name them.
#
# Ports crates/tierstore/src/outbox_copier/failure_tests.rs, one test for one
# with the same names (prefixed test_), and adds the text of an error.
# =============================================================================

from std.testing import assert_equal

from tierstore_cache.copier_error import (
    COPY_ERR_ALREADY_EXISTS,
    COPY_ERR_BAD_DIGEST,
    COPY_ERR_CONFLICT,
    COPY_ERR_DENIED,
    COPY_ERR_FULL,
    COPY_ERR_INVALID_KEY,
    COPY_ERR_INVALID_PART,
    COPY_ERR_INVALID_SEGMENT,
    COPY_ERR_NOT_FOUND,
    COPY_ERR_OTHER,
    COPY_ERR_PRECONDITION_FAILED,
    COPY_ERR_RESERVED,
    COPY_ERR_SLOW_DOWN,
    COPY_ERR_TOO_LARGE,
    COPY_ERR_UNAVAILABLE,
    COPY_ERR_UNSUPPORTED,
    CopyError,
)
from tierstore_cache.copier_failure import CopyFailure
from tierstore_cache.copier_values import KeptWhy


def test_the_reasons_are_named_in_their_order() raises:
    """Asserts the label of each reason, in the order of its place in the
    counts: the words of the metric's `reason` label, each once.
    Catches a label misspelt or moved, which would count a failure under
    another reason's metric."""
    var labels = List[String]()
    var all = CopyFailure.all()
    for i in range(len(all)):
        labels.append(all[i].label())
    var expected: List[String] = [
        "unavailable",
        "slow_down",
        "upstream_conflict",
        "full",
        "not_found",
        "refused",
        "read_back",
        "exists",
    ]
    assert_equal(labels, expected)
    for i in range(len(all)):
        assert_equal(all[i].index(), i)
    assert_equal(String(CopyFailure.slow_down()), "slow_down")


def test_a_retried_attempt_is_counted_by_its_answer() raises:
    """Asserts the reason of an attempt that is tried again: the answers that
    have a reason of their own, and every other failure (of a HEAD or a read of
    an existing key) as unavailable.
    Catches a busy or full store counted as unavailable, or an answer with no
    reason of its own that is not."""
    var causes: List[UInt8] = [
        COPY_ERR_UNAVAILABLE,
        COPY_ERR_SLOW_DOWN,
        COPY_ERR_CONFLICT,
        COPY_ERR_FULL,
        COPY_ERR_NOT_FOUND,
        COPY_ERR_OTHER,
    ]
    var reasons: List[CopyFailure] = [
        CopyFailure.unavailable(),
        CopyFailure.slow_down(),
        CopyFailure.upstream_conflict(),
        CopyFailure.full(),
        CopyFailure.not_found(),
        CopyFailure.unavailable(),
    ]
    for i in range(len(causes)):
        var error = CopyError(causes[i], "a")
        assert_equal(CopyFailure.of_retry(error), reasons[i], String(error))


def test_a_kept_attempt_is_counted_by_why_it_is_kept() raises:
    """Asserts the reason of an attempt that kept its record: a conflict is
    `exists`, a refusal `refused`, a body that does not read back `read_back`,
    and a record the node lists as fenced `refused` too.
    Catches a kept record counted under the reason of another way of being
    kept."""
    var error = CopyError(COPY_ERR_DENIED, "a")
    assert_equal(CopyFailure.of_kept(KeptWhy.conflict()), CopyFailure.exists())
    assert_equal(CopyFailure.of_kept(KeptWhy.refused(error.copy())), CopyFailure.refused())
    assert_equal(CopyFailure.of_kept(KeptWhy.read_back(error.copy())), CopyFailure.read_back())
    assert_equal(CopyFailure.of_kept(KeptWhy.fenced(3, 4)), CopyFailure.refused())


def test_an_error_names_its_kind_and_says_whether_a_copy_that_meets_it_is_retried() raises:
    """Asserts the name each kind of answer is written under, and that the
    five that can pass (unavailable, busy, 409, full, 404) are the ones a copy
    retries and the other eleven are not.
    Catches an answer that will not change that is retried for ever, a kind
    renamed, and a kind whose name is another's."""
    var kinds: List[UInt8] = [
        COPY_ERR_NOT_FOUND,
        COPY_ERR_ALREADY_EXISTS,
        COPY_ERR_CONFLICT,
        COPY_ERR_PRECONDITION_FAILED,
        COPY_ERR_FULL,
        COPY_ERR_RESERVED,
        COPY_ERR_INVALID_KEY,
        COPY_ERR_INVALID_SEGMENT,
        COPY_ERR_BAD_DIGEST,
        COPY_ERR_TOO_LARGE,
        COPY_ERR_INVALID_PART,
        COPY_ERR_UNSUPPORTED,
        COPY_ERR_SLOW_DOWN,
        COPY_ERR_DENIED,
        COPY_ERR_UNAVAILABLE,
        COPY_ERR_OTHER,
    ]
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
    var retried: List[Bool] = [
        True,
        False,
        True,
        False,
        True,
        False,
        False,
        False,
        False,
        False,
        False,
        False,
        True,
        False,
        True,
        False,
    ]
    for i in range(len(kinds)):
        var error = CopyError(kinds[i], "k")
        assert_equal(error.name(), names[i])
        assert_equal(error.can_pass(), retried[i], names[i])
        assert_equal(String(error), String(names[i], "(\"k\")"))
    assert_equal(CopyError(COPY_ERR_DENIED, "a") == CopyError(COPY_ERR_DENIED, "a"), True)
    assert_equal(CopyError(COPY_ERR_DENIED, "a") != CopyError(COPY_ERR_DENIED, "b"), True)
    assert_equal(CopyError(COPY_ERR_DENIED, "a") != CopyError(COPY_ERR_OTHER, "a"), True)


def main() raises:
    test_the_reasons_are_named_in_their_order()
    test_a_retried_attempt_is_counted_by_its_answer()
    test_a_kept_attempt_is_counted_by_why_it_is_kept()
    test_an_error_names_its_kind_and_says_whether_a_copy_that_meets_it_is_retried()
    print("test_copier_failure: PASS")
