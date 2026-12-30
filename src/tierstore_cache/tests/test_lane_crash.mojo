# =============================================================================
# test_lane_crash.mojo: crashes of the lanes on the crash-modelling file system
# (docs/design/ack-levels.md 6.4): a kill of the process, a power loss that
# drops, keeps or tears each write not yet synced, and the cut rule under both.
#
# Ports crates/tierstore/src/server/outbox/crash_tests.rs, test for test.
#
# Catches: a kill that loses a `page` or a `disk` record; a power loss that
# loses a `disk` record or a `page` record before the last sync; a replay that
# keeps a record after a bad one in a lane, or whose body does not read back
# whole; a cut at the wrong place or where no bytes follow; a `page` record
# torn before a synced record of any lane.
# =============================================================================

from std.testing import assert_equal, assert_true

from tierstore_cache.lane_core import LaneConfig
from tierstore_cache.lane_fake_fs import LaneCrash, LaneKeep, MemLaneFs
from tierstore_cache.lane_files import LaneName
from tierstore_cache.lane_testing import (
    body_bytes,
    begin_writer,
    body_of,
    lane_bytes_of,
    config,
    keys,
    put_header,
    reopen,
    same_bytes,
    write_body,
    write_record,
)
from tierstore_cache.outbox_format import BehindLevel
from tierstore_cache.outbox_lanes import Lanes, OpenedLanes, open_lanes
from tierstore_cache.outbox_record import StoredRecord
from tierstore_cache.outbox_replay import LaneReplay, ReplayCut

comptime MIB = 1 << 20


def _keeps() -> List[LaneKeep]:
    """The keeps a power loss is tried with: none, every one, and 64 seeded
    choices."""
    var out = List[LaneKeep]()
    out.append(LaneKeep.NOTHING)
    out.append(LaneKeep.EVERYTHING)
    for seed in range(64):
        out.append(LaneKeep.seeded(UInt64(seed)))
    return out^


def _assert_bodies(
    mut opened: OpenedLanes[MemLaneFs], written_keys: List[String], written_bodies: List[List[UInt8]]
) raises:
    """Asserts that every replayed record's body reads back whole and checked,
    as written."""
    for i in range(len(opened.replay.records)):
        var key = opened.replay.records[i].header.key.copy()
        var at = -1
        for j in range(len(written_keys)):
            if written_keys[j] == key:
                at = j
        assert_true(at >= 0, key)
        var read = body_bytes(opened.lanes, opened.replay.records[i].stored)
        assert_true(same_bytes(read, written_bodies[at]), key)


def test_a_kill_of_the_process_loses_no_page_or_disk_write() raises:
    """Asserts that a kill of the process loses no `page` and no `disk` record:
    after 6 of each, with bodies from empty to three chunks, and with a record
    half written when the process died, a restart replays all 12 in commit
    order with their bodies, and cuts only the lane file of the record that
    was half written, at that record. Catches a record the kill loses, a body
    that does not read back, or a cut anywhere else."""
    var fs = MemLaneFs()
    var opened = open_lanes(fs.share(), config(4, UInt64(1) << 30))
    var lanes = opened.lanes.share()
    var written_keys = List[String]()
    var written_bodies = List[List[UInt8]]()
    for i in range(6):
        for level_at in range(2):
            var level = BehindLevel.PAGE
            var name = String("Page-", i)
            if level_at == 1:
                level = BehindLevel.DISK
                name = String("Disk-", i)
            var size = 100 * i
            if i == 3:
                size = (5 * MIB) // 2
            var data = body_of(UInt8(i), size)
            _ = write_record(lanes, put_header(name, level), data)
            written_keys.append(name^)
            written_bodies.append(data^)
    var half = begin_writer(lanes, put_header("half", BehindLevel.DISK))
    write_body(half, body_of(9, (3 * MIB) // 2))
    fs.die_after(0)
    _ = half^

    var again = reopen(fs.crash(LaneCrash.PROCESS))
    var got = keys(again.replay)
    assert_equal(len(got), len(written_keys))
    for i in range(len(got)):
        assert_equal(got[i], written_keys[i])
        assert_equal(again.replay.records[i].stored.seq, UInt64(i + 1))
    _assert_bodies(again, written_keys, written_bodies)
    var last = again.replay.records[len(again.replay.records) - 1].stored.at
    assert_equal(len(again.replay.cuts), 1)
    assert_true(again.replay.cuts[0] == ReplayCut(last.file, last.end()), "the one cut")


def test_a_power_loss_keeps_every_disk_write_and_cuts_page_writes_after_the_last_sync() raises:
    """Asserts what a power loss keeps: with the writes not yet synced dropped,
    kept or torn as each keep chooses, every `disk` record and every `page`
    record before the last sync is replayed; of the `page` records after it, a
    prefix in lane order; the lane is cut at its first bad record, and only
    when bytes follow the last whole one; and no record is replayed whose body
    does not read back whole. Catches a lost `disk` record, a record kept after
    a bad one, or a cut that is missing or misplaced."""
    var order = List[String]()
    for key in ["p1", "d1", "p2", "d2", "p3", "p4", "p5"]:
        order.append(String(key))
    var cut_somewhere = False
    var keeps = _keeps()
    for k in range(len(keeps)):
        var keep = keeps[k]
        var label = String(keep)
        var fs = MemLaneFs()
        var opened = open_lanes(fs.share(), config(1, UInt64(1) << 30))
        var lanes = opened.lanes.share()
        var written_bodies = List[List[UInt8]]()
        var stored = List[StoredRecord]()
        for i in range(len(order)):
            var level = BehindLevel.PAGE
            if order[i].startswith("d"):
                level = BehindLevel.DISK
            var data = body_of(UInt8(i), 50 + 40 * i)
            stored.append(write_record(lanes, put_header(order[i], level), data))
            written_bodies.append(data^)
        var after = fs.crash(LaneCrash.power(keep))
        var length = UInt64(len(after.current(LaneName(1)).value()))
        var again = reopen(after)
        var got = keys(again.replay)
        assert_true(len(got) >= 4, String(label, ": every record up to d2"))
        for i in range(len(got)):
            assert_equal(got[i], order[i], String(label, ": a prefix"))
        _assert_bodies(again, order, written_bodies)
        var whole_end = stored[len(got) - 1].at.end()
        if length > whole_end:
            assert_equal(len(again.replay.cuts), 1, label)
            assert_true(again.replay.cuts[0] == ReplayCut(LaneName(1), whole_end), label)
            cut_somewhere = True
        else:
            assert_equal(len(again.replay.cuts), 0, label)
        if keep == LaneKeep.NOTHING:
            assert_equal(len(got), 4)
        if keep == LaneKeep.EVERYTHING:
            assert_equal(len(got), len(order))
    assert_true(cut_somewhere, "some keep tore or dropped a record with bytes after it")


def test_a_torn_page_record_before_a_synced_one_cannot_occur() raises:
    """Asserts that a record cannot be torn before a synced one: a group commit
    round syncs every lane file written since the round before, so a `page`
    record, in the `disk` record's own lane or in another lane, written before
    the round is durable once the `disk` record is answered, whatever a power
    loss then drops, keeps or tears. Catches a round that leaves a lane file
    out."""
    var keeps = _keeps()
    for k in range(len(keeps)):
        var label = String(keeps[k])
        var fs = MemLaneFs()
        var opened = open_lanes(fs.share(), config(2, UInt64(1) << 30))
        var lanes = opened.lanes.share()
        var other = begin_writer(lanes, put_header("other-lane", BehindLevel.PAGE))
        write_body(other, body_of(1, 3000))
        var written_keys = List[String]()
        var written_bodies = List[List[UInt8]]()
        written_keys.append("other-lane")
        written_bodies.append(body_of(1, 3000))
        var same = write_record(lanes, put_header("same-lane", BehindLevel.PAGE), body_of(2, 2000))
        written_keys.append("same-lane")
        written_bodies.append(body_of(2, 2000))
        var other_stored = other^.commit()
        assert_true(other_stored.at.file != same.at.file, label)
        var disk = write_record(lanes, put_header("disk", BehindLevel.DISK), body_of(3, 10))
        written_keys.append("disk")
        written_bodies.append(body_of(3, 10))
        assert_true(disk.at.file == other_stored.at.file, label)
        var again = reopen(fs.crash(LaneCrash.power(keeps[k])))
        var got = keys(again.replay)
        assert_equal(len(got), 3, label)
        assert_equal(got[0], "same-lane", label)
        assert_equal(got[1], "other-lane", label)
        assert_equal(got[2], "disk", label)
        assert_equal(len(again.replay.cuts), 0, label)
        _assert_bodies(again, written_keys, written_bodies)


def main() raises:
    test_a_kill_of_the_process_loses_no_page_or_disk_write()
    test_a_power_loss_keeps_every_disk_write_and_cuts_page_writes_after_the_last_sync()
    test_a_torn_page_record_before_a_synced_one_cannot_occur()
    print("test_lane_crash: PASS")
