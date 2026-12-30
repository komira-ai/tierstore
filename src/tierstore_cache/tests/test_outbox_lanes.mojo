# =============================================================================
# test_outbox_lanes.mojo: the lanes (docs/design/ack-levels.md 6.1): sequence
# numbers, the wait for a free lane, the move to a new file made ahead of need,
# void records, a restart, and a write or a file that fails.
#
# Ports crates/tierstore/src/server/outbox/lanes_tests.rs, test for test. The
# Rust writer that waits for a free lane is, here, `begin` answering none.
#
# Catches: sequence numbers given in begin order, or taken by a void record; a
# lane that gives a record a file another record is in; a spare made on a
# put's path, or lane files that are not made ahead; a record whose lane file
# a hand-over's sync misses; a body that fails and is indexed or takes a
# number; a restart that writes after a cut tail; a failed write that does not
# break its lane; a configuration other than 16 lanes of 64 MiB.
# =============================================================================

from std.testing import assert_equal, assert_true

from tierstore_cache.lane_core import LaneConfig
from tierstore_cache.lane_fake_fs import LaneCrash, LaneFsOp, LaneKeep, MemLaneFs
from tierstore_cache.lane_error import LaneError, LaneErrorKind
from tierstore_cache.lane_files import LaneIoKind, LaneName
from tierstore_cache.lane_testing import (
    body_bytes,
    begin_error,
    begin_writer,
    body_of,
    lane_bytes_of,
    commit_error,
    config,
    keys,
    open_error,
    prepare_error,
    put_header,
    reopen,
    same_bytes,
    same_keys,
    same_names,
    write_body,
    write_error,
    write_record,
    write_text,
)
from tierstore_cache.outbox_format import BehindLevel, OutboxKind, OutboxWriteMode, RecordHeader
from tierstore_cache.outbox_lanes import Lanes, open_lanes
from tierstore_cache.outbox_record import RecordAt, StoredRecord
from tierstore_cache.outbox_replay import ReplayCut

comptime MIB = 1 << 20


def _list(*items: String) -> List[String]:
    var out = List[String]()
    for item in items:
        out.append(item)
    return out^


def test_the_sequence_is_commit_order_across_lanes_and_a_void_record_takes_none() raises:
    """Asserts that sequence numbers are given in commit order, not in the
    order records began, across lanes, from 1; that a void record takes none;
    and that a restart goes on from one past the highest. Catches a number
    taken when a record begins, or by a void record, or a restart that reuses
    a number."""
    var fs = MemLaneFs()
    var opened = open_lanes(fs.share(), config(2, UInt64(1) << 30))
    var lanes = opened.lanes.share()
    var a = begin_writer(lanes, put_header("a", BehindLevel.PAGE))
    var b = begin_writer(lanes, put_header("b", BehindLevel.PAGE))
    write_text(a, "aa")
    write_text(b, "bb")
    var b_stored = b^.commit()
    var a_stored = a^.commit()
    assert_equal(b_stored.seq, 1)
    assert_equal(a_stored.seq, 2)
    assert_true(a_stored.at.file != b_stored.at.file, "two lanes, two files")
    var v = begin_writer(lanes, put_header("void", BehindLevel.PAGE))
    write_text(v, "vv")
    v^.abort()
    assert_equal(write_record(lanes, put_header("c", BehindLevel.DISK), lane_bytes_of("cc")).seq, 3)

    var again = reopen(fs.crash(LaneCrash.PROCESS))
    assert_true(same_keys(keys(again.replay), _list("b", "a", "c")), "the keys")
    assert_equal(again.replay.voids, 1)
    assert_equal(again.replay.next_seq, 4)
    var again_lanes = again.lanes.share()
    assert_equal(write_record(again_lanes, put_header("d", BehindLevel.PAGE), List[UInt8]()).seq, 4)


def test_a_put_waits_for_a_free_lane() raises:
    """Asserts that with every lane taken `begin` answers that none is free
    (the caller waits), and that once the lane is given back the next record
    takes it: it follows the other's in the same file. Catches a lane given to
    two records, or one that is not given back."""
    var fs = MemLaneFs()
    var opened = open_lanes(fs.share(), config(1, UInt64(1) << 30))
    var lanes = opened.lanes.share()
    var first = begin_writer(lanes, put_header("first", BehindLevel.PAGE))
    write_text(first, "1")
    assert_equal(lanes.free_lanes(), 0)
    assert_true(not lanes.begin(put_header("second", BehindLevel.PAGE)), "no lane is free")
    var first_stored = first^.commit()
    assert_equal(lanes.free_lanes(), 1)
    var second = write_record(lanes, put_header("second", BehindLevel.PAGE), lane_bytes_of("2"))
    assert_true(second.at.file == first_stored.at.file, "the same file")
    assert_equal(second.at.offset, first_stored.at.end())


def test_a_lane_past_lane_bytes_moves_to_a_spare_made_ahead_and_prepare_makes_more() raises:
    """Asserts that a lane moves to a new file once its file passed
    `lane_bytes` after a record, taking a spare made at the start with no
    directory sync on the put's path, and that a `disk` record in it survives
    a power loss (its name was synced ahead), as does the record before it in
    the lane's earlier file, which the same round synced; with no spare left
    the put makes one and syncs the directory itself; `prepare` makes spares
    up to the number of lanes in one directory sync. Catches a spare made on
    a put's path, or a move that loses a record to a power loss."""
    var fs = MemLaneFs()
    var opened = open_lanes(fs.share(), config(1, 150))
    var lanes = opened.lanes.share()
    assert_true(same_names(fs.names(), 1, 2), "a lane and a spare")
    assert_equal(fs.count(LaneFsOp.SYNC_DIR, None), 1)
    var one = write_record(lanes, put_header("one", BehindLevel.PAGE), List[UInt8](length=200, fill=1))
    assert_true(one.at.file == LaneName(1), "the first file")
    var two = write_record(lanes, put_header("two", BehindLevel.DISK), lane_bytes_of("2"))
    assert_true(two.at.file == LaneName(2), "the spare")
    assert_equal(two.at.offset, 0)
    assert_true(two.at.end() < 150, "a small record leaves the lane in its file")
    assert_equal(fs.count(LaneFsOp.SYNC_DIR, None), 1)
    var after = reopen(fs.crash(LaneCrash.power(LaneKeep.NOTHING)))
    assert_true(same_keys(keys(after.replay), _list("one", "two")), "both survive")

    var three = write_record(lanes, put_header("three", BehindLevel.PAGE), List[UInt8](length=200, fill=3))
    assert_true(three.at.file == LaneName(2), "under the bound before it")
    var four = write_record(lanes, put_header("four", BehindLevel.PAGE), lane_bytes_of("4"))
    assert_true(four.at.file == LaneName(3), "made by the put")
    assert_equal(fs.count(LaneFsOp.SYNC_DIR, None), 2)
    assert_equal(lanes.prepare(), 1)
    assert_equal(lanes.prepare(), 0)
    assert_equal(fs.count(LaneFsOp.SYNC_DIR, None), 3)
    _ = write_record(lanes, put_header("five", BehindLevel.PAGE), List[UInt8](length=200, fill=5))
    var six = write_record(lanes, put_header("six", BehindLevel.PAGE), lane_bytes_of("6"))
    assert_true(six.at.file == LaneName(4), "the spare made by prepare")
    assert_equal(fs.count(LaneFsOp.SYNC_DIR, None), 3)


def test_a_sync_once_the_committer_is_told_of_a_record_keeps_it_through_a_power_loss() raises:
    """Asserts that, when `commit_gated` answers, a live record's lane file is
    already among the files the next round of the group commit hands out (the
    only one), and that a round over it keeps the `page` record through a
    power loss; a void record (its claim lapsed) leaves nothing dirty. In the
    Rust release the test runs a `sync_written` inside the `then` of the
    commit; with one owner nothing can run between the trailer's write and the
    answer, so this asserts the state at the answer. Catches a live record's
    lane file left out of the set to sync at the answer (marked only by a
    later call), and a page record a sync of the written files leaves in the
    cache."""
    var fs = MemLaneFs()
    var opened = open_lanes(fs.share(), config(1, UInt64(1) << 30))
    var lanes = opened.lanes.share()
    var void = begin_writer(lanes, put_header("void", BehindLevel.PAGE))
    write_text(void, "body")
    var ended = void^.commit_gated(False)
    assert_true(not ended.live, "void")
    assert_equal(lanes.files_dirty(), 0)
    var writer = begin_writer(lanes, put_header("told", BehindLevel.PAGE))
    write_text(writer, "body")
    var told = writer^.commit_gated(True)
    assert_true(told.live, "live")
    assert_true(not told.round, "a page record waits for no round")
    assert_equal(lanes.files_dirty(), 1)
    var batch = lanes.begin_round()
    assert_true(Bool(batch), "a round opens")
    assert_equal(len(batch.value()), 1)
    assert_true(batch.value()[0] == LaneName(1), "the told record's file")
    lanes.finish_round(batch.value())
    assert_equal(lanes.files_dirty(), 0)
    assert_true(lanes.sync_written(), "nothing left to sync")
    var after = reopen(fs.crash(LaneCrash.power(LaneKeep.NOTHING)))
    assert_true(same_keys(keys(after.replay), _list("told")), "the record survives")


def test_a_body_that_fails_is_void_and_invisible() raises:
    """Asserts that a body that fails leaves a `void` record: given up,
    dropped with its client gone, longer or shorter than its request declared,
    or a delete given a body; none is replayed or takes a sequence number, and
    the next record follows it in the lane. Catches a failed body that is
    indexed, takes a number, waits for a round, or leaves its lane unusable."""
    var fs = MemLaneFs()
    var opened = open_lanes(fs.share(), config(1, UInt64(1) << 30))
    var lanes = opened.lanes.share()

    var given_up = begin_writer(lanes, put_header("given-up", BehindLevel.DISK))
    write_body(given_up, body_of(1, (3 * MIB) // 2))
    given_up^.abort()

    var gone = begin_writer(lanes, put_header("gone", BehindLevel.PAGE))
    write_text(gone, "xy")
    _ = gone^

    var short_header = RecordHeader(
        OutboxKind.PUT, BehindLevel.PAGE, OutboxWriteMode.PLAIN, "declared", String(), Optional[UInt64](10), 0
    )
    var short = begin_writer(lanes, short_header)
    write_text(short, "abc")
    assert_equal(commit_error(short^).value(), "LaneError: a body of 3 bytes where the request declared 10")
    var long_header = RecordHeader(
        OutboxKind.PUT, BehindLevel.PAGE, OutboxWriteMode.PLAIN, "declared", String(), Optional[UInt64](2), 0
    )
    var long = begin_writer(lanes, long_header)
    assert_equal(write_error(long, lane_bytes_of("abc")).value(), "LaneError: a body of 3 bytes where the request declared 2")
    _ = long^

    var delete_header = RecordHeader(
        OutboxKind.DELETE, BehindLevel.PAGE, OutboxWriteMode.PLAIN, "deleted", String(), None, 0
    )
    var with_body = begin_writer(lanes, delete_header)
    assert_equal(write_error(with_body, lane_bytes_of("x")).value(), "LaneError: a delete record has no body")
    _ = with_body^

    var live = write_record(lanes, put_header("live", BehindLevel.PAGE), lane_bytes_of("live"))
    assert_equal(live.seq, 1)
    var again = reopen(fs.crash(LaneCrash.PROCESS))
    assert_true(same_keys(keys(again.replay), _list("live")), "only the live record")
    assert_equal(again.replay.voids, 5)
    assert_equal(len(again.replay.cuts), 0)
    assert_true(again.replay.records[0].stored == live, "the stored record")
    assert_true(same_bytes(body_bytes(again.lanes, live), lane_bytes_of("live")), "the body")
    assert_equal(fs.count(LaneFsOp.SYNC_DATA, Optional[LaneName](LaneName(1))), 0)


def test_a_restart_writes_into_new_files_never_after_a_cut() raises:
    """Asserts that a start writes into new files only: after a process that
    died inside a record left a cut tail, the next records go to files
    numbered after every file there, so a later replay still finds them.
    Catches a restart that appends to a file whose tail was cut."""
    var fs = MemLaneFs()
    var opened = open_lanes(fs.share(), config(1, UInt64(1) << 30))
    var lanes = opened.lanes.share()
    var one = write_record(lanes, put_header("one", BehindLevel.PAGE), lane_bytes_of("1"))
    var dying = begin_writer(lanes, put_header("dying", BehindLevel.PAGE))
    write_body(dying, body_of(2, (3 * MIB) // 2))
    fs.die_after(0)
    _ = dying^
    var crashed = fs.crash(LaneCrash.PROCESS)
    var again = reopen(crashed)
    assert_true(same_keys(keys(again.replay), _list("one")), "the first record")
    assert_equal(len(again.replay.cuts), 1)
    assert_true(again.replay.cuts[0] == ReplayCut(LaneName(1), one.at.end()), "the cut")
    assert_true(same_names(crashed.names(), 1, 2, 3, 4), "a lane and a spare of its own")
    var again_lanes = again.lanes.share()
    var three = write_record(again_lanes, put_header("three", BehindLevel.DISK), lane_bytes_of("3"))
    assert_true(three.at.file == LaneName(3), "a new file")
    var last = reopen(crashed.crash(LaneCrash.PROCESS))
    assert_true(same_keys(keys(last.replay), _list("one", "three")), "both records")
    assert_equal(len(last.replay.cuts), 1)
    assert_true(last.replay.cuts[0] == ReplayCut(LaneName(1), one.at.end()), "the same cut")


def test_a_write_or_a_file_that_fails_breaks_the_record_and_its_lane() raises:
    """Asserts that a write that fails fails its record, which can then only
    be given up, and breaks its lane: the lane's next record starts a new
    file. A failure to make a file or to sync the directory is an error of the
    put or of `prepare`, and the lane is given back. Catches a lane that
    appends after a failed write, or one that is lost when a file cannot be
    made."""
    var fs = MemLaneFs()
    var opened = open_lanes(fs.share(), config(1, UInt64(1) << 30))
    var lanes = opened.lanes.share()
    fs.fail(LaneFsOp.WRITE_AT, None, 0, LaneIoKind.OTHER)
    var w = begin_writer(lanes, put_header("lost", BehindLevel.PAGE))
    write_text(w, "x")
    assert_equal(
        commit_error(w^).value(),
        "LaneError: write of lane file 00000000000000000001.lane: injected WriteAt failure",
    )
    var next = write_record(lanes, put_header("next", BehindLevel.PAGE), lane_bytes_of("n"))
    assert_true(next.at.file == LaneName(2), "the broken lane moved to the spare")

    var chunk = begin_writer(lanes, put_header("chunk", BehindLevel.PAGE))
    fs.fail(LaneFsOp.WRITE_AT, None, 0, LaneIoKind.OTHER)
    assert_true(Bool(write_error(chunk, body_of(4, MIB))), "the full chunk's write")
    var failed = "LaneError: the record has ended, or an earlier write of it failed"
    assert_equal(write_error(chunk, lane_bytes_of("more")).value(), failed)
    assert_equal(commit_error(chunk^).value(), failed)

    fs.fail(LaneFsOp.SET_LEN, None, 0, LaneIoKind.OTHER)
    assert_equal(
        begin_error(lanes, put_header("no file", BehindLevel.PAGE)).value(),
        "LaneError: create of lane file 00000000000000000003.lane: injected SetLen failure",
    )
    fs.fail(LaneFsOp.SYNC_DIR, None, 0, LaneIoKind.OTHER)
    assert_equal(prepare_error(lanes).value(), "LaneError: the outbox directory: injected SyncDir failure")
    var after = write_record(lanes, put_header("after", BehindLevel.PAGE), lane_bytes_of("a"))
    assert_true(after.at.file == LaneName(5), "the lane was given back, and moves on")
    assert_equal(lanes.prepare(), 1)

    var restarted = reopen(fs.crash(LaneCrash.PROCESS))
    assert_true(same_keys(keys(restarted.replay), _list("next", "after")), "the records that were written")
    fs.fail(LaneFsOp.SYNC_DIR, None, 0, LaneIoKind.OTHER)
    assert_equal(
        open_error(fs.share(), config(1, UInt64(1) << 30)).value(),
        "LaneError: the outbox directory: injected SyncDir failure",
    )


def _check_error(mut lanes: Lanes[MemLaneFs], record: StoredRecord) -> Optional[String]:
    try:
        lanes.check(record)
    except e:
        return Optional[String](String(e))
    return None


def test_a_record_is_checked_against_what_was_written() raises:
    """Asserts that `check` reads a record back and accepts it as written, and
    refuses, with the whole message, a record whose sequence number is not the
    one stored, a body whose chunk was changed, and a read that fails; the
    refusal of a body names the file, the offset and the check. Catches a
    check that passes a record that is not as it was written, or one that
    does not read the body."""
    var fs = MemLaneFs()
    var opened = open_lanes(fs.share(), config(1, UInt64(1) << 30))
    var lanes = opened.lanes.share()
    var stored = write_record(lanes, put_header("checked", BehindLevel.DISK), body_of(7, 3000))
    assert_true(not _check_error(lanes, stored), "a record as written")
    var wrong = StoredRecord(stored.seq + 1, stored.at, stored.body_len, stored.sha256)
    assert_equal(
        _check_error(lanes, wrong).value(),
        "LaneError: the record at 0 of lane file 00000000000000000001.lane is not as it was written",
    )
    var elsewhere = StoredRecord(stored.seq, RecordAt(LaneName(77), 0, 30, 100), stored.body_len, stored.sha256)
    assert_true(
        _check_error(lanes, elsewhere).value().startswith("LaneError: read of lane file 00000000000000000077.lane: "),
        "a file that is not there",
    )
    fs.fail(LaneFsOp.READ, Optional[LaneName](stored.at.file), 0, LaneIoKind.OTHER)
    assert_equal(
        _check_error(lanes, stored).value(),
        "LaneError: read of lane file 00000000000000000001.lane: injected Read failure",
    )
    fs.corrupt(stored.at.file, stored.at.body + 8 + 5, 0x01)
    assert_equal(
        _check_error(lanes, stored).value(),
        String(
            "LaneError: the body in lane file 00000000000000000001.lane at ",
            stored.at.body + 8,
            ": a chunk does not match its CRC32C",
        ),
    )


def test_a_configuration_of_fewer_than_one_lane_is_refused() raises:
    """Asserts that opening lanes with 0 or a negative number of lanes fails
    with the exact message and kind, before any file is made or read, and
    that 1 lane opens. Catches lanes opened with no lane, where `begin` would
    answer that none is free forever."""
    var fs = MemLaneFs()
    var message = open_error(fs.share(), config(0, UInt64(1) << 30))
    assert_true(Bool(message), "0 lanes are refused")
    assert_equal(message.value(), "LaneError: the outbox needs at least 1 lane, not 0")
    var negative = open_error(fs.share(), config(-3, UInt64(1) << 30))
    assert_equal(negative.value(), "LaneError: the outbox needs at least 1 lane, not -3")
    assert_equal(len(fs.list()), 0)
    assert_true(not open_error(fs.share(), config(1, UInt64(1) << 30)), "1 lane opens")
    var refused = LaneError.no_lanes(0)
    assert_true(refused.kind == LaneErrorKind.NO_LANES, "the kind")


def test_the_lanes_are_sixteen_of_64_mib_by_default() raises:
    """Asserts the shape of the lanes when the configuration names none:
    16 lanes, each moving to a new file past 64 MiB. Catches another default."""
    assert_true(LaneConfig.default() == config(16, UInt64(64) * UInt64(MIB)), "the default")


def main() raises:
    test_the_sequence_is_commit_order_across_lanes_and_a_void_record_takes_none()
    test_a_put_waits_for_a_free_lane()
    test_a_lane_past_lane_bytes_moves_to_a_spare_made_ahead_and_prepare_makes_more()
    test_a_sync_once_the_committer_is_told_of_a_record_keeps_it_through_a_power_loss()
    test_a_body_that_fails_is_void_and_invisible()
    test_a_restart_writes_into_new_files_never_after_a_cut()
    test_a_write_or_a_file_that_fails_breaks_the_record_and_its_lane()
    test_a_record_is_checked_against_what_was_written()
    test_a_configuration_of_fewer_than_one_lane_is_refused()
    test_the_lanes_are_sixteen_of_64_mib_by_default()
    print("test_outbox_lanes: PASS")
