# =============================================================================
# test_outbox_replay.mojo: the replay of lane files (docs/design/ack-levels.md
# 6.4) and the format's compatibility rules (12.2): records of a kind this
# release does not know, an outcome it does not know, the cut rule at every
# byte and for every damaged field, and the checks of a body read back.
#
# Ports the tests of crates/tierstore/src/server/outbox/replay_tests.rs that
# do not read a stored fixture (those are in test_outbox_lane_fixtures.mojo).
#
# Catches: a record of an unknown kind that is dropped when its flag is set or
# kept when it is clear; a next sequence number that ignores a record that
# was kept; a record read from part of its bytes; a damaged frame or checksum
# that does not cut the lane at its record; a body that is read back without
# its CRCs, length or SHA-256 checked, or whose error does not name the file,
# the offset and the check.
# =============================================================================

from hashing import crc32c, crc32c_append
from std.testing import assert_equal, assert_true

from tierstore_cache.lane_bytes import push_le16, push_le32
from tierstore_cache.lane_fake_fs import LaneFsOp, MemLaneFs
from tierstore_cache.lane_files import LaneIoKind, LaneName
from tierstore_cache.lane_testing import (
    replay_of,
    body_of,
    lane_bytes_of,
    config,
    fs_with,
    header_rest,
    keys,
    put_header,
    raw_fields,
    raw_record,
    same_bytes,
    same_keys,
    write_record,
)
from tierstore_cache.outbox_format import (
    LANE_CHUNK_BYTES,
    BehindLevel,
    RecordOutcome,
    RecordTrailer,
)
from tierstore_cache.body_reader import BodyReader
from tierstore_cache.outbox_lanes import open_lanes
from tierstore_cache.outbox_record import RecordAt, StoredRecord
from tierstore_cache.outbox_replay import ReplayCut, ReplayKept, replay_lanes

comptime LANE = LaneName(1)
comptime MIB = 1 << 20


def _list(*items: String) -> List[String]:
    var out = List[String]()
    for item in items:
        out.append(item)
    return out^


def _le32(v: UInt32) -> List[UInt8]:
    var b = List[UInt8]()
    push_le32(b, v)
    return b^


def _le16(v: UInt16) -> List[UInt8]:
    var b = List[UInt8]()
    push_le16(b, v)
    return b^


def test_a_record_of_an_unknown_kind_is_skipped_or_kept_by_its_flag() raises:
    """Asserts the rule for a record a reader cannot read: one of a kind it
    does not know is passed over when its must-understand flag is clear and
    kept when it is set, as is one of a later version; the records after
    either are read, and the next sequence number is past every record found,
    read or not. A void record of an unknown kind is only void. Catches a
    record dropped that a later release needs, or kept that it does not, or a
    number reused."""
    var file = List[UInt8]()
    var offsets = List[UInt64]()
    var fields = List[List[UInt8]]()
    fields.append(raw_fields(1, 9, 0))
    fields.append(raw_fields(1, 9, 1))
    fields.append(raw_fields(2, 1, 1))
    fields.append(raw_fields(1, 9, 1))
    fields.append(header_rest("after", BehindLevel.DISK))
    var seqs = List[UInt64]()
    seqs.append(5)
    seqs.append(6)
    seqs.append(7)
    seqs.append(0)
    seqs.append(3)
    for i in range(5):
        offsets.append(UInt64(len(file)))
        var outcome = RecordOutcome.LIVE
        if i == 3:
            outcome = RecordOutcome.VOID
        file.extend(Span(raw_record(fields[i], lane_bytes_of("body"), seqs[i], outcome)))
    var found = replay_of(file)
    assert_true(same_keys(keys(found), _list("after")), "only the record after them")
    assert_equal(found.skipped, 1)
    assert_equal(found.voids, 1)
    var length = offsets[2] - offsets[1]
    var body_from = UInt64(8 + len(raw_fields(1, 9, 1)))
    assert_equal(len(found.kept), 2)
    assert_true(
        found.kept[0] == ReplayKept(RecordAt(LANE, offsets[1], offsets[1] + body_from, length), 1, 9, 6), "kept 1"
    )
    assert_true(
        found.kept[1] == ReplayKept(RecordAt(LANE, offsets[2], offsets[2] + body_from, length), 2, 1, 7), "kept 2"
    )
    assert_equal(found.next_seq, 8)
    assert_equal(len(found.cuts), 0)


def test_a_record_with_an_outcome_this_release_does_not_know_is_kept() raises:
    """Asserts that a record whose CRC holds but whose outcome this release
    does not know is kept with its own version and kind, not read and not
    dropped. Catches a record with a later outcome that is dropped or read as
    live."""
    var header = put_header("k", BehindLevel.PAGE).encode()
    var record = header.copy()
    for _ in range(8):
        record.append(0)
    var trailer = RecordTrailer(4, 0, Array[UInt8, 32](fill=0), RecordOutcome.LIVE).encode(0)
    var shortened = List[UInt8](Span(trailer)[: len(trailer) - 4])
    shortened[54] = 7
    var crc = crc32c_append(crc32c(Span(header)), Span(shortened))
    record.extend(Span(shortened))
    record.extend(Span(_le32(crc)))
    var found = replay_of(record)
    assert_equal(len(found.records), 0)
    assert_equal(len(found.kept), 1)
    assert_true(
        found.kept[0] == ReplayKept(RecordAt(LANE, 0, UInt64(len(header)), UInt64(len(record))), 1, 1, 4), "kept"
    )
    assert_equal(found.next_seq, 5)


def test_a_lane_cut_at_any_byte_keeps_every_whole_record_before_it() raises:
    """Asserts the cut rule at every byte: a file of two records cut short
    anywhere replays every record that ends before the cut and is cut at the
    first that does not, so a record is never read from part of its bytes.
    Catches a record read from part of its bytes, or a cut at another place."""
    var file = raw_record(header_rest("one", BehindLevel.DISK), List[UInt8](length=300, fill=1), 1, RecordOutcome.LIVE)
    var first_end = len(file)
    file.extend(Span(raw_record(header_rest("two", BehindLevel.PAGE), List[UInt8](), 2, RecordOutcome.LIVE)))
    for cut in range(len(file) + 1):
        var found = replay_of(List[UInt8](Span(file)[:cut]))
        var label = String("cut at ", cut)
        var got = keys(found)
        if cut == 0:
            assert_equal(len(got), 0, label)
            assert_equal(len(found.cuts), 0, label)
        elif cut < first_end:
            assert_equal(len(got), 0, label)
            assert_equal(len(found.cuts), 1, label)
            assert_true(found.cuts[0] == ReplayCut(LANE, 0), label)
        elif cut == first_end:
            assert_true(same_keys(got, _list("one")), label)
            assert_equal(len(found.cuts), 0, label)
        elif cut < len(file):
            assert_true(same_keys(got, _list("one")), label)
            assert_equal(len(found.cuts), 1, label)
            assert_true(found.cuts[0] == ReplayCut(LANE, UInt64(first_end)), label)
        else:
            assert_true(same_keys(got, _list("one", "two")), label)
            assert_equal(len(found.cuts), 0, label)


def _set(good: List[UInt8], at: Int, bytes: List[UInt8]) -> List[UInt8]:
    """`good` with `bytes` written at `at`."""
    var b = good.copy()
    for i in range(len(bytes)):
        b[at + i] = bytes[i]
    return b^


def test_a_damaged_frame_or_checksum_cuts_the_lane_at_its_record() raises:
    """Asserts that each kind of damage to a record's framing or checksums cuts
    the file at that record, whatever follows it: a wrong magic, a header
    length below 3 or above the most a reader takes, a chunk longer than 1 MiB,
    a chunk past the end of the file, an end of body with a CRC, a wrong
    trailer magic or length, and a changed byte of the header or the trailer.
    Catches a damage that is read past, or that cuts anywhere else."""
    var rest = header_rest("k", BehindLevel.DISK)
    var good = raw_record(rest, lane_bytes_of("body"), 1, RecordOutcome.LIVE)
    var header_len = 8 + len(rest)
    var frame = header_len
    var end_of_body = header_len + 8 + 4
    var trailer = end_of_body + 8
    var names = List[String]()
    var cases = List[List[UInt8]]()
    names.append("magic")
    cases.append(_set(good, 0, lane_bytes_of("XSOR")))
    names.append("header length 2")
    cases.append(_set(good, 4, _le32(2)))
    names.append("header length over 64 KiB")
    cases.append(_set(good, 4, _le32(64 * 1024 + 1)))
    names.append("chunk over 1 MiB")
    cases.append(_set(good, frame, _le32((UInt32(1) << 20) + 1)))
    names.append("chunk past the end")
    cases.append(_set(good, frame, _le32(100000)))
    names.append("end of body with a CRC")
    cases.append(_set(good, end_of_body + 4, List[UInt8](length=1, fill=1)))
    names.append("trailer magic")
    cases.append(_set(good, trailer, lane_bytes_of("XSOT")))
    names.append("trailer length 52")
    cases.append(_set(good, trailer + 4, _le16(52)))
    names.append("trailer length over 4 KiB")
    cases.append(_set(good, trailer + 4, _le16(4097)))
    names.append("a byte of the header")
    cases.append(_set(good, header_len - 1, lane_bytes_of("j")))
    names.append("a byte of the sequence")
    cases.append(_set(good, trailer + 6, List[UInt8](length=1, fill=9)))
    var last = List[UInt8](length=1, fill=good[len(good) - 1] ^ 0xFF)
    names.append("the CRC")
    cases.append(_set(good, len(good) - 1, last))
    var next = raw_record(header_rest("next", BehindLevel.DISK), List[UInt8](), 2, RecordOutcome.LIVE)
    for i in range(len(cases)):
        assert_true(not same_bytes(cases[i], good), names[i])
        var damaged = cases[i].copy()
        damaged.extend(Span(next))
        var found = replay_of(damaged)
        assert_equal(len(found.records), 0, names[i])
        assert_equal(len(found.cuts), 1, names[i])
        assert_true(found.cuts[0] == ReplayCut(LANE, 0), names[i])
        assert_equal(found.next_seq, 1, names[i])


def _read_error(mut reader: BodyReader[MemLaneFs]) -> Optional[String]:
    try:
        _ = reader.read_all()
    except e:
        return Optional[String](String(e))
    return None


def test_a_body_read_back_checks_its_chunk_crcs_length_and_sha256() raises:
    """Asserts that a body read back checks itself: a multi-chunk body reads
    back whole, chunk by chunk; a changed byte, a frame longer than a chunk or
    than the body, a body shorter or longer than its trailer says, another
    SHA-256, a file cut inside the body, and a read that fails are each an
    error naming the file, the offset and the check; a reader that failed or
    ended reads nothing more. Catches a check that is missing, or an error
    that does not say where."""
    var fs = MemLaneFs()
    var opened = open_lanes(fs.share(), config(1, UInt64(1) << 30))
    var lanes = opened.lanes.share()
    var data = body_of(3, (5 * MIB) // 2)
    var stored = write_record(lanes, put_header("big", BehindLevel.PAGE), data)
    var reader = lanes.body(stored)
    var sizes = List[Int]()
    var all = List[UInt8]()
    while True:
        var chunk = reader.next_chunk()
        if not chunk:
            break
        sizes.append(len(chunk.value()))
        all.extend(Span(chunk.value()))
    assert_equal(len(sizes), 3)
    assert_equal(sizes[0], MIB)
    assert_equal(sizes[1], MIB)
    assert_equal(sizes[2], MIB // 2)
    assert_true(same_bytes(all, data), "the whole body")
    assert_true(not reader.next_chunk(), "an ended reader")

    var body_at = stored.at.body
    var lane = stored.at.file
    var prefix = String("LaneError: the body in lane file ", lane)
    var end_of_chunks = body_at + 3 * 8 + UInt64(len(data))

    fs.corrupt(lane, body_at + 8 + 5, 0x01)
    var flipped = lanes.body(stored)
    assert_equal(
        _read_error(flipped).value(),
        String(prefix, " at ", body_at + 8, ": a chunk does not match its CRC32C"),
    )
    fs.corrupt(lane, body_at + 8 + 5, 0x01)

    var other_sha = StoredRecord(stored.seq, stored.at, stored.body_len, Array[UInt8, 32](fill=0))
    var other_sha_reader = lanes.body(other_sha)
    assert_equal(
        _read_error(other_sha_reader).value(),
        String(prefix, " at ", end_of_chunks, ": the body's SHA-256 is not its trailer's"),
    )
    var longer = StoredRecord(stored.seq, stored.at, stored.body_len + 1, stored.sha256)
    var longer_reader = lanes.body(longer)
    assert_equal(
        _read_error(longer_reader).value(),
        String(prefix, " at ", end_of_chunks, ": the body's length is not its trailer's"),
    )
    var shorter = StoredRecord(stored.seq, stored.at, 10, stored.sha256)
    var shorter_reader = lanes.body(shorter)
    assert_equal(
        _read_error(shorter_reader).value(),
        String(prefix, " at ", body_at, ": the body's length is not its trailer's"),
    )

    var failing = lanes.body(stored)
    fs.fail(LaneFsOp.READ, Optional[LaneName](lane), 0, LaneIoKind.OTHER)
    assert_equal(
        _read_error(failing).value(),
        String("LaneError: read of lane file ", lane, ": injected Read failure"),
    )

    var frame = fs.read_range(lane, body_at, 4)
    fs.write_file(lane, body_at, _le32((UInt32(1) << 20) + 1))
    var long_frame = lanes.body(stored)
    var failed_chunk = Optional[String]()
    try:
        _ = long_frame.next_chunk()
    except e:
        failed_chunk = Optional[String](String(e))
    assert_equal(
        failed_chunk.value(),
        String(prefix, " at ", body_at, ": the body's length is not its trailer's"),
    )
    assert_true(not long_frame.next_chunk(), "a reader that failed")
    fs.write_file(lane, body_at, frame)

    fs.resize_file(lane, body_at + 8 + 100)
    var cut_reader = lanes.body(stored)
    assert_equal(
        _read_error(cut_reader).value(),
        String(prefix, " at ", body_at + 8, ": the body is cut short"),
    )


def _fs_read_error(mut fs: MemLaneFs) -> Optional[String]:
    try:
        _ = replay_lanes(fs)
    except e:
        return Optional[String](String(e))
    return None


def test_a_replay_that_cannot_read_a_lane_file_fails_naming_the_file() raises:
    """Asserts that a read of a lane file that fails fails the replay with the
    call, the file and the cause, and that the replay goes on over the same
    files once the fault has passed. Catches a replay that skips a file it
    cannot read, which would drop its records."""
    var file = raw_record(header_rest("one", BehindLevel.DISK), lane_bytes_of("x"), 1, RecordOutcome.LIVE)
    var fs = fs_with(file)
    fs.fail(LaneFsOp.READ, Optional[LaneName](LANE), 0, LaneIoKind.OTHER)
    assert_equal(
        _fs_read_error(fs).value(),
        "LaneError: read of lane file 00000000000000000001.lane: injected Read failure",
    )
    var found = replay_lanes(fs)
    assert_true(same_keys(keys(found), _list("one")), "the fault was spent")


def test_a_replay_is_equal_to_another_only_when_every_part_of_it_is() raises:
    """Asserts that two replays of the same bytes are equal, and that a change
    of any one part (the files, a record, a record kept unread, a cut, or any
    count) makes them unequal. Catches a comparison that leaves a part out,
    which would let a test pass over a replay that differs."""
    var file = raw_record(raw_fields(1, 9, 1), lane_bytes_of("body"), 6, RecordOutcome.LIVE)
    file.extend(Span(raw_record(header_rest("one", BehindLevel.DISK), lane_bytes_of("x"), 1, RecordOutcome.LIVE)))
    var torn = raw_record(header_rest("two", BehindLevel.DISK), lane_bytes_of("y"), 2, RecordOutcome.LIVE)
    file.extend(Span(List[UInt8](Span(torn)[:20])))
    var a = replay_of(file)
    var b = replay_of(file)
    assert_equal(len(a.records), 1)
    assert_equal(len(a.kept), 1)
    assert_equal(len(a.cuts), 1)
    assert_true(a == b, "the same bytes")
    var more = b.copy()
    more.files.append(LaneName(9))
    assert_true(not (a == more), "another number of files")
    var other_file = b.copy()
    other_file.files[0] = LaneName(5)
    assert_true(not (a == other_file), "another file")
    var other_record = b.copy()
    other_record.records[0].stored.seq = 99
    assert_true(not (a == other_record), "another record")
    var other_kept = b.copy()
    other_kept.kept[0].seq = 77
    assert_true(not (a == other_kept), "another kept record")
    var other_cut = b.copy()
    other_cut.cuts[0].offset = 1
    assert_true(not (a == other_cut), "another cut")
    var skipped = b.copy()
    skipped.skipped += 1
    assert_true(not (a == skipped), "another count of skipped")
    var voids = b.copy()
    voids.voids += 1
    assert_true(not (a == voids), "another count of voids")
    var next_seq = b.copy()
    next_seq.next_seq += 1
    assert_true(not (a == next_seq), "another next number")
    var floor = b.copy()
    floor.floor += 1
    assert_true(not (a == floor), "another floor")
    var below = b.copy()
    below.below_floor += 1
    assert_true(not (a == below), "another count below the floor")
    assert_true(a != more, "!= says so too")


def main() raises:
    test_a_record_of_an_unknown_kind_is_skipped_or_kept_by_its_flag()
    test_a_record_with_an_outcome_this_release_does_not_know_is_kept()
    test_a_lane_cut_at_any_byte_keeps_every_whole_record_before_it()
    test_a_damaged_frame_or_checksum_cuts_the_lane_at_its_record()
    test_a_body_read_back_checks_its_chunk_crcs_length_and_sha256()
    test_a_replay_that_cannot_read_a_lane_file_fails_naming_the_file()
    test_a_replay_is_equal_to_another_only_when_every_part_of_it_is()
    print("test_outbox_replay: PASS")
