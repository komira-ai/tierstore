# =============================================================================
# test_group_commit.mojo: the group commit (docs/design/ack-levels.md 6.2):
# what a `page` and a `disk` record wait for, rounds shared by the records
# committed while one is open, and a sync that fails.
#
# Ports crates/tierstore/src/server/outbox/commit_tests.rs. The Rust tests hold
# lane syncs and release them from other threads; here the owner opens a round
# itself (`begin_round`), commits the other records while it is open, and ends
# it (`finish_round`), so each step is in the test's order. The Rust test of a
# sync that panics is not ported (there is no panic to catch); a sync that
# fails is `a_failed_sync_fails_its_round...`.
#
# Catches: a `page` record that pays a sync; a `disk` record that is answered
# before its file is synced; a record that arrives during a round and is
# answered by that round; two records that arrive in a round and do not share
# the next; a sync that fails and is not every later answer's failure; records
# begun after the failure; a `page` record a hand-over's sync leaves in the
# page cache; a hand-over that starts a round with nothing written.
# =============================================================================

from std.testing import assert_equal, assert_true

from tierstore_cache.group_commit import CommitRound
from tierstore_cache.lane_fake_fs import LaneCrash, LaneFsOp, LaneKeep, MemLaneFs
from tierstore_cache.lane_files import LaneIoKind, LaneName
from tierstore_cache.lane_testing import (
    begin_error,
    begin_writer,
    lane_bytes_of,
    commit_error,
    config,
    keys,
    put_header,
    reopen,
    same_keys,
    sync_written_error,
    wait_error,
    write_record,
    write_text,
)
from tierstore_cache.outbox_format import BehindLevel
from tierstore_cache.outbox_lanes import open_lanes


def _list(*items: String) -> List[String]:
    var out = List[String]()
    for item in items:
        out.append(item)
    return out^


def test_one_disk_writer_alone_pays_one_sync_and_a_page_writer_none() raises:
    """Asserts that a `page` record is answered with no sync, and a `disk`
    record alone pays one sync of its lane file, in one round; that round also
    makes the `page` record before it durable, and no later one. Catches a
    `page` record that syncs, or a round that leaves an earlier record in the
    page cache."""
    var fs = MemLaneFs()
    var opened = open_lanes(fs.share(), config(4, UInt64(1) << 30))
    var lanes = opened.lanes.share()
    var page = write_record(lanes, put_header("page", BehindLevel.PAGE), lane_bytes_of("p"))
    assert_equal(fs.count(LaneFsOp.SYNC_DATA, Optional[LaneName](page.at.file)), 0)
    assert_equal(lanes.rounds_finished(), 0)
    assert_equal(lanes.files_dirty(), 1)
    var disk = write_record(lanes, put_header("disk", BehindLevel.DISK), lane_bytes_of("d"))
    assert_true(disk.at.file == page.at.file, "the lane given back is taken again")
    assert_equal(fs.count(LaneFsOp.SYNC_DATA, Optional[LaneName](disk.at.file)), 1)
    assert_equal(lanes.rounds_finished(), 1)
    assert_equal(lanes.files_dirty(), 0)
    assert_true(fs.is_durable(page.at.file, 0, disk.at.end()), "the page record is durable")
    var later = write_record(lanes, put_header("later", BehindLevel.PAGE), lane_bytes_of("l"))
    assert_true(not fs.is_durable(later.at.file, later.at.offset, later.at.len), "a later record is not")
    var after = reopen(fs.crash(LaneCrash.power(LaneKeep.NOTHING)))
    assert_true(same_keys(keys(after.replay), _list("page", "disk")), "the synced records")
    _ = write_record(lanes, put_header("again", BehindLevel.DISK), lane_bytes_of("a"))
    assert_equal(fs.count(LaneFsOp.SYNC_DATA, Optional[LaneName](disk.at.file)), 2)
    assert_equal(lanes.rounds_finished(), 2)
    assert_true(lanes.wait_round(CommitRound(1)), "a round that finished is waited for at once")


def test_a_disk_put_that_arrives_during_a_round_waits_for_the_next_and_shares_it() raises:
    """Asserts the group commit's rounds with the first round held open: a
    `disk` record committed while a round is open waits for the next round,
    not the open one (its wait answers false and is counted), and the records
    of two writers that commit during a round share the next one, which hands
    out each of their files once, in order of name; no round starts before the
    one before it ended. Catches a record answered by a round that began before
    it was written, or a round that syncs a file twice."""
    var fs = MemLaneFs()
    var opened = open_lanes(fs.share(), config(3, UInt64(1) << 30))
    var lanes = opened.lanes.share()
    var first_writer = begin_writer(lanes, put_header("first", BehindLevel.DISK))
    write_text(first_writer, "1")
    var first = first_writer^.commit_gated(True)
    assert_equal(first.round.value().value, 1)
    var round_one_begun = lanes.begin_round()
    var round_one = round_one_begun.take()
    assert_equal(len(round_one), 1)
    assert_true(round_one[0] == first.stored.at.file, "round one syncs the first file")
    assert_true(not lanes.begin_round(), "no round starts while one is open")

    var b_writer = begin_writer(lanes, put_header("b", BehindLevel.DISK))
    var c_writer = begin_writer(lanes, put_header("c", BehindLevel.DISK))
    write_text(b_writer, "b")
    write_text(c_writer, "c")
    var b = b_writer^.commit_gated(True)
    var c = c_writer^.commit_gated(True)
    assert_equal(b.round.value().value, 2)
    assert_equal(c.round.value().value, 2)
    assert_equal(lanes.files_dirty(), 2)
    assert_equal(lanes.rounds_finished(), 0)
    assert_true(not lanes.wait_round(b.round.value()), "round two waits for round one")
    assert_true(not lanes.wait_round(c.round.value()), "and so does the other")
    assert_equal(lanes.waiting_on_round(), 2)

    lanes.finish_round(round_one)
    assert_equal(lanes.rounds_finished(), 1)
    assert_equal(lanes.waiting_on_round(), 0)
    assert_true(lanes.wait_round(first.round.value()), "round one is done")
    var round_two_begun = lanes.begin_round()
    var round_two = round_two_begun.take()
    assert_equal(len(round_two), 2)
    assert_true(b.stored.at.file != c.stored.at.file, "two lanes")
    assert_true(round_two[0] < round_two[1], "in order of name")
    var want_low = b.stored.at.file
    var want_high = c.stored.at.file
    if want_high < want_low:
        want_low = c.stored.at.file
        want_high = b.stored.at.file
    assert_true(round_two[0] == want_low and round_two[1] == want_high, "each file of the round once")
    assert_equal(lanes.rounds_finished(), 1)
    lanes.finish_round(round_two)
    assert_equal(lanes.rounds_finished(), 2)
    assert_true(lanes.wait_round(b.round.value()), "round two is done")
    assert_true(lanes.wait_round(c.round.value()), "for both")


def test_a_failed_sync_fails_its_round_and_the_lanes_take_no_more_records() raises:
    """Asserts that a sync that fails fails every writer of its round and of
    the rounds after it, the one whose round ran and one that waited, with the
    whole message; that a record begun before is not committed (it ends void)
    and no record begins after; and that a round that finished before the
    failure is still waited for. Catches a failure that is reported to one
    writer only, a record committed after the failure, or a round that runs
    after it."""
    var fs = MemLaneFs()
    var opened = open_lanes(fs.share(), config(3, UInt64(1) << 30))
    var lanes = opened.lanes.share()
    _ = write_record(lanes, put_header("good", BehindLevel.DISK), lane_bytes_of("g"))
    var before = begin_writer(lanes, put_header("before", BehindLevel.PAGE))
    write_text(before, "x")
    var leader_writer = begin_writer(lanes, put_header("leader", BehindLevel.DISK))
    write_text(leader_writer, "leader")
    var leader = leader_writer^.commit_gated(True)
    var batch_begun = lanes.begin_round()
    var batch = batch_begun.take()
    assert_equal(len(batch), 1)
    assert_equal(len(lanes.failed_files()), 0)
    var follower_writer = begin_writer(lanes, put_header("follower", BehindLevel.DISK))
    write_text(follower_writer, "follower")
    var follower = follower_writer^.commit_gated(True)
    assert_equal(lanes.files_dirty(), 1)
    fs.fail(LaneFsOp.SYNC_DATA, None, 0, LaneIoKind.OTHER)
    lanes.finish_round(batch)
    var failed = String(
        "LaneError: the sync of lane file ",
        leader.stored.at.file,
        " failed (injected SyncData failure); the outbox takes no record until it restarts",
    )
    assert_equal(wait_error(lanes, leader.round.value()).value(), failed)
    assert_equal(wait_error(lanes, follower.round.value()).value(), failed)
    assert_equal(lanes.rounds_finished(), 2)
    assert_equal(len(lanes.failed_files()), 1)
    assert_true(lanes.failed_files()[0] == leader.stored.at.file, "the failed file")
    assert_equal(commit_error(before^).value(), failed)
    assert_equal(begin_error(lanes, put_header("after", BehindLevel.PAGE)).value(), failed)
    assert_true(lanes.wait_round(CommitRound(1)), "a round that finished before the failure")
    var restarted = reopen(fs.crash(LaneCrash.PROCESS))
    assert_true(same_keys(keys(restarted.replay), _list("good", "leader", "follower")), "the live records")
    assert_equal(restarted.replay.voids, 1)


def test_sync_written_makes_every_page_record_durable_in_one_round() raises:
    """Asserts that `sync_written` makes every lane file written so far
    durable, `page` records included, in one round that syncs each file once,
    so a power loss after it keeps them; with nothing written since, it starts
    no round. Catches a hand-over that leaves `page` records only in the page
    cache, or one that starts a round with nothing to sync."""
    var fs = MemLaneFs()
    var opened = open_lanes(fs.share(), config(2, UInt64(1) << 30))
    var lanes = opened.lanes.share()
    assert_true(lanes.sync_written(), "nothing was written")
    assert_equal(lanes.rounds_finished(), 0)
    var a_writer = begin_writer(lanes, put_header("a", BehindLevel.PAGE))
    var b_writer = begin_writer(lanes, put_header("b", BehindLevel.PAGE))
    write_text(a_writer, "a")
    write_text(b_writer, "b")
    var a = a_writer^.commit()
    var b = b_writer^.commit()
    assert_true(a.at.file != b.at.file, "two lanes")
    assert_true(not fs.is_durable(a.at.file, a.at.offset, a.at.len), "not durable yet")

    assert_true(lanes.sync_written(), "synced")
    assert_equal(lanes.rounds_finished(), 1)
    assert_equal(fs.count(LaneFsOp.SYNC_DATA, Optional[LaneName](a.at.file)), 1)
    assert_equal(fs.count(LaneFsOp.SYNC_DATA, Optional[LaneName](b.at.file)), 1)
    assert_true(lanes.sync_written(), "nothing written since")
    assert_equal(lanes.rounds_finished(), 1)
    var after = reopen(fs.crash(LaneCrash.power(LaneKeep.NOTHING)))
    assert_true(same_keys(keys(after.replay), _list("a", "b")), "both records survive")


def test_sync_written_waits_for_the_round_running_and_fails_after_a_failed_sync() raises:
    """Asserts that a `sync_written` that finds a round open which covers
    every write waits for that round (false, counted) and starts none of its
    own; and that once a sync has failed, it fails as every later record does.
    Catches a hand-over that starts a second round, or one that answers after
    a failed sync."""
    var fs = MemLaneFs()
    var opened = open_lanes(fs.share(), config(1, UInt64(1) << 30))
    var lanes = opened.lanes.share()
    var disk_writer = begin_writer(lanes, put_header("disk", BehindLevel.DISK))
    write_text(disk_writer, "d")
    var disk = disk_writer^.commit_gated(True)
    var batch_begun = lanes.begin_round()
    var batch = batch_begun.take()
    assert_equal(len(batch), 1)
    assert_true(not lanes.sync_written(), "the round is open")
    assert_equal(lanes.waiting_on_round(), 1)
    assert_equal(lanes.rounds_finished(), 0)
    lanes.finish_round(batch)
    assert_true(lanes.wait_round(disk.round.value()), "the writer's round")
    assert_true(lanes.sync_written(), "nothing written since")
    assert_equal(lanes.rounds_finished(), 1)
    assert_equal(fs.count(LaneFsOp.SYNC_DATA, Optional[LaneName](LaneName(1))), 1)

    fs.fail(LaneFsOp.SYNC_DATA, None, 0, LaneIoKind.OTHER)
    var writer = begin_writer(lanes, put_header("fails", BehindLevel.DISK))
    write_text(writer, "f")
    var failed = commit_error(writer^).value()
    assert_equal(
        failed,
        String(
            "LaneError: the sync of lane file ",
            LaneName(1),
            " failed (injected SyncData failure); the outbox takes no record until it restarts",
        ),
    )
    assert_equal(sync_written_error(lanes).value(), failed)


def test_a_commit_while_the_round_it_waits_for_is_held_open_is_refused() raises:
    """Asserts that `commit` of a `disk` record, whose answer waits for a
    round, raises `ROUND_HELD` with the whole message while the owner holds a
    round open (`begin_round`), the record being written all the same, and
    that the round it waits for is waited for once the owner ends the open
    one. Catches a commit that waits for a round nobody will end, or one that
    answers before its file is synced."""
    var fs = MemLaneFs()
    var opened = open_lanes(fs.share(), config(2, UInt64(1) << 30))
    var lanes = opened.lanes.share()
    var first = begin_writer(lanes, put_header("first", BehindLevel.DISK))
    write_text(first, "1")
    var first_ended = first^.commit_gated(True)
    var batch_begun = lanes.begin_round()
    var batch = batch_begun.take()
    assert_true(lanes.round_open(), "a round is open")
    var second = begin_writer(lanes, put_header("second", BehindLevel.DISK))
    write_text(second, "2")
    assert_equal(
        commit_error(second^).value(),
        "LaneError: the group commit round the record waits for is held open",
    )
    lanes.finish_round(batch)
    assert_true(not lanes.round_open(), "the round ended")
    assert_true(lanes.wait_round(first_ended.round.value()), "the first record's round")
    assert_true(lanes.wait_round(CommitRound(2)), "the second record's round runs")
    var after = reopen(fs.crash(LaneCrash.power(LaneKeep.NOTHING)))
    assert_true(same_keys(keys(after.replay), _list("first", "second")), "both records are durable")


def main() raises:
    test_one_disk_writer_alone_pays_one_sync_and_a_page_writer_none()
    test_a_disk_put_that_arrives_during_a_round_waits_for_the_next_and_shares_it()
    test_a_failed_sync_fails_its_round_and_the_lanes_take_no_more_records()
    test_sync_written_makes_every_page_record_durable_in_one_round()
    test_sync_written_waits_for_the_round_running_and_fails_after_a_failed_sync()
    test_a_commit_while_the_round_it_waits_for_is_held_open_is_refused()
    print("test_group_commit: PASS")
