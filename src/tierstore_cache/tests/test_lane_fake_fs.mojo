# =============================================================================
# test_lane_fake_fs.mojo: the crash-modelling file system the outbox's crash
# tests run on (`MemLaneFs`): what a process crash and a power loss keep,
# injected failures, the crash point and the counts, on files named by lane
# file numbers, and the `LaneFiles` calls over it.
#
# Ports the parts of crates/tierstore-journal/tests/fake_fs.rs that a file
# system of lane files needs (the tests on files of any name, and those whose
# calls do not name an entry's snapshot or data punch), and the `LaneFiles`
# impl of MemFs<LaneName> in crates/tierstore/src/server/outbox/testing.rs.
#
# Catches: a fake that keeps unsynced bytes after a power loss with
# `LaneKeep.NOTHING` (the crash tests would then pass on lanes that skip a
# sync), that loses synced bytes, that makes a new name durable without a
# directory sync, that never tears a write, whose process crash loses the page
# cache, whose faults or crash point have an effect, or whose counts include
# failed calls.
# =============================================================================

from std.testing import assert_equal, assert_true

from tierstore_cache.lane_fake_fs import LaneCrash, LaneFsOp, LaneKeep, MemLaneFs
from tierstore_cache.lane_files import LaneFiles, LaneIoError, LaneIoKind, LaneName
from tierstore_cache.lane_testing import lane_bytes_of, same_bytes

comptime J = LaneName(1)
comptime DATA = LaneName(2)
comptime SNAP = LaneName(3)
comptime TEMP = LaneName(4)


def _bytes(*values: Int) -> List[UInt8]:
    var out = List[UInt8]()
    for v in values:
        out.append(UInt8(v))
    return out^


def _write(mut fs: MemLaneFs, file: LaneName, offset: UInt64, text: String) raises:
    fs.write_file(file, offset, lane_bytes_of(text))


def _write_fails(mut fs: MemLaneFs, file: LaneName, offset: UInt64, text: String) -> Optional[LaneIoError]:
    try:
        fs.write_file(file, offset, lane_bytes_of(text))
    except e:
        return Optional[LaneIoError](e^)
    return None


def _sync_fails(mut fs: MemLaneFs, file: LaneName) -> Optional[LaneIoError]:
    try:
        fs.sync_file(file)
    except e:
        return Optional[LaneIoError](e^)
    return None


def _names_fail(mut fs: MemLaneFs) -> Optional[LaneIoError]:
    try:
        fs.sync_names()
    except e:
        return Optional[LaneIoError](e^)
    return None


def _resize_fails(mut fs: MemLaneFs, file: LaneName, length: UInt64) -> Optional[LaneIoError]:
    try:
        fs.resize_file(file, length)
    except e:
        return Optional[LaneIoError](e^)
    return None


def _read_fails(mut fs: MemLaneFs, file: LaneName, offset: UInt64, length: UInt64) -> Optional[LaneIoError]:
    try:
        _ = fs.read_range(file, offset, length)
    except e:
        return Optional[LaneIoError](e^)
    return None


def _is(found: Optional[List[UInt8]], want: List[UInt8]) -> Bool:
    """Whether `found` is a file with exactly the bytes `want`."""
    if not found:
        return False
    return same_bytes(found.value(), want)


def _names_are(got: List[LaneName], *want: Int) -> Bool:
    if len(got) != len(want):
        return False
    for i in range(len(want)):
        if got[i].value != UInt64(want[i]):
            return False
    return True


def test_a_write_is_read_at_once_and_is_durable_only_after_its_sync_and_the_directory_s() raises:
    """Asserts that a write is read at once, and durable only once the file is
    synced and the directory too (a missing file is never durable, bytes past
    the end read as zeros). Catches a fake whose names or bytes are durable
    without their sync."""
    var fs = MemLaneFs()
    assert_true(not fs.current(J), "no file yet")
    _write(fs, J, 2, "ab")
    var want = _bytes(0, 0, 97, 98)
    assert_true(_is(fs.current(J), want), "current")
    assert_true(same_bytes(fs.read_range(J, 0, 4), want), "a read sees it")
    assert_true(not fs.durable(J), "the name is not durable yet")
    assert_true(not fs.is_durable(J, 0, 4), "not durable")
    fs.sync_file(J)
    assert_true(not fs.durable(J), "still no directory sync")
    fs.sync_names()
    assert_true(_is(fs.durable(J), want), "durable")
    assert_true(fs.is_durable(J, 0, 4), "durable as read")
    assert_true(fs.is_durable(J, 2, 10), "bytes past the end read as zeros")
    _write(fs, J, 0, "z")
    assert_true(not fs.is_durable(J, 0, 1), "a changed byte")
    assert_true(fs.is_durable(J, 1, 3), "the rest")
    assert_true(not fs.is_durable(DATA, 0, 1), "a missing file is not durable")


def test_a_power_loss_keeps_what_was_synced_and_of_the_rest_what_keep_chooses() raises:
    """Asserts a power loss: with `NOTHING` only what was synced survives (an
    unsynced name is lost); with `EVERYTHING` every write; a loss after a loss
    loses no more; seeded choices are the same for the same seed, differ by
    seed, and tear some writes. Catches a fake that is not deterministic or
    never tears."""
    var fs = MemLaneFs()
    _write(fs, DATA, 0, "\x01\x01\x01\x01\x01\x01\x01\x01")
    fs.sync_file(DATA)
    fs.sync_names()
    _write(fs, DATA, 0, "\x02\x02\x02\x02")
    _write(fs, DATA, 6, "\x00\x00")
    fs.resize_file(DATA, 10)
    _write(fs, J, 0, "new")

    var none = fs.crash(LaneCrash.power(LaneKeep.NOTHING))
    assert_true(_is(none.current(DATA), _bytes(1, 1, 1, 1, 1, 1, 1, 1)), "only the synced bytes")
    assert_true(not none.current(J), "an unsynced name is lost")

    var all = fs.crash(LaneCrash.power(LaneKeep.EVERYTHING))
    assert_true(_is(all.current(DATA), _bytes(2, 2, 2, 2, 1, 1, 0, 0, 0, 0)), "every write")
    assert_true(_is(all.current(J), lane_bytes_of("new")), "the new file")
    # After the loss everything is durable: nothing more is lost.
    var again = all.crash(LaneCrash.power(LaneKeep.NOTHING))
    assert_true(_is(again.current(DATA), all.current(DATA).value()), "nothing more is lost")

    # Seeded choices differ by seed, are the same for the same seed, and tear
    # some writes.
    var outcomes = List[List[UInt8]]()
    var torn = False
    for seed in range(64):
        var a = fs.crash(LaneCrash.power(LaneKeep.seeded(UInt64(seed)))).current(DATA)
        var b = fs.crash(LaneCrash.power(LaneKeep.seeded(UInt64(seed)))).current(DATA)
        assert_true(same_bytes(a.value(), b.value()), String("seed ", seed))
        var got = a.take()
        var has2 = False
        var has1 = False
        if len(got) >= 4:
            for i in range(4):
                if got[i] == 2:
                    has2 = True
                if got[i] == 1:
                    has1 = True
        torn = torn or (has2 and has1)
        var seen = False
        for k in range(len(outcomes)):
            if same_bytes(outcomes[k], got):
                seen = True
        if not seen:
            outcomes.append(got^)
    assert_true(len(outcomes) > 3, String(len(outcomes), " outcomes"))
    assert_true(torn, "some seed keeps a torn prefix of the 4-byte write")


def test_a_process_crash_keeps_the_page_cache_and_what_it_does_not_make_durable() raises:
    """Asserts that a process crash keeps every write (the kernel did not die),
    that a power loss after it still loses what was not synced, and that the
    restart's file system is separate from the dead process's. Catches a
    process crash that loses the page cache."""
    var fs = MemLaneFs()
    _write(fs, DATA, 0, "x")
    var after = fs.crash(LaneCrash.PROCESS)
    assert_true(_is(after.current(DATA), lane_bytes_of("x")), "the page cache is kept")
    # A power loss after the process crash still loses the unsynced write.
    assert_true(not after.crash(LaneCrash.power(LaneKeep.NOTHING)).current(DATA), "not durable")
    # The restart's file system is separate from the dead process's.
    _write(after, DATA, 0, "y")
    assert_true(_is(fs.current(DATA), lane_bytes_of("x")), "separate")


def test_an_injected_failure_hits_the_nth_matching_call_once_and_has_no_effect() raises:
    """Asserts that a fault hits the nth next call of its operation on its file
    once, with its kind and `injected <Op> failure`, and has no effect; that a
    failed call is not counted; that a fault on any file hits the next call on
    any file; and that a read of a missing file is `NOT_FOUND`. Catches a fault
    that hits another call, twice or with an effect, or a count that includes
    a failed call."""
    var fs = MemLaneFs()
    fs.fail(LaneFsOp.WRITE_AT, J, 1, LaneIoKind.ALREADY_EXISTS)
    _write(fs, DATA, 0, "d")  # another file: not counted
    _write(fs, J, 0, "a")
    var failed = _write_fails(fs, J, 0, "b")
    assert_true(Bool(failed), "the second call fails")
    assert_true(failed.value().kind == LaneIoKind.ALREADY_EXISTS, "its kind")
    assert_equal(String(failed.value()), "injected WriteAt failure")
    assert_true(_is(fs.current(J), lane_bytes_of("a")), "no effect")
    _write(fs, J, 0, "c")
    assert_equal(fs.count(LaneFsOp.WRITE_AT, J), 2)  # the failed call is not counted
    assert_equal(fs.count(LaneFsOp.WRITE_AT, DATA), 1)
    # A fault on any file.
    fs.fail(LaneFsOp.READ, None, 0, LaneIoKind.OTHER)
    var read = _read_fails(fs, SNAP, 0, 1)
    assert_equal(String(read.value()), "injected Read failure")
    assert_true(same_bytes(fs.read_range(DATA, 0, 3), _bytes(100, 0, 0)), "the fault is spent")
    var missing = _read_fails(fs, SNAP, 0, 1)
    assert_true(missing.value().kind == LaneIoKind.NOT_FOUND, "a missing file")
    fs.fail(LaneFsOp.SET_LEN, None, 0, LaneIoKind.OTHER)
    fs.fail(LaneFsOp.SYNC_DATA, None, 0, LaneIoKind.OTHER)
    fs.fail(LaneFsOp.SYNC_DIR, None, 0, LaneIoKind.OTHER)
    _write(fs, TEMP, 0, "t")
    assert_equal(String(_resize_fails(fs, DATA, 9).value()), "injected SetLen failure")
    assert_equal(String(_sync_fails(fs, DATA).value()), "injected SyncData failure")
    assert_equal(String(_names_fail(fs).value()), "injected SyncDir failure")
    assert_true(_is(fs.current(DATA), lane_bytes_of("d")), "no effect")
    assert_true(not fs.durable(DATA), "nothing was synced")


def test_after_the_crash_point_every_call_fails_with_no_effect() raises:
    """Asserts that after the crash point every call fails with no effect (a
    dead process reads nothing either), that reads are no crash point, and that
    the restart is alive with its counts cleared. Catches a crash point that
    counts reads or lets a call through after it."""
    var fs = MemLaneFs()
    fs.die_after(2)
    _write(fs, DATA, 0, "1")
    assert_true(same_bytes(fs.read_range(DATA, 0, 1), lane_bytes_of("1")), "reads are no crash point")
    fs.sync_file(DATA)
    assert_true(not fs.dead(), "two calls took effect")
    var died = _write_fails(fs, DATA, 0, "2")
    assert_equal(String(died.value()), "the process died here")
    assert_true(fs.dead(), "dead")
    var read = _read_fails(fs, DATA, 0, 1)
    assert_equal(String(read.value()), "the process is dead")
    assert_true(Bool(_names_fail(fs)), "a dead process syncs nothing")
    assert_equal(fs.mutations(), 2)
    assert_true(_is(fs.current(DATA), lane_bytes_of("1")), "no effect")
    var restarted = fs.crash(LaneCrash.PROCESS)
    assert_true(not restarted.dead(), "alive again")
    assert_equal(restarted.mutations(), 0)
    _write(restarted, DATA, 0, "3")


def test_syncing_a_missing_file_is_not_found() raises:
    """Asserts that syncing a file that does not exist is `NOT_FOUND`, and
    that a resize makes it. Catches a sync of a missing file that succeeds."""
    var fs = MemLaneFs()
    var failed = _sync_fails(fs, J)
    assert_true(failed.value().kind == LaneIoKind.NOT_FOUND, "not found")
    fs.resize_file(DATA, 4)
    assert_true(_is(fs.current(DATA), _bytes(0, 0, 0, 0)), "a resize makes a file")


def test_corruption_changes_the_durable_and_the_current_bytes_alike() raises:
    """Asserts that corruption XORs a byte of the durable and the current bytes
    alike, and changes nothing for an offset past the end or a missing file.
    Catches a corruption that a power loss undoes."""
    var fs = MemLaneFs()
    fs.write_file(DATA, 0, _bytes(0x0F, 0x0F))
    fs.sync_file(DATA)
    fs.sync_names()
    fs.corrupt(DATA, 1, 0xFF)
    fs.corrupt(DATA, 5, 0xFF)  # past the end: nothing
    fs.corrupt(J, 0, 0xFF)  # no such file: nothing
    assert_true(_is(fs.current(DATA), _bytes(0x0F, 0xF0)), "current")
    assert_true(_is(fs.durable(DATA), _bytes(0x0F, 0xF0)), "durable")
    assert_true(not fs.current(J), "no file made")


def test_only_a_read_is_not_a_mutation() raises:
    """Asserts that every operation but a read mutates. Catches a read that is
    a crash point."""
    assert_true(LaneFsOp.WRITE_AT.mutates(), "write")
    assert_true(LaneFsOp.SET_LEN.mutates(), "set_len")
    assert_true(LaneFsOp.SYNC_DATA.mutates(), "sync_data")
    assert_true(LaneFsOp.SYNC_DIR.mutates(), "sync_dir")
    assert_true(not LaneFsOp.READ.mutates(), "read")
    assert_equal(String(LaneFsOp.READ), "Read")


def test_a_torn_empty_write_keeps_nothing_and_breaks_nothing() raises:
    """Asserts that a write of no bytes, torn by a power loss, keeps nothing and
    breaks nothing. Catches a torn prefix computed modulo zero."""
    var fs = MemLaneFs()
    fs.write_file(J, 0, List[UInt8]())
    for seed in range(16):
        var after = fs.crash(LaneCrash.power(LaneKeep.seeded(UInt64(seed))))
        var found = after.current(J)
        assert_true(not found or len(found.value()) == 0, String("seed ", seed))


def test_files_of_any_name_follow_the_rules_of_an_entrys_files() raises:
    """Asserts the rules on files named by number: names in order, a read past
    the end zero-filled, a name durable only after the directory's sync, a
    synced name of an empty file, counts by file, a sync of a missing file
    `NOT_FOUND`, a fault on one file, and what a power loss and a process crash
    each leave. Catches a fake whose names or counts follow another rule."""
    var fs = MemLaneFs()
    assert_true(_names_are(fs.names()), "none yet")
    fs.resize_file(LaneName(7), 0)
    fs.write_file(LaneName(3), 1, lane_bytes_of("ab"))
    assert_true(_names_are(fs.names(), 3, 7), "in order of name")
    assert_true(_is(fs.current(LaneName(3)), _bytes(0, 97, 98)), "current")
    assert_true(same_bytes(fs.read_range(LaneName(3), 1, 4), _bytes(97, 98, 0, 0)), "zeros past the end")
    fs.sync_file(LaneName(3))
    assert_true(not fs.durable(LaneName(3)), "the name waits for the directory")
    fs.sync_names()
    assert_true(_is(fs.durable(LaneName(3)), _bytes(0, 97, 98)), "durable")
    assert_true(_is(fs.durable(LaneName(7)), List[UInt8]()), "a synced name of an empty file")
    fs.write_file(LaneName(3), 3, lane_bytes_of("c"))
    fs.write_file(LaneName(9), 0, lane_bytes_of("new"))
    assert_equal(fs.count(LaneFsOp.WRITE_AT, LaneName(3)), 2)
    assert_equal(fs.count(LaneFsOp.SYNC_DIR, None), 1)
    var missing = _sync_fails(fs, LaneName(4))
    assert_true(missing.value().kind == LaneIoKind.NOT_FOUND, "no such file")
    fs.fail(LaneFsOp.SYNC_DATA, LaneName(3), 0, LaneIoKind.OTHER)
    assert_true(_sync_fails(fs, LaneName(3)).value().kind == LaneIoKind.OTHER, "the fault")
    var after = fs.crash(LaneCrash.power(LaneKeep.NOTHING))
    assert_true(_names_are(after.names(), 3, 7), "the unsynced name is gone")
    assert_true(_is(after.current(LaneName(3)), _bytes(0, 97, 98)), "the unsynced write is gone")
    var kept = fs.crash(LaneCrash.PROCESS)
    assert_true(_names_are(kept.names(), 3, 7, 9), "the process crash keeps the names")
    assert_true(_is(kept.current(LaneName(3)), _bytes(0, 97, 98, 99)), "and the writes")


def test_the_lane_files_calls_on_the_file_system_in_memory() raises:
    """Asserts the `LaneFiles` calls over a `MemLaneFs`: a lane file is made
    once (`ALREADY_EXISTS` after), listed in order with the floor file left
    out, read short only where it ends, its length `NOT_FOUND` when missing,
    removed by being cut to nothing; the floor is replaced whole, synced and
    named durably; `make_dir` changes nothing. Catches a listing that shows the
    floor as a lane file, a read past the end that is not short, or a floor
    that a power loss can lose or tear."""
    var fs = MemLaneFs()
    var files = fs.share()
    files.create(LaneName(2))
    var again = Optional[LaneIoError]()
    try:
        files.create(LaneName(2))
    except e:
        again = Optional[LaneIoError](e^)
    assert_true(again.value().kind == LaneIoKind.ALREADY_EXISTS, "a file is made once")
    files.create(LaneName(1))
    files.make_dir()
    files.sync_dir()
    assert_true(not files.read_floor(), "no floor yet")
    files.write_floor(lane_bytes_of("floor one"))
    files.write_floor(lane_bytes_of("two"))
    assert_true(_is(files.read_floor(), lane_bytes_of("two")), "replaced whole")
    var listed = files.list()
    assert_true(len(listed) == 2 and listed[0] == LaneName(1) and listed[1] == LaneName(2), "the floor is no lane file")
    files.write_at(LaneName(2), 3, lane_bytes_of("abc"))
    assert_equal(files.len(LaneName(2)), 6)
    assert_true(same_bytes(files.read_at(LaneName(2), 4, 10), lane_bytes_of("bc")), "short where the file ends")
    assert_equal(len(files.read_at(LaneName(2), 9, 1)), 0)
    var no_len = Optional[LaneIoError]()
    try:
        _ = files.len(LaneName(7))
    except e:
        no_len = Optional[LaneIoError](e^)
    assert_true(no_len.value().kind == LaneIoKind.NOT_FOUND, "a missing file has no length")
    files.sync_data(LaneName(2))
    files.remove(LaneName(2))
    assert_equal(files.len(LaneName(2)), 0)
    var lost = fs.crash(LaneCrash.power(LaneKeep.NOTHING))
    assert_true(_is(lost.current(LaneName(0)), lane_bytes_of("two")), "the floor was synced with its name")
    assert_true(_is(lost.current(LaneName(2)), lane_bytes_of("\x00\x00\x00abc")), "the removal was not synced")


def main() raises:
    test_a_write_is_read_at_once_and_is_durable_only_after_its_sync_and_the_directory_s()
    test_a_power_loss_keeps_what_was_synced_and_of_the_rest_what_keep_chooses()
    test_a_process_crash_keeps_the_page_cache_and_what_it_does_not_make_durable()
    test_an_injected_failure_hits_the_nth_matching_call_once_and_has_no_effect()
    test_after_the_crash_point_every_call_fails_with_no_effect()
    test_syncing_a_missing_file_is_not_found()
    test_corruption_changes_the_durable_and_the_current_bytes_alike()
    test_only_a_read_is_not_a_mutation()
    test_a_torn_empty_write_keeps_nothing_and_breaks_nothing()
    test_files_of_any_name_follow_the_rules_of_an_entrys_files()
    test_the_lane_files_calls_on_the_file_system_in_memory()
    print("test_lane_fake_fs: PASS")
