# =============================================================================
# test_copier_check.mojo: the bounds of the body and read-back checks of
# crates/tierstore/src/put_sha256.rs (`checked`, `read_and_compare`), as
# crates/tierstore/src/put_sha256_tests.rs asserts them: the empty object, the
# check made in place of the chunk that completes the length, the chunk that
# adds no byte, and the three ways a body is not its record.
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true
from tstr_codec import TreeDigest

from tierstore_cache.copier_check import BodyCheck, CompareCheck
from tierstore_cache.copier_error import COPY_ERR_BAD_DIGEST, CopyError
from tierstore_cache.copier_testing_upstream import copier_text_bytes


def _digest(text: String) -> TreeDigest:
    var bytes = copier_text_bytes(text)
    return TreeDigest.of(Span(bytes))


def _bad(key: String) -> CopyError:
    return CopyError(COPY_ERR_BAD_DIGEST, key)


def _taking(mut check: BodyCheck, text: String) -> Optional[CopyError]:
    var bytes = copier_text_bytes(text)
    return check.take(Span(bytes))


def _comparing(mut check: CompareCheck, text: String) -> Bool:
    var bytes = copier_text_bytes(text)
    return check.take(Span(bytes))


def test_an_empty_object_is_checked_like_any_other() raises:
    """A body of length 0 passes when the digest named is that of no bytes
    (at its end, or at an empty chunk) and fails naming the key when it is
    not; an empty body for a length of 1 is short and fails at its end. An
    empty object compares the same only for the digest of no bytes, and an
    empty object is not an object of length 1.
    Catches an empty body that is accepted whatever digest names it, and an
    empty body taken for a body of any length."""
    var made = BodyCheck("e", 0, _digest(""))
    assert_false(Bool(made.finish()))
    var chunked = BodyCheck("e", 0, _digest(""))
    assert_false(Bool(_taking(chunked, "")))
    assert_false(Bool(chunked.finish()))

    var wrong = BodyCheck("w", 0, _digest("x"))
    assert_equal(wrong.finish().value(), _bad("w"))
    var wrong_chunk = BodyCheck("w", 0, _digest("x"))
    assert_equal(_taking(wrong_chunk, "").value(), _bad("w"))

    var short = BodyCheck("s", 1, _digest("x"))
    assert_false(Bool(_taking(short, "")), "no byte, so the length is not complete")
    assert_equal(short.finish().value(), _bad("s"))

    var same = CompareCheck(0, _digest(""))
    assert_true(_comparing(same, ""))
    assert_true(same.same())
    var other = CompareCheck(0, _digest("x"))
    assert_true(_comparing(other, ""))
    assert_false(other.same())
    var longer = CompareCheck(1, _digest(""))
    assert_false(longer.same())


def test_the_check_is_made_in_place_of_the_chunk_that_completes_the_length() raises:
    """A body that is its record gives no error at any chunk; the chunk that
    completes the length gives the error at once when the whole is not the
    digest, and the end of the body after it gives none; an empty chunk after
    the length is complete adds no byte and is no error.
    Catches an error only at the end of the body, which a store that stops
    reading at the declared length would never see, and an empty chunk that
    is taken for a byte past the length."""
    var good = BodyCheck("k", 3, _digest("abc"))
    assert_false(Bool(_taking(good, "a")))
    assert_false(Bool(_taking(good, "bc")))
    assert_false(Bool(good.finish()))

    var trailing = BodyCheck("k", 3, _digest("abc"))
    assert_false(Bool(_taking(trailing, "abc")))
    assert_false(Bool(_taking(trailing, "")), "an empty chunk adds no byte")
    assert_false(Bool(trailing.finish()))

    var bad = BodyCheck("k", 3, _digest("abc"))
    assert_false(Bool(_taking(bad, "a")))
    assert_equal(_taking(bad, "bd").value(), _bad("k"))
    assert_false(Bool(bad.finish()), "the hash is checked once")


def test_a_body_that_is_not_its_digest_or_its_length_fails_with_each_length() raises:
    """A body of the right length and another digest fails when it is
    complete; a body that ends short fails at its end; a body that runs past
    its length fails at the chunk that passes it; each error names the key.
    Catches a check that takes the length for the bytes, or the bytes for the
    length."""
    var other = BodyCheck("other", 3, _digest("abd"))
    assert_equal(_taking(other, "abc").value(), _bad("other"))

    var short = BodyCheck("short", 4, _digest("abc"))
    assert_false(Bool(_taking(short, "ab")))
    assert_false(Bool(_taking(short, "c")))
    assert_equal(short.finish().value(), _bad("short"))

    var long = BodyCheck("long", 2, _digest("ab"))
    assert_false(Bool(_taking(long, "ab")))
    assert_equal(_taking(long, "c").value(), _bad("long"))


def main() raises:
    test_an_empty_object_is_checked_like_any_other()
    test_the_check_is_made_in_place_of_the_chunk_that_completes_the_length()
    test_a_body_that_is_not_its_digest_or_its_length_fails_with_each_length()
    print("test_copier_check: PASS")
