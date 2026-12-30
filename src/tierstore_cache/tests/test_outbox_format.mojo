# =============================================================================
# test_outbox_format.mojo: the record format of a lane file, version 1: what is
# written, what a reader makes of it, and what cannot be written.
#
# Ports crates/tierstore/src/server/outbox/format_tests.rs, test for test.
#
# Catches: a header whose bytes are not the documented ones; a generation that
# is written for a record under no claim, or lost, or that fails a header
# whose bytes end short of it; a reader that refuses bytes after the fields it
# knows; a key or group the format cannot hold that is written; a record of a
# later version or a damaged put that is passed over because its flag is
# clear; a trailer whose CRC does not cover the header; a chunk frame that is
# not its length and CRC32C.
# =============================================================================

from hashing import crc32c, crc32c_append
from std.testing import assert_equal, assert_true

from tierstore_cache.lane_bytes import push_le16, push_le32, push_le64
from tierstore_cache.lane_error import LaneError, LaneErrorKind
from tierstore_cache.outbox_format import (
    LANE_HEADER_PREFIX_BYTES,
    LANE_MAX_NAME_BYTES,
    BehindLevel,
    HeaderDecoded,
    OutboxKind,
    OutboxWriteMode,
    RecordHeader,
    RecordOutcome,
    RecordTrailer,
    TrailerRead,
    chunk_frame,
    decode_frame,
    decode_header,
    decode_trailer,
)
from tierstore_cache.lane_testing import same_bytes


def _header() -> RecordHeader:
    return RecordHeader(
        OutboxKind.PUT, BehindLevel.DISK, OutboxWriteMode.CREATE_ONLY, "a/b", "g", Optional[UInt64](5), 0
    )


def _le32(v: UInt32) -> List[UInt8]:
    var b = List[UInt8]()
    push_le32(b, v)
    return b^


def _le16(v: UInt16) -> List[UInt8]:
    var b = List[UInt8]()
    push_le16(b, v)
    return b^


def _le64(v: UInt64) -> List[UInt8]:
    var b = List[UInt8]()
    push_le64(b, v)
    return b^


def _from(b: List[UInt8], first: Int, end: Int) -> List[UInt8]:
    """The bytes `first` to `end` of `b`."""
    return List[UInt8](Span(b)[first:end])


def _text(s: String) -> List[UInt8]:
    return List[UInt8](s.as_bytes())


def _fields(kind: UInt8, level: UInt8, mode: UInt8, declared: UInt8, key: List[UInt8], group: List[UInt8]) -> List[UInt8]:
    """The header's fields after the magic and the length: version, kind,
    flags, then those of a put or a delete."""
    var b = List[UInt8]()
    b.append(1)
    b.append(kind)
    b.append(1)
    b.append(level)
    b.append(mode)
    b.append(declared)
    push_le64(b, 7)
    push_le16(b, UInt16(len(key)))
    b.extend(Span(key))
    push_le16(b, UInt16(len(group)))
    b.extend(Span(group))
    return b^


def _unknown(version: UInt8, kind: UInt8, must_understand: Bool) -> HeaderDecoded:
    return HeaderDecoded.unknown(version, kind, must_understand)


def _refusal(h: RecordHeader) -> Optional[LaneError]:
    try:
        _ = h.encode()
    except e:
        return Optional[LaneError](e^)
    return None


def test_a_header_reads_back_as_written_and_bytes_after_its_fields_are_passed_over() raises:
    """Asserts the bytes of a header, field by field, and that every kind,
    level, mode, declared length and generation reads back as written; a
    reader passes over bytes after the fields it knows, which follow the
    generation. Catches a header written in another layout, or a reader that
    loses a field or refuses a later release's bytes."""
    var b = _header().encode()
    var want = _text("TSOR")
    push_le32(want, 22)
    for x in [1, 1, 1, 2, 1, 1]:
        want.append(UInt8(x))
    push_le64(want, 5)
    want.append(3)
    want.append(0)
    want.extend(_text("a/b"))
    want.append(1)
    want.append(0)
    want.extend(_text("g"))
    assert_true(same_bytes(b, want), "the bytes of the header")
    var kinds = List[OutboxKind]()
    kinds.append(OutboxKind.PUT)
    kinds.append(OutboxKind.DELETE)
    var levels = List[BehindLevel]()
    levels.append(BehindLevel.PAGE)
    levels.append(BehindLevel.DISK)
    var modes = List[OutboxWriteMode]()
    modes.append(OutboxWriteMode.PLAIN)
    modes.append(OutboxWriteMode.CREATE_ONLY)
    var declared = List[Optional[UInt64]]()
    declared.append(None)
    declared.append(Optional[UInt64](0))
    declared.append(Optional[UInt64](UInt64(0xFFFFFFFFFFFFFFFF)))
    var generations = List[UInt64]()
    generations.append(0)
    generations.append(1)
    generations.append(UInt64(0xFFFFFFFFFFFFFFFF))
    for k in range(len(kinds)):
        for l in range(len(levels)):
            for m in range(len(modes)):
                for d in range(len(declared)):
                    for g in range(len(generations)):
                        var h = RecordHeader(kinds[k], levels[l], modes[m], "a/b", String(), declared[d], generations[g])
                        var rest = _from(h.encode(), LANE_HEADER_PREFIX_BYTES, len(h.encode()))
                        assert_true(decode_header(Span(rest)) == HeaderDecoded.record(h.copy()), "as written")
                        if generations[g] != 0:
                            rest.extend(_text("a field of a later release"))
                            assert_true(decode_header(Span(rest)) == HeaderDecoded.record(h.copy()), "later fields")


def test_a_header_with_a_generation_encodes_it_after_the_group_and_generation_0_encodes_nothing() raises:
    """Asserts that a header with a generation ends in it as a u64, after the
    group, with the length of the header counting it, and reads back with it;
    and that generation 0, a record written under no claim, encodes no byte
    for it, so it keeps the bytes of a release that had no generation.
    Catches a generation written for a record under no claim (a changed file
    for every old record), or one not counted in the header's length."""
    var without = _header().encode()
    assert_equal(len(without), LANE_HEADER_PREFIX_BYTES + 22)
    assert_true(same_bytes(_from(without, 4, 8), _le32(22)), "length without")
    var with_generation = RecordHeader(
        OutboxKind.PUT, BehindLevel.DISK, OutboxWriteMode.CREATE_ONLY, "a/b", "g", Optional[UInt64](5), 0x0102030405060708
    )
    var b = with_generation.encode()
    assert_equal(len(b), len(without) + 8)
    assert_true(same_bytes(_from(b, 4, 8), _le32(30)), "length with")
    assert_true(same_bytes(_from(b, 8, len(without)), _from(without, 8, len(without))), "the same fields")
    assert_true(same_bytes(_from(b, len(without), len(b)), _le64(0x0102030405060708)), "the generation")
    assert_true(
        decode_header(Span(_from(b, LANE_HEADER_PREFIX_BYTES, len(b)))) == HeaderDecoded.record(with_generation.copy()),
        "reads back",
    )


def test_a_header_with_1_to_7_bytes_after_the_group_reads_generation_0() raises:
    """Asserts that a header whose bytes end 1 to 7 bytes after the group, too
    few for a generation, reads as a record of generation 0, and is not kept
    unread as a header that does not read. Catches a reader that fails a
    header on a short tail."""
    var encoded = _header().encode()
    for extra in range(1, 8):
        var rest = _from(encoded, LANE_HEADER_PREFIX_BYTES, len(encoded))
        for _ in range(extra):
            rest.append(0xEE)
        assert_true(decode_header(Span(rest)) == HeaderDecoded.record(_header()), String(extra))


def test_a_header_reads_as_a_record_whatever_follows_its_group() raises:
    """Asserts the rule of the release before the generation, which this
    release keeps: a header with its fields up to the group reads as a record
    whatever follows the group, with the fields it knows as written; what
    follows it is the generation when it is 8 bytes or more, and nothing a
    reader refuses. Catches a reader that refuses a header on bytes after the
    group."""
    var encoded = _header().encode()
    var tails = List[List[UInt8]]()
    tails.append(List[UInt8]())
    tails.append(List[UInt8](length=3, fill=1))
    tails.append(List[UInt8](length=8, fill=0))
    tails.append(List[UInt8](length=8, fill=9))
    tails.append(List[UInt8](length=40, fill=9))
    for t in range(len(tails)):
        var rest = _from(encoded, LANE_HEADER_PREFIX_BYTES, len(encoded))
        rest.extend(Span(tails[t]))
        var generation = UInt64(0)
        if len(tails[t]) >= 8:
            for i in range(8):
                generation |= UInt64(tails[t][i]) << UInt64(8 * i)
        var want = RecordHeader(
            OutboxKind.PUT, BehindLevel.DISK, OutboxWriteMode.CREATE_ONLY, "a/b", "g", Optional[UInt64](5), generation
        )
        assert_true(decode_header(Span(rest)) == HeaderDecoded.record(want^), String("tail ", t))


def test_a_header_the_format_cannot_hold_is_refused() raises:
    """Asserts that a key or group the format cannot hold is refused by name,
    with the whole message, and that the longest of each is written. Catches a
    key or group written past the format's u16 length and 1024 limit, and a
    refusal worded other than the Rust release's."""
    var long = String()
    for _ in range(LANE_MAX_NAME_BYTES + 1):
        long += "k"
    var empty_key = RecordHeader(
        OutboxKind.PUT, BehindLevel.DISK, OutboxWriteMode.CREATE_ONLY, String(), "g", Optional[UInt64](5), 0
    )
    var long_key = RecordHeader(
        OutboxKind.PUT, BehindLevel.DISK, OutboxWriteMode.CREATE_ONLY, long.copy(), "g", Optional[UInt64](5), 0
    )
    var long_group = RecordHeader(
        OutboxKind.PUT, BehindLevel.DISK, OutboxWriteMode.CREATE_ONLY, "a/b", long.copy(), Optional[UInt64](5), 0
    )
    var first = _refusal(empty_key)
    assert_true(Bool(first), "an empty key is refused")
    assert_equal(String(first.value()), "LaneError: a record's key is empty")
    assert_true(first.value().kind == LaneErrorKind.EMPTY_KEY, "kind")
    var second = _refusal(long_key)
    assert_true(Bool(second), "a long key is refused")
    assert_equal(String(second.value()), "LaneError: a key of 1025 bytes is longer than 1024")
    assert_true(second.value().kind == LaneErrorKind.KEY_TOO_LONG, "kind")
    var third = _refusal(long_group)
    assert_true(Bool(third), "a long group is refused")
    assert_equal(String(third.value()), "LaneError: an order group of 1025 bytes is longer than 1024")
    assert_true(third.value().kind == LaneErrorKind.GROUP_TOO_LONG, "kind")
    var key = String()
    var group = String()
    for _ in range(LANE_MAX_NAME_BYTES):
        key += "k"
        group += "g"
    var longest = RecordHeader(
        OutboxKind.PUT, BehindLevel.DISK, OutboxWriteMode.CREATE_ONLY, key^, group^, Optional[UInt64](5), 0
    )
    var encoded = longest.encode()
    var rest = _from(encoded, LANE_HEADER_PREFIX_BYTES, len(encoded))
    assert_true(decode_header(Span(rest)) == HeaderDecoded.record(longest^), "the longest names read back")


def test_a_header_with_its_flag_clear_is_kept_when_of_a_later_version_or_unreadable() raises:
    """Asserts that a header with the must-understand flag clear is still kept
    when it is of a later version, and when it is a put of version 1 whose
    fields do not read (cut short, or of a level this release does not know);
    only a kind of version 1 this release does not know is passed over.
    Catches a reader that passes over a record of a later version, or a
    damaged put or delete, because its writer left the flag clear."""
    var clear = _fields(1, 1, 0, 0, _text("k"), List[UInt8]())
    clear[2] = 0
    var later = clear.copy()
    later[0] = 2
    var bad_level = _fields(1, 3, 0, 0, _text("k"), List[UInt8]())
    bad_level[2] = 0
    var other_kind = clear.copy()
    other_kind[1] = 9
    assert_true(decode_header(Span(later)) == _unknown(2, 1, True), "case 0")
    assert_true(decode_header(Span(_from(clear, 0, len(clear) - 3))) == _unknown(1, 1, True), "case 1")
    assert_true(decode_header(Span(bad_level)) == _unknown(1, 1, True), "case 2")
    assert_true(decode_header(Span(other_kind)) == _unknown(1, 9, False), "case 3")


def test_a_header_this_release_cannot_read_is_kept_unless_its_kind_is_unknown_and_its_flag_clear() raises:
    """Asserts which headers a reader keeps and which it passes over: only a
    kind it does not know, of version 1, with the must-understand flag clear,
    is passed over; a later version (its flag set or clear), or a put or
    delete whose fields do not read, is kept. Catches a reader that drops a
    record it should keep, or keeps one it should pass over."""
    var good = _fields(1, 1, 0, 0, _text("k"), List[UInt8]())
    var later = good.copy()
    later[0] = 2
    var later_clear = later.copy()
    later_clear[2] = 0
    var skip = good.copy()
    skip[1] = 9
    skip[2] = 0
    var keep = skip.copy()
    keep[2] = 1
    assert_true(decode_header(Span(later)) == _unknown(2, 1, True), "case 0")
    assert_true(decode_header(Span(later_clear)) == _unknown(2, 1, True), "case 1")
    assert_true(decode_header(Span(skip)) == _unknown(1, 9, False), "case 2")
    assert_true(decode_header(Span(keep)) == _unknown(1, 9, True), "case 3")
    assert_true(
        decode_header(Span(_fields(1, 3, 0, 0, _text("k"), List[UInt8]()))) == _unknown(1, 1, True), "a level 3"
    )
    assert_true(
        decode_header(Span(_fields(2, 1, 2, 0, _text("k"), List[UInt8]()))) == _unknown(1, 2, True), "a mode 2"
    )
    assert_true(
        decode_header(Span(_fields(1, 1, 0, 2, _text("k"), List[UInt8]()))) == _unknown(1, 1, True), "declared 2"
    )
    var not_utf8 = List[UInt8]()
    not_utf8.append(0xFF)
    assert_true(
        decode_header(Span(_fields(1, 1, 0, 0, not_utf8, List[UInt8]()))) == _unknown(1, 1, True), "a key that is not UTF-8"
    )
    assert_true(decode_header(Span(_from(good, 0, len(good) - 3))) == _unknown(1, 1, True), "short by 3")
    for cut in [3, 4, 5, 6, 10, 15, 18]:
        assert_true(decode_header(Span(_from(good, 0, cut))) == _unknown(1, 1, True), String("cut at ", cut))
    var read = decode_header(Span(_fields(2, 2, 0, 1, _text("k"), _text("grp"))))
    assert_true(not (read == _unknown(1, 2, True)), "a record is not an unknown record")
    assert_true(read.is_record, "a delete reads")
    assert_true(read.header.kind == OutboxKind.DELETE, "kind")
    assert_true(read.header.level == BehindLevel.DISK, "level")
    assert_true(read.header.mode == OutboxWriteMode.PLAIN, "mode")
    assert_equal(read.header.declared_len.value(), 7)
    assert_equal(read.header.group, "grp")


def test_a_trailer_reads_back_and_its_crc_covers_the_header_and_itself() raises:
    """Asserts the bytes of a trailer and that it reads back, its CRC covering
    the header and the trailer; an outcome this release does not know reads as
    none. Catches a trailer whose CRC leaves the header out (a record whose
    header was changed would still check), or a layout that differs."""
    var seven = Array[UInt8, 32](fill=7)
    var trailer = RecordTrailer(0x0102, 5, seven, RecordOutcome.LIVE)
    var b = trailer.encode(UInt32(0xDEADBEEF))
    assert_true(same_bytes(_from(b, 0, 4), _text("TSOT")), "magic")
    assert_true(same_bytes(_from(b, 4, 6), _le16(53)), "length")
    assert_equal(len(b), 6 + 53)
    assert_true(same_bytes(_from(b, 6, 14), _le64(0x0102)), "seq")
    assert_true(same_bytes(_from(b, 14, 22), _le64(5)), "body length")
    assert_true(same_bytes(_from(b, 22, 54), List[UInt8](length=32, fill=7)), "sha256")
    assert_equal(b[54], 1)
    var crc = crc32c_append(UInt32(0xDEADBEEF), Span(b)[:55])
    assert_true(same_bytes(_from(b, 55, len(b)), _le32(crc)), "crc")
    var read = decode_trailer(Span(b)[6 : len(b) - 4])
    assert_true(read == TrailerRead(0x0102, 5, seven, RecordOutcome.LIVE), "reads back")
    var void = RecordTrailer(0x0102, 5, seven, RecordOutcome.VOID).encode(0)
    assert_equal(void[54], 2)
    var void_read = decode_trailer(Span(void)[6:])
    assert_true(void_read.outcome.value() == RecordOutcome.VOID, "void reads")
    var odd = _from(void, 6, len(void))
    odd[48] = 9
    assert_true(not decode_trailer(Span(odd)).outcome, "an outcome this release does not know")
    assert_true(decode_trailer(Span(odd)) == decode_trailer(Span(odd)), "two unknown outcomes are the same")
    assert_true(not (decode_trailer(Span(odd)) == decode_trailer(Span(void)[6:])), "an unknown outcome is not void")


def test_a_chunk_frame_is_its_length_and_crc32c() raises:
    """Asserts a chunk's frame: its length and CRC32C, and all zeros for the
    empty chunk that ends a body. Catches a frame whose CRC is not CRC32C of
    the chunk's bytes, or an empty chunk that is not eight zero bytes."""
    var hello = _text("hello")
    var frame = chunk_frame(Span(hello))
    assert_true(same_bytes(_from(frame, 0, 4), _le32(5)), "length")
    assert_true(same_bytes(_from(frame, 4, 8), _le32(crc32c(Span(hello)))), "crc")
    var read = decode_frame(Span(frame))
    assert_equal(read[0], 5)
    assert_equal(read[1], crc32c(Span(hello)))
    var empty = List[UInt8]()
    assert_true(same_bytes(chunk_frame(Span(empty)), List[UInt8](length=8, fill=0)), "the empty chunk")


def main() raises:
    test_a_header_reads_back_as_written_and_bytes_after_its_fields_are_passed_over()
    test_a_header_with_a_generation_encodes_it_after_the_group_and_generation_0_encodes_nothing()
    test_a_header_with_1_to_7_bytes_after_the_group_reads_generation_0()
    test_a_header_reads_as_a_record_whatever_follows_its_group()
    test_a_header_the_format_cannot_hold_is_refused()
    test_a_header_with_its_flag_clear_is_kept_when_of_a_later_version_or_unreadable()
    test_a_header_this_release_cannot_read_is_kept_unless_its_kind_is_unknown_and_its_flag_clear()
    test_a_trailer_reads_back_and_its_crc_covers_the_header_and_itself()
    test_a_chunk_frame_is_its_length_and_crc32c()
    print("test_outbox_format: PASS")
