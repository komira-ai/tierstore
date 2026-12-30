# =============================================================================
# test_outbox_floor.mojo: the outbox's floor file, the replay below it, and the
# read of a window of a body.
#
# Ports crates/tierstore/src/server/outbox/floor_tests.rs, test for test, but
# the one on a directory (test_dir_lane_files.mojo) and the one on the stored
# fixture (test_outbox_lane_fixtures.mojo). Where the Rust tests slice the
# fixture, these slice `encode_floor(42)`, which that fixture test asserts is
# the same bytes.
#
# Catches: a floor that a later version's fields break; a damaged floor that a
# replay reads past; records below the floor that are replayed or not counted;
# a next sequence number that ignores the floor; a window that gives other
# bytes than its own, reads a chunk it does not need, or checks none of the
# chunks it reads.
# =============================================================================

from hashing import crc32c
from std.testing import assert_equal, assert_true

from tierstore_cache.lane_bytes import push_le32, push_le64
from tierstore_cache.lane_error import LaneError, LaneErrorKind
from tierstore_cache.lane_fake_fs import LaneCrash, MemLaneFs
from tierstore_cache.lane_files import LaneFiles, LaneName
from tierstore_cache.lane_testing import (
    begin_writer,
    body_of,
    lane_bytes_of,
    config,
    keys,
    put_header,
    same_bytes,
    same_keys,
    write_record,
)
from tierstore_cache.outbox_floor import FloorError, decode_floor, encode_floor
from tierstore_cache.outbox_format import LANE_CHUNK_BYTES, BehindLevel
from tierstore_cache.outbox_lanes import Lanes, open_lanes
from tierstore_cache.outbox_record import StoredRecord
from tierstore_cache.outbox_replay import replay_lanes


def _floor_error(bytes: List[UInt8]) -> Optional[FloorError]:
    try:
        _ = decode_floor(Span(bytes))
    except e:
        return Optional[FloorError](e)
    return None


def _replay_error(mut fs: MemLaneFs) -> Optional[LaneError]:
    try:
        _ = replay_lanes(fs)
    except e:
        return Optional[LaneError](e^)
    return None


def _window(mut lanes: Lanes[MemLaneFs], stored: StoredRecord, first: UInt64, length: UInt64) raises LaneError -> List[UInt8]:
    """The bytes a reader of the window gives."""
    var reader = lanes.body_window(stored, first, length)
    var out = List[UInt8]()
    while True:
        var chunk = reader.next_chunk()
        if not chunk:
            break
        out.extend(Span(chunk.value()))
    return out^


def _window_fails(mut lanes: Lanes[MemLaneFs], stored: StoredRecord, first: UInt64, length: UInt64) -> Optional[LaneError]:
    try:
        _ = _window(lanes, stored, first, length)
    except e:
        return Optional[LaneError](e^)
    return None


def test_a_floor_of_a_later_version_with_more_fields_reads() raises:
    """Asserts that a floor of a later version with fields between the floor
    and the CRC reads as its floor. Catches a reader that refuses a floor
    longer than version 1's."""
    var bytes = lane_bytes_of("TSOF")
    bytes.append(2)
    push_le64(bytes, 7)
    bytes.extend(Span(lane_bytes_of("later fields")))
    var crc = crc32c(Span(bytes))
    push_le32(bytes, crc)
    assert_equal(decode_floor(Span(bytes)), 7)


def test_a_floor_file_that_does_not_read_refuses_the_replay() raises:
    """Asserts that a file too short, without the magic, or whose CRC does not
    match is not a floor, and that a replay over it refuses to go on, with the
    whole message. Catches a replay that goes on with floor 0 over a damaged
    floor, which would bring back records already passed."""
    var fixture = encode_floor(42)
    assert_equal(len(fixture), 17)
    var short = List[UInt8](Span(fixture)[:16])
    assert_true(_floor_error(short).value() == FloorError.NOT_A_FLOOR, "too short")
    assert_equal(String(FloorError.NOT_A_FLOOR), "the outbox's floor file is not a floor file")
    var other = fixture.copy()
    other[0] = UInt8(ord("X"))
    assert_true(_floor_error(other).value() == FloorError.NOT_A_FLOOR, "no magic")
    var flipped = fixture.copy()
    flipped[6] ^= 1
    assert_true(_floor_error(flipped).value() == FloorError.CRC, "a changed byte")

    var fs = MemLaneFs()
    fs.write_floor(flipped)
    var refused_error = _replay_error(fs)
    var refused = refused_error.take()
    assert_true(refused.kind == LaneErrorKind.FLOOR, "the kind")
    assert_true(refused.floor == FloorError.CRC, "the floor error")
    assert_equal(String(refused), "LaneError: the outbox's floor file does not match its CRC32C")


def test_a_replay_drops_the_records_below_the_floor() raises:
    """Asserts that the records below the floor have passed: a replay drops
    them and counts them, keeps the rest, and numbers the next record after
    both; a floor above every record (their files removed) still numbers the
    next record from it. Catches a replay that returns a record below the
    floor or numbers the next one from the records alone."""
    var fs = MemLaneFs()
    var opened = open_lanes(fs.share(), config(1, UInt64(1) << 20))
    var lanes = opened.lanes.share()
    for key in ["a", "b", "c"]:
        _ = write_record(lanes, put_header(String(key), BehindLevel.DISK), lane_bytes_of("bytes"))
    var floor_files = fs.share()
    floor_files.write_floor(encode_floor(3))
    var found = replay_lanes(floor_files)
    var want = List[String]()
    want.append("c")
    assert_true(same_keys(keys(found), want), "only the record at the floor")
    assert_equal(found.floor, 3)
    assert_equal(found.below_floor, 2)
    assert_equal(found.next_seq, 4)

    var bare = MemLaneFs()
    bare.write_floor(encode_floor(10))
    var none = replay_lanes(bare)
    assert_equal(len(none.records), 0)
    assert_equal(none.floor, 10)
    assert_equal(none.next_seq, 10)


def test_a_window_of_a_body_reads_only_its_bytes_and_checks_the_chunks_it_reads() raises:
    """Asserts that a window of a body gives exactly its bytes, from one chunk
    or across chunks, at the start or the end, or none; it checks the chunks it
    reads and no other: a damaged first chunk fails a window over it and not
    one that starts in the third, and a window past the end of the body fails.
    Catches a window that gives other bytes, reads (or checks) a chunk it does
    not need, or passes a damaged chunk."""
    var fs = MemLaneFs()
    var opened = open_lanes(fs.share(), config(1, UInt64(1) << 30))
    var lanes = opened.lanes.share()
    var whole = body_of(9, LANE_CHUNK_BYTES * 2 + LANE_CHUNK_BYTES // 2)
    var stored = write_record(lanes, put_header("big", BehindLevel.PAGE), whole)
    var chunk = UInt64(LANE_CHUNK_BYTES)
    var total = UInt64(len(whole))
    var firsts = List[UInt64]()
    var lengths = List[UInt64]()
    firsts.append(0)
    lengths.append(10)
    firsts.append(5)
    lengths.append(100)
    firsts.append(chunk - 3)
    lengths.append(7)
    firsts.append(chunk - 1)
    lengths.append(chunk + 2)
    firsts.append(total - 4)
    lengths.append(4)
    firsts.append(0)
    lengths.append(total)
    firsts.append(chunk)
    lengths.append(0)
    for i in range(len(firsts)):
        var want = List[UInt8](Span(whole)[Int(firsts[i]) : Int(firsts[i] + lengths[i])])
        var got = _window(lanes, stored, firsts[i], lengths[i])
        assert_true(same_bytes(got, want), String(firsts[i], "+", lengths[i]))

    # The first chunk's bytes start after the header and the chunk's own frame.
    var first_chunk = stored.at.body + 8
    fs.corrupt(LaneName(1), first_chunk + 1, 0xFF)
    var third = _window(lanes, stored, chunk * 2, 10)
    assert_true(same_bytes(third, List[UInt8](Span(whole)[LANE_CHUNK_BYTES * 2 : LANE_CHUNK_BYTES * 2 + 10])), "third")
    var failed = _window_fails(lanes, stored, 0, 10)
    assert_true(Bool(failed), "a damaged first chunk")
    assert_true(failed.value().kind == LaneErrorKind.BODY, "a body error")
    var past = _window_fails(lanes, stored, total - 2, 10)
    assert_true(Bool(past), "a window past the end")
    assert_true(past.value().kind == LaneErrorKind.BODY, "a body error")


def main() raises:
    test_a_floor_of_a_later_version_with_more_fields_reads()
    test_a_floor_file_that_does_not_read_refuses_the_replay()
    test_a_replay_drops_the_records_below_the_floor()
    test_a_window_of_a_body_reads_only_its_bytes_and_checks_the_chunks_it_reads()
    print("test_outbox_floor: PASS")
