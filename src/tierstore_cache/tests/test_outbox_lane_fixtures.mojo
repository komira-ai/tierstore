# =============================================================================
# test_outbox_lane_fixtures.mojo: the stored formats of the outbox's lanes,
# read from the bytes a release wrote (docs/stored-formats.md): the lane file
# of version 1 without and with a generation, and the floor file.
#
# Ports, test for test, a_lane_v1_fixture_replays,
# a_lane_record_without_a_generation_reads_as_0 and
# a_lane_record_with_a_generation_reads (replay_tests.rs, which read
# outbox_lane_v1.bin and outbox_lane_v1_generation.bin) and
# an_outbox_floor_v1_fixture_reads_and_is_what_this_release_writes
# (floor_tests.rs, which reads outbox_floor_v1.bin), and the checks of
# crates/compat/tests/outbox_lane.rs on the same two lane files, as far as
# the replay goes: the records the previous release's node starts from are,
# for the first file, the put of `a/b` then the delete of `a/b`, and for the
# second the put of `a/b` then the delete of `a/c`. What that node then sends
# to the upstream (the compat test's `control` and `written`: only the delete
# of `a/b` for the first file, as a delete cancels the put before it, and the
# put of `a/b` and the delete of `a/c` for the second) is the copier's, and
# the start of the previous release over those files is not ported; this
# file asserts the replayed records alone.
#
# Catches: bytes a release writes that are not the fixture's; a fixture that
# does not replay to the records it holds, with their places, lengths, SHA-256
# and generations; a generation read as 0 or a record without one read as
# another; a void record that is replayed; a floor that is not the 17 bytes of
# the fixture.
# =============================================================================

from std.testing import assert_equal, assert_true

from tierstore_cache.lane_fake_fs import MemLaneFs
from tierstore_cache.lane_files import LaneName
from tierstore_cache.lane_testing import (
    body_bytes,
    replay_of,
    lane_bytes_of,
    config,
    fs_with,
    keys,
    put_header,
    read_fixture,
    same_bytes,
    sha256_of,
    write_record,
    write_text,
    begin_writer,
)
from tierstore_cache.outbox_floor import decode_floor, encode_floor
from tierstore_cache.outbox_format import BehindLevel, OutboxKind, OutboxWriteMode, RecordHeader
from tierstore_cache.outbox_lanes import open_lanes
from tierstore_cache.outbox_record import RecordAt, StoredRecord
from tierstore_cache.outbox_replay import LaneReplay, ReplayedRecord, replay_lanes

comptime LANE = LaneName(1)


def _first(generation: UInt64) -> RecordHeader:
    """The put of the fixture: create-only, at `disk`, `a/b` in group `g`, its
    length declared."""
    return RecordHeader(
        OutboxKind.PUT, BehindLevel.DISK, OutboxWriteMode.CREATE_ONLY, "a/b", "g", Optional[UInt64](5), generation
    )


def _delete(generation: UInt64, key: String) -> RecordHeader:
    """The delete of the fixture, at `page`."""
    return RecordHeader(OutboxKind.DELETE, BehindLevel.PAGE, OutboxWriteMode.PLAIN, key.copy(), "g", None, generation)


def _written(first: RecordHeader, delete: RecordHeader) raises -> List[UInt8]:
    """The bytes of lane file 1 once this release has written the put, a put
    given up (void) and the delete."""
    var fs = MemLaneFs()
    var opened = open_lanes(fs.share(), config(1, UInt64(1) << 20))
    var lanes = opened.lanes.share()
    _ = write_record(lanes, first, lane_bytes_of("hello"))
    var void = begin_writer(lanes, put_header("void", BehindLevel.PAGE))
    write_text(void, "xy")
    void^.abort()
    _ = write_record(lanes, delete, List[UInt8]())
    var current = fs.current(LANE)
    return current.take()


def _expected(
    first: RecordHeader,
    delete: RecordHeader,
    put_body: UInt64,
    put_len: UInt64,
    delete_at: UInt64,
    delete_body: UInt64,
    delete_len: UInt64,
) -> LaneReplay:
    var want = LaneReplay()
    want.files.append(LANE)
    want.records.append(
        ReplayedRecord(
            first.copy(), StoredRecord(1, RecordAt(LANE, 0, put_body, put_len), 5, sha256_of(lane_bytes_of("hello")))
        )
    )
    want.records.append(
        ReplayedRecord(
            delete.copy(),
            StoredRecord(2, RecordAt(LANE, delete_at, delete_body, delete_len), 0, sha256_of(List[UInt8]())),
        )
    )
    want.voids = 1
    want.next_seq = 3
    return want^


def _bodies_read(var fs: MemLaneFs, found: LaneReplay) raises -> List[List[UInt8]]:
    var opened = open_lanes(fs.share(), config(1, UInt64(1) << 20))
    var lanes = opened.lanes.share()
    var out = List[List[UInt8]]()
    for i in range(len(found.records)):
        out.append(body_bytes(lanes, found.records[i].stored))
    return out^


def test_a_lane_v1_fixture_replays() raises:
    """Asserts that this release writes the fixture exactly, and reads it back:
    the put and the delete in sequence order with their fields, sequence
    numbers, places, lengths and SHA-256, and their bodies; the void record
    counted and invisible. Reads outbox_lane_v1.bin (the file the Rust test
    `a_lane_v1_fixture_replays` reads). Catches a changed byte of the format,
    or a replay that returns the void record."""
    var fixture = read_fixture("outbox_lane_v1.bin")
    assert_equal(len(fixture), 314)
    var first = _first(0)
    var delete = _delete(0, "a/b")
    assert_true(same_bytes(_written(first, delete), fixture), "the bytes this release writes")

    var fs = fs_with(fixture)
    var found = replay_lanes(fs)
    var want = _expected(first, delete, 30, 110, 217, 247, 97)
    assert_true(found == want, "the replay")
    var bodies = _bodies_read(fs.share(), found)
    assert_true(same_bytes(bodies[0], lane_bytes_of("hello")), "the put's body")
    assert_equal(len(bodies[1]), 0)
    # The records the previous release's node starts from on this file (compat
    # test `the_previous_release_reads_a_lane_with_generations`, its control):
    # the put of `a/b`, then the delete of `a/b`.
    assert_equal(String(found.records[0].header.key), "a/b")
    assert_true(found.records[0].header.kind == OutboxKind.PUT, "a put")
    assert_equal(String(found.records[1].header.key), "a/b")
    assert_true(found.records[1].header.kind == OutboxKind.DELETE, "then a delete")


def test_a_lane_record_without_a_generation_reads_as_0() raises:
    """Asserts that the records of the fixture of version 1, written before a
    header had a generation, read with generation 0: the put and the delete
    are the headers this release writes under no claim. Catches a reader that
    takes bytes of the trailer's framing for a generation."""
    var found = replay_of(read_fixture("outbox_lane_v1.bin"))
    assert_equal(len(found.records), 2)
    assert_true(found.records[0].header == _first(0), "the put")
    assert_true(found.records[1].header == _delete(0, "a/b"), "the delete")
    assert_equal(found.records[0].header.generation, 0)
    assert_equal(found.records[1].header.generation, 0)
    assert_true(len(found.kept) == 0 and len(found.cuts) == 0, "nothing kept or cut")


def test_a_lane_record_with_a_generation_reads() raises:
    """Asserts that this release writes the fixture of a lane written under a
    claim exactly, and reads it back: the put and the delete of `a/c` carry
    generation 7, after their group, in headers 8 bytes longer, with the
    places, lengths and SHA-256 of their records and their bodies; the void
    record carries none. Reads outbox_lane_v1_generation.bin (the file the Rust
    test `a_lane_record_with_a_generation_reads` reads). Catches a generation
    that is dropped, misplaced or read from the wrong bytes."""
    var fixture = read_fixture("outbox_lane_v1_generation.bin")
    assert_equal(len(fixture), 330)
    assert_equal(len(fixture), len(read_fixture("outbox_lane_v1.bin")) + 16)
    var first = _first(7)
    var delete = _delete(7, "a/c")
    assert_true(same_bytes(_written(first, delete), fixture), "the bytes this release writes")

    var fs = fs_with(fixture)
    var found = replay_lanes(fs)
    var want = _expected(first, delete, 38, 118, 225, 263, 105)
    assert_true(found == want, "the replay")
    assert_equal(found.records[0].header.generation, 7)
    assert_equal(found.records[1].header.generation, 7)
    var bodies = _bodies_read(fs.share(), found)
    assert_true(same_bytes(bodies[0], lane_bytes_of("hello")), "the put's body")
    assert_equal(len(bodies[1]), 0)
    # The records the previous release's node starts from on this file (compat
    # test `the_previous_release_reads_a_lane_with_generations`): the put of
    # `a/b` and the delete of `a/c`.
    assert_equal(String(found.records[0].header.key), "a/b")
    assert_true(found.records[0].header.kind == OutboxKind.PUT, "a put")
    assert_equal(String(found.records[1].header.key), "a/c")
    assert_true(found.records[1].header.kind == OutboxKind.DELETE, "a delete")


def test_an_outbox_floor_v1_fixture_reads_and_is_what_this_release_writes() raises:
    """Asserts that the fixture is the floor 42 as this release writes it, and
    that this release reads it. Reads outbox_floor_v1.bin (the file the Rust
    test `an_outbox_floor_v1_fixture_reads_and_is_what_this_release_writes`
    reads). Catches a floor file whose bytes differ from version 1's."""
    var fixture = read_fixture("outbox_floor_v1.bin")
    assert_equal(len(fixture), 17)
    assert_true(same_bytes(encode_floor(42), fixture), "the bytes this release writes")
    assert_equal(decode_floor(Span(fixture)), 42)


def main() raises:
    test_a_lane_v1_fixture_replays()
    test_a_lane_record_without_a_generation_reads_as_0()
    test_a_lane_record_with_a_generation_reads()
    test_an_outbox_floor_v1_fixture_reads_and_is_what_this_release_writes()
    print("test_outbox_lane_fixtures: PASS")
