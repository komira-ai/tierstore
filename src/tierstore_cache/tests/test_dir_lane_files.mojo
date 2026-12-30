# =============================================================================
# test_dir_lane_files.mojo: the lane files in a directory of the local file
# system, their names, the floor file in a directory, and the lanes running on
# a directory.
#
# Ports crates/tierstore/src/server/outbox/dir_files_tests.rs, test for test,
# and the directory test of floor_tests.rs. Each test makes its own directory
# under the test's scratch directory.
#
# Catches: a lane file made twice or listed with a file that is not one; a
# write that does not land at its offset; a read past the end that is not
# short; a missing file that is not NotFound; a floor that is written in
# place, left beside a temporary file, or listed as a lane file; a restart that
# does not replay what a directory holds; a lane name other than 20 digits and
# `.lane`.
# =============================================================================

from libc.dir_walk import list_dir
from std.os import makedirs
from std.os import getenv
from std.testing import assert_equal, assert_true

from tierstore_cache.lane_files import DirLaneFiles, LaneFiles, LaneIoError, LaneIoKind, LaneName
from tierstore_cache.lane_testing import (
    body_bytes,
    body_of,
    lane_bytes_of,
    config,
    keys,
    put_header,
    same_bytes,
    same_keys,
    same_names,
    lane_scratch,
    write_record,
)
from tierstore_cache.outbox_floor import encode_floor
from tierstore_cache.outbox_format import BehindLevel
from tierstore_cache.outbox_lanes import open_lanes
from tierstore_cache.outbox_replay import replay_lanes

comptime MIB = 1 << 20


def _list(*items: String) -> List[String]:
    var out = List[String]()
    for item in items:
        out.append(item)
    return out^


def _touch(path: String) raises:
    with open(path, "w") as file:
        file.write("")


def _create_error(mut files: DirLaneFiles, name: LaneName) -> Optional[LaneIoError]:
    try:
        files.create(name)
    except e:
        return Optional[LaneIoError](e^)
    return None


def _len_error(mut files: DirLaneFiles, name: LaneName) -> Optional[LaneIoError]:
    try:
        _ = files.len(name)
    except e:
        return Optional[LaneIoError](e^)
    return None


def _read_error(mut files: DirLaneFiles, name: LaneName) -> Optional[LaneIoError]:
    try:
        _ = files.read_at(name, 0, 1)
    except e:
        return Optional[LaneIoError](e^)
    return None


def _write_error(mut files: DirLaneFiles, name: LaneName) -> Optional[LaneIoError]:
    try:
        files.write_at(name, 0, lane_bytes_of("x"))
    except e:
        return Optional[LaneIoError](e^)
    return None


def _sync_error(mut files: DirLaneFiles, name: LaneName) -> Optional[LaneIoError]:
    try:
        files.sync_data(name)
    except e:
        return Optional[LaneIoError](e^)
    return None


def _list_error(mut files: DirLaneFiles) -> Optional[LaneIoError]:
    try:
        _ = files.list()
    except e:
        return Optional[LaneIoError](e^)
    return None


def _sync_dir_error(mut files: DirLaneFiles) -> Optional[LaneIoError]:
    try:
        files.sync_dir()
    except e:
        return Optional[LaneIoError](e^)
    return None


def _remove_error(mut files: DirLaneFiles, name: LaneName) -> Optional[LaneIoError]:
    try:
        files.remove(name)
    except e:
        return Optional[LaneIoError](e^)
    return None


def _make_dir_error(mut files: DirLaneFiles) -> Optional[LaneIoError]:
    try:
        files.make_dir()
    except e:
        return Optional[LaneIoError](e^)
    return None


def _read_floor_error(mut files: DirLaneFiles) -> Optional[LaneIoError]:
    try:
        _ = files.read_floor()
    except e:
        return Optional[LaneIoError](e^)
    return None


def _replay_error(mut files: DirLaneFiles) -> Optional[String]:
    try:
        _ = replay_lanes(files)
    except e:
        return Optional[String](String(e))
    return None


def scratch(name: String) raises -> String:
    """The directory `name` under the test's scratch directory, made."""
    return lane_scratch(getenv("TEST_TMPDIR", ""), name)


def test_lane_files_in_a_directory_are_made_written_read_synced_and_listed() raises:
    """Asserts each call on a directory's lane files: a file is made once,
    written in place, read back short only where it ends, synced; the listing
    holds lane files alone, in order; a call on a missing file or directory is
    an error, and a replay over a missing directory names it. Catches a file
    made over another, a listing that holds notes, other names or a directory,
    a write that misses its offset, or a missing file that is not NotFound."""
    var dir = scratch("tsoutbox-files")
    var files = DirLaneFiles(dir)
    var two = LaneName(2)
    var one = LaneName(1)
    files.create(two)
    assert_true(_create_error(files, two).value().kind == LaneIoKind.ALREADY_EXISTS, "made once")
    files.create(one)
    for other in ["notes", "1.lane", "0000000000000000000x.lane", "00000000000000000003.lanes"]:
        _touch(String(dir, "/", other))
    makedirs(String(dir, "/sub"))
    var listed = files.list()
    assert_true(same_names(listed, 1, 2), "lane files alone, in order")
    assert_equal(files.len(two), 0)
    files.write_at(two, 3, lane_bytes_of("abc"))
    files.write_at(two, 0, lane_bytes_of("x"))
    assert_equal(files.len(two), 6)
    var whole = List[UInt8]()
    whole.append(UInt8(ord("x")))
    whole.append(0)
    whole.append(0)
    whole.extend(Span(lane_bytes_of("abc")))
    assert_true(same_bytes(files.read_at(two, 0, 6), whole), "written in place")
    assert_true(same_bytes(files.read_at(two, 4, 10), lane_bytes_of("bc")), "short where it ends")
    assert_equal(len(files.read_at(two, 9, 1)), 0)
    files.sync_data(two)
    files.sync_dir()

    var missing = LaneName(7)
    assert_true(_len_error(files, missing).value().kind == LaneIoKind.NOT_FOUND, "len")
    assert_true(_read_error(files, missing).value().kind == LaneIoKind.NOT_FOUND, "read")
    assert_true(_write_error(files, missing).value().kind == LaneIoKind.NOT_FOUND, "write")
    assert_true(_sync_error(files, missing).value().kind == LaneIoKind.NOT_FOUND, "sync")
    var gone = DirLaneFiles(String(dir, "/gone"))
    var listing = _list_error(gone)
    assert_true(listing.value().kind == LaneIoKind.NOT_FOUND, "a missing directory")
    assert_true(_sync_dir_error(gone).value().kind == LaneIoKind.NOT_FOUND, "its sync")
    assert_equal(
        _replay_error(gone).value(),
        String("LaneError: the outbox directory: ", listing.value()),
    )


def test_the_lanes_run_on_a_directory_and_a_restart_replays_them() raises:
    """Asserts that the lanes run on a directory: records of each level and a
    body of three chunks are written, and a second open, as a restart,
    replays them with their bodies and writes into files of its own. Catches a
    restart that loses a record on the real file system, or that appends to a
    file a replay read."""
    var dir = scratch("tsoutbox-lanes")
    var files = DirLaneFiles(dir)
    var opened = open_lanes(files.copy(), config(2, UInt64(1) << 30))
    assert_equal(len(opened.replay.records), 0)
    var lanes = opened.lanes.share()
    var big = body_of(5, (5 * MIB) // 2)
    _ = write_record(lanes, put_header("page", BehindLevel.PAGE), lane_bytes_of("p"))
    _ = write_record(lanes, put_header("disk", BehindLevel.DISK), lane_bytes_of("d"))
    _ = write_record(lanes, put_header("big", BehindLevel.DISK), big)

    var again = open_lanes(files.copy(), config(2, UInt64(1) << 30))
    assert_true(same_keys(keys(again.replay), _list("page", "disk", "big")), "the records")
    assert_equal(len(again.replay.cuts), 0)
    var again_lanes = again.lanes.share()
    var read = List[List[UInt8]]()
    for i in range(len(again.replay.records)):
        read.append(body_bytes(again_lanes, again.replay.records[i].stored))
    assert_true(same_bytes(read[0], lane_bytes_of("p")), "page body")
    assert_true(same_bytes(read[1], lane_bytes_of("d")), "disk body")
    assert_true(same_bytes(read[2], big), "big body")
    var listed = files.list()
    assert_true(same_names(listed, 1, 2, 3, 4, 5, 6, 7, 8), "four files for each open")
    var new = write_record(again_lanes, put_header("new", BehindLevel.PAGE), lane_bytes_of("n"))
    assert_true(new.at.file.value > 4, "a file of its own")


def test_a_lane_file_is_named_by_twenty_digits() raises:
    """Asserts the names of lane files: 20 digits and `.lane`, read back as
    written, and nothing else read as a name. Catches a name of another width,
    a parse that takes a sign, a suffix, a letter or a number past `u64`."""
    var biggest = LaneName(UInt64(0xFFFFFFFFFFFFFFFF))
    assert_equal(String(LaneName(1)), "00000000000000000001.lane")
    assert_equal(String(biggest), "18446744073709551615.lane")
    var names = List[LaneName]()
    names.append(LaneName(0))
    names.append(LaneName(1))
    names.append(biggest)
    for i in range(len(names)):
        var parsed = LaneName.parse(String(names[i]))
        assert_true(Bool(parsed), "parses")
        assert_true(parsed.value() == names[i], "as written")
    for other in [
        "1.lane",
        "00000000000000000001",
        "00000000000000000001.lane.tmp",
        "0000000000000000000a.lane",
        "+0000000000000000001.lane",
        "99999999999999999999.lane",
        "000000000000000000001.lane",
        "00000000000000000001.lanx",
    ]:
        assert_true(not LaneName.parse(String(other)), String(other))


def test_the_floor_in_a_directory_is_replaced_whole_and_a_lane_file_removed() raises:
    """Asserts that in a directory: the directory is made with its parents, the
    floor is absent until written, then replaced whole with no new file left
    beside it and not listed as a lane file; a lane file is removed; and a
    floor that cannot be read is an error. Catches a floor written in place, a
    temporary file left behind, a floor listed as a lane file, or a removal
    that leaves the file."""
    var dir = scratch("tsoutbox-floor")
    var outbox = String(dir, "/deep/outbox")
    var files = DirLaneFiles(outbox)
    assert_true(_list_error(files).value().kind == LaneIoKind.NOT_FOUND, "no directory yet")
    files.make_dir()
    files.make_dir()
    assert_true(not files.read_floor(), "no floor yet")
    files.write_floor(encode_floor(5))
    files.write_floor(encode_floor(9))
    assert_true(same_bytes(files.read_floor().value(), encode_floor(9)), "replaced whole")
    var entries = list_dir(outbox)
    assert_equal(len(entries), 1)
    assert_equal(entries[0].path, "floor")
    files.create(LaneName(1))
    assert_true(same_names(files.list(), 1), "the lane file")
    files.remove(LaneName(1))
    assert_equal(len(files.list()), 0)
    assert_true(_remove_error(files, LaneName(1)).value().kind == LaneIoKind.NOT_FOUND, "removed once")

    var blocked = DirLaneFiles(String(outbox, "/floor/x"))
    assert_true(Bool(_make_dir_error(blocked)), "a directory under a file")

    var odd = DirLaneFiles(String(dir, "/odd"))
    var odd_floor = String(dir, "/odd/floor")
    _ = _make_dir_error(odd)
    var maker = DirLaneFiles(odd_floor)
    maker.make_dir()
    assert_true(Bool(_read_floor_error(odd)), "a floor that is a directory")


def test_a_directory_that_fails_gives_the_error_of_the_call() raises:
    """Asserts that a call that the file system refuses is an error naming the
    path and the cause, and not an answer: a lane file that is a directory
    cannot be read, written or synced; a directory that is a file cannot be
    listed; a floor cannot be written into a directory that is not
    there; and a replay over a floor that is a directory fails, naming the
    directory. Catches a call that answers as if it had worked."""
    var dir = scratch("tsoutbox-failing")
    var files = DirLaneFiles(dir)
    makedirs(String(dir, "/00000000000000000009.lane"))
    var odd = LaneName(9)
    assert_true(_read_error(files, odd).value().kind == LaneIoKind.OTHER, "read")
    assert_true(_write_error(files, odd).value().kind == LaneIoKind.OTHER, "write")
    assert_true(_sync_error(files, odd).value().kind == LaneIoKind.OTHER, "sync")

    var plain = String(dir, "/plain")
    _touch(plain)
    var as_dir = DirLaneFiles(plain)
    assert_equal(String(_list_error(as_dir).value()), String(plain, ": Not a directory"))

    var gone = DirLaneFiles(String(dir, "/gone"))
    var refused = Optional[LaneIoError]()
    try:
        gone.write_floor(encode_floor(1))
    except e:
        refused = Optional[LaneIoError](e^)
    assert_true(refused.value().kind == LaneIoKind.OTHER, "a floor in a missing directory")

    makedirs(String(dir, "/oddfloor/floor"))
    var odd_floor = DirLaneFiles(String(dir, "/oddfloor"))
    assert_equal(
        _replay_error(odd_floor).value(),
        String("LaneError: the outbox directory: ", dir, "/oddfloor/floor: Is not a regular file"),
    )


def main() raises:
    test_lane_files_in_a_directory_are_made_written_read_synced_and_listed()
    test_the_lanes_run_on_a_directory_and_a_restart_replays_them()
    test_a_lane_file_is_named_by_twenty_digits()
    test_the_floor_in_a_directory_is_replaced_whole_and_a_lane_file_removed()
    test_a_directory_that_fails_gives_the_error_of_the_call()
    print("test_dir_lane_files: PASS")
