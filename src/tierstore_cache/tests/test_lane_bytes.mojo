# =============================================================================
# test_lane_bytes.mojo: the little-endian reads and writes of the lane formats
# and the UTF-8 check of a name.
#
# These are the byte helpers behind the Rust release's `to_le_bytes`,
# `from_le_bytes`, slice reads and `String::from_utf8`, which its tests reach
# through the format tests; here they have tests of their own.
#
# Catches: an integer written or read in another byte order or width; a read
# that goes past the bytes there are, or moves its position when it fails; a
# name taken as UTF-8 that Rust refuses (overlong, a surrogate, past U+10FFFF,
# cut short, a bad continuation byte) or refused though it is UTF-8.
# =============================================================================

from std.testing import assert_equal, assert_true

from tierstore_cache.lane_bytes import (
    digest_equal,
    lane_valid_utf8,
    le16_at,
    le32_at,
    le64_at,
    push_le16,
    push_le32,
    push_le64,
    put_le32,
    read_digest,
    read_name,
    read_u16,
    read_u32,
    read_u64,
    read_u8,
)
from tierstore_cache.lane_testing import lane_bytes_of


def _bytes(*values: Int) -> List[UInt8]:
    var out = List[UInt8]()
    for v in values:
        out.append(UInt8(v))
    return out^


def test_integers_are_written_and_read_little_endian() raises:
    """Asserts that 16-, 32- and 64-bit integers are written little-endian,
    read back from a position, rewritten in place, and read in sequence with
    the position moved past each. Catches another byte order or width."""
    var b = List[UInt8]()
    push_le16(b, 0x0102)
    push_le32(b, 0x03040506)
    push_le64(b, 0x0708090A0B0C0D0E)
    assert_equal(len(b), 14)
    assert_equal(b[0], 2)
    assert_equal(b[1], 1)
    assert_equal(le16_at(Span(b), 0), 0x0102)
    assert_equal(le32_at(Span(b), 2), 0x03040506)
    assert_equal(le64_at(Span(b), 6), 0x0708090A0B0C0D0E)
    put_le32(b, 2, 0xAABBCCDD)
    assert_equal(le32_at(Span(b), 2), 0xAABBCCDD)
    assert_equal(b[2], 0xDD)
    var pos = 0
    assert_equal(read_u16(Span(b), pos).value(), 0x0102)
    assert_equal(read_u32(Span(b), pos).value(), 0xAABBCCDD)
    assert_equal(read_u64(Span(b), pos).value(), 0x0708090A0B0C0D0E)
    assert_equal(pos, 14)
    pos = 0
    assert_equal(read_u8(Span(b), pos).value(), 2)
    assert_equal(pos, 1)


def test_a_read_that_runs_past_the_bytes_answers_none_and_stays_put() raises:
    """Asserts that each read answers none, leaving the position where it was,
    when fewer bytes are left than it needs, whatever its width. Catches a
    read of bytes that are not there."""
    var b = _bytes(1, 2, 3)
    var pos = 3
    assert_true(not read_u8(Span(b), pos), "u8")
    assert_true(not read_u16(Span(b), pos), "u16")
    pos = 0
    assert_true(not read_u32(Span(b), pos), "u32")
    assert_true(not read_u64(Span(b), pos), "u64")
    assert_true(not read_digest(Span(b), pos), "digest")
    assert_equal(pos, 0)
    var whole = List[UInt8](length=34, fill=7)
    pos = 1
    var digest = read_digest(Span(whole), pos)
    assert_true(Bool(digest), "a digest")
    assert_equal(pos, 33)
    assert_equal(digest.value()[31], 7)
    assert_true(digest_equal(digest.value(), Array[UInt8, 32](fill=7)), "the same digest")
    assert_true(not digest_equal(digest.value(), Array[UInt8, 32](fill=8)), "another digest")


def test_a_name_is_a_length_and_that_many_bytes_of_utf8() raises:
    """Asserts that a name is a u16 length and as many bytes of UTF-8, read
    whole or not at all: a missing length, missing bytes and bytes that are not
    UTF-8 each answer none. Catches a name cut short
    that is read, or one that is not UTF-8 and is."""
    var good = _bytes(3, 0)
    good.extend(Span(lane_bytes_of("a/b")))
    var pos = 0
    assert_equal(read_name(Span(good), pos).value(), "a/b")
    assert_equal(pos, 5)
    pos = 0
    assert_true(not read_name(Span(_bytes(1)), pos), "no length")
    assert_true(not read_name(Span(_bytes(4, 0, 65, 66)), pos), "bytes missing")
    assert_true(not read_name(Span(_bytes(1, 0, 0xFF)), pos), "not UTF-8")


def test_utf8_is_checked_as_rust_checks_it() raises:
    """Asserts the UTF-8 check on sequences of each length and each way to be
    wrong: valid text of one to four bytes a character is accepted; a byte
    that starts no sequence, an overlong form, a surrogate, a code point past
    U+10FFFF, a sequence cut short and a bad continuation byte are refused.
    Catches a check looser or stricter than Rust's."""
    assert_true(lane_valid_utf8(Span(lane_bytes_of("plain"))), "ascii")
    assert_true(lane_valid_utf8(Span(_bytes(0xC3, 0xA9))), "two bytes")
    assert_true(lane_valid_utf8(Span(_bytes(0xE2, 0x82, 0xAC))), "three bytes")
    assert_true(lane_valid_utf8(Span(_bytes(0xF0, 0x9F, 0x98, 0x80))), "four bytes")
    assert_true(lane_valid_utf8(Span(_bytes(0xED, 0x9F, 0xBF))), "just below the surrogates")
    assert_true(lane_valid_utf8(Span(_bytes(0xF4, 0x8F, 0xBF, 0xBF))), "U+10FFFF")
    assert_true(lane_valid_utf8(Span(List[UInt8]())), "empty")
    assert_true(not lane_valid_utf8(Span(_bytes(0x80))), "a continuation byte alone")
    assert_true(not lane_valid_utf8(Span(_bytes(0xC0, 0x80))), "overlong two bytes")
    assert_true(not lane_valid_utf8(Span(_bytes(0xE0, 0x80, 0x80))), "overlong three bytes")
    assert_true(not lane_valid_utf8(Span(_bytes(0xF0, 0x80, 0x80, 0x80))), "overlong four bytes")
    assert_true(not lane_valid_utf8(Span(_bytes(0xED, 0xA0, 0x80))), "a surrogate")
    assert_true(not lane_valid_utf8(Span(_bytes(0xF4, 0x90, 0x80, 0x80))), "past U+10FFFF")
    assert_true(not lane_valid_utf8(Span(_bytes(0xF5, 0x80, 0x80, 0x80))), "a lead byte past U+10FFFF")
    assert_true(not lane_valid_utf8(Span(_bytes(0xFF))), "0xFF")
    assert_true(not lane_valid_utf8(Span(_bytes(0xE2, 0x82))), "cut short")
    assert_true(not lane_valid_utf8(Span(_bytes(0xC3))), "cut short at the end")
    assert_true(not lane_valid_utf8(Span(_bytes(0xC3, 0x28))), "a bad continuation byte")
    assert_true(not lane_valid_utf8(Span(_bytes(0xE2, 0x28, 0xA1))), "a bad second byte")
    assert_true(not lane_valid_utf8(Span(_bytes(0xE2, 0x82, 0x28))), "a bad third byte")


def main() raises:
    test_integers_are_written_and_read_little_endian()
    test_a_read_that_runs_past_the_bytes_answers_none_and_stays_put()
    test_a_name_is_a_length_and_that_many_bytes_of_utf8()
    test_utf8_is_checked_as_rust_checks_it()
    print("test_lane_bytes: PASS")
