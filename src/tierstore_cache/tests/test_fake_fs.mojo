# =============================================================================
# test_fake_fs.mojo: the crash-modelling file system the crash tests run on.
#
# Ports crates/tierstore-journal/tests/fake_fs.rs. MemFs holds the files of one
# entry twice: what the process sees (the page cache) and what the disk would
# keep. This file proves what a write makes visible and durable, what a data
# sync, a directory sync and a rename each make durable, what a process crash
# and a power loss (keeping nothing, everything or a seeded part) leave, that
# an injected failure hits the nth matching call once and has no effect, that
# calls after the crash point fail with no effect, and that the counts leave
# out failed calls.
#
# Catches: a fake that keeps unsynced bytes after a power loss that keeps
# nothing (the crash tests would then pass on a journal that skips a sync),
# that loses synced bytes, that makes a new name or a rename durable without a
# directory sync, that never tears a write, whose process crash loses the page
# cache, whose faults or crash point have an effect, or whose counts include
# failed calls.
# =============================================================================

from std.testing import assert_equal, assert_true, assert_false

from tierstore_cache import Crash, EntryFile, Keep, MemFs, Op


def _u(*values: Int) -> List[UInt8]:
    """The bytes of `values`."""
    var out = List[UInt8]()
    for i in range(len(values)):
        out.append(UInt8(values[i]))
    return out^


def _b(text: String) -> List[UInt8]:
    """The bytes of `text`."""
    var out = List[UInt8]()
    var span = text.as_bytes()
    for i in range(len(span)):
        out.append(span[i])
    return out^


def _zeros(n: Int) -> List[UInt8]:
    return List[UInt8](length=n, fill=UInt8(0))


def _filled(n: Int, byte: Int) -> List[UInt8]:
    return List[UInt8](length=n, fill=UInt8(byte))


def _assert_bytes(got: List[UInt8], want: List[UInt8], what: String) raises:
    assert_equal(len(got), len(want), String(what, ": length"))
    for i in range(len(want)):
        assert_equal(Int(got[i]), Int(want[i]), String(what, ": byte ", i))


def _same_bytes(a: List[UInt8], b: List[UInt8]) -> Bool:
    if len(a) != len(b):
        return False
    for i in range(len(a)):
        if a[i] != b[i]:
            return False
    return True


def _assert_some(got: Optional[List[UInt8]], want: List[UInt8], what: String) raises:
    assert_true(Bool(got), String(what, ": the file is missing"))
    _assert_bytes(got.value(), want, what)


def _assert_none(got: Optional[List[UInt8]], what: String) raises:
    assert_false(Bool(got), String(what, ": the file exists"))


def _any(file: EntryFile) -> Optional[EntryFile]:
    return Optional[EntryFile](file)


def _current(fs: MemFs, file: EntryFile, want: List[UInt8], what: String) raises:
    _assert_some(fs.current(file), want, String(what, " (current ", file, ")"))


def _durable(fs: MemFs, file: EntryFile, want: List[UInt8], what: String) raises:
    _assert_some(fs.durable(file), want, String(what, " (durable ", file, ")"))


comptime NO_ERROR = "no error"


def _write_error(mut fs: MemFs, file: EntryFile, offset: UInt64, text: String) -> String:
    try:
        fs.write_at(file, offset, _b(text))
    except e:
        return String(e)
    return String(NO_ERROR)


def _read_error(mut fs: MemFs, file: EntryFile) -> String:
    try:
        _ = fs.read(file)
    except e:
        return String(e)
    return String(NO_ERROR)


def _read_range_error(mut fs: MemFs, file: EntryFile, offset: UInt64, length: UInt64) -> String:
    try:
        _ = fs.read_range(file, offset, length)
    except e:
        return String(e)
    return String(NO_ERROR)


def _set_len_error(mut fs: MemFs, file: EntryFile, length: UInt64) -> String:
    try:
        fs.set_len(file, length)
    except e:
        return String(e)
    return String(NO_ERROR)


def _sync_data_error(mut fs: MemFs, file: EntryFile) -> String:
    try:
        fs.sync_data(file)
    except e:
        return String(e)
    return String(NO_ERROR)


def _punch_error(mut fs: MemFs, offset: UInt64, length: UInt64) -> String:
    try:
        fs.punch_data(offset, length)
    except e:
        return String(e)
    return String(NO_ERROR)


def _replace_error(mut fs: MemFs) -> String:
    try:
        fs.replace_snapshot()
    except e:
        return String(e)
    return String(NO_ERROR)


def _sync_dir_error(mut fs: MemFs) -> String:
    try:
        fs.sync_dir()
    except e:
        return String(e)
    return String(NO_ERROR)


def test_a_write_is_read_at_once_and_is_durable_only_after_its_sync_and_the_directorys() raises:
    """A write is read back at once, is not durable before its data sync and
    the directory sync, is durable after both, and a later write is not."""
    var fs = MemFs()
    _assert_none(fs.read(EntryFile.JOURNAL), "read of a file never written")
    fs.write_at(EntryFile.JOURNAL, 2, _b("ab"))
    _assert_some(fs.read(EntryFile.JOURNAL), _u(0, 0, 97, 98), "read after the write")
    _current(fs, EntryFile.JOURNAL, _u(0, 0, 97, 98), "after the write")
    _assert_none(fs.durable(EntryFile.JOURNAL), "the name is not durable yet")
    assert_false(fs.is_durable(EntryFile.JOURNAL, 0, 4), "unsynced bytes are not durable")
    fs.sync_data(EntryFile.JOURNAL)
    _assert_none(fs.durable(EntryFile.JOURNAL), "still no directory sync")
    fs.sync_dir()
    _durable(fs, EntryFile.JOURNAL, _u(0, 0, 97, 98), "after both syncs")
    assert_true(fs.is_durable(EntryFile.JOURNAL, 0, 4), "the synced bytes are durable")
    assert_true(
        fs.is_durable(EntryFile.JOURNAL, 2, 10), "bytes past the end read as zeros"
    )
    fs.write_at(EntryFile.JOURNAL, 0, _b("z"))
    assert_false(fs.is_durable(EntryFile.JOURNAL, 0, 1), "the new write is not durable")
    assert_true(fs.is_durable(EntryFile.JOURNAL, 1, 3), "the rest stays durable")
    assert_false(fs.is_durable(EntryFile.DATA, 0, 1), "a missing file is not durable")


def test_a_power_loss_keeps_what_was_synced_and_of_the_rest_what_keep_chooses() raises:
    """A power loss keeps the synced bytes and, of the rest, nothing, everything
    or a seeded part that is the same for the same seed, differs between seeds
    and sometimes keeps a torn prefix of one write."""
    var fs = MemFs()
    fs.write_at(EntryFile.DATA, 0, _filled(8, 1))
    fs.sync_data(EntryFile.DATA)
    fs.sync_dir()
    fs.write_at(EntryFile.DATA, 0, _filled(4, 2))
    fs.punch_data(6, 2)
    fs.set_len(EntryFile.DATA, 10)
    fs.write_at(EntryFile.JOURNAL, 0, _b("new"))

    var lost = fs.crash(Crash.power(Keep.NOTHING))
    _current(lost, EntryFile.DATA, _filled(8, 1), "keep nothing")
    _assert_none(lost.current(EntryFile.JOURNAL), "keep nothing: an unsynced name is lost")

    var everything = fs.crash(Crash.power(Keep.EVERYTHING))
    _current(everything, EntryFile.DATA, _u(2, 2, 2, 2, 1, 1, 0, 0, 0, 0), "keep everything")
    _current(everything, EntryFile.JOURNAL, _b("new"), "keep everything")
    # After the loss everything is durable: nothing more is lost.
    var again = everything.crash(Crash.power(Keep.NOTHING))
    _current(
        again,
        EntryFile.DATA,
        _u(2, 2, 2, 2, 1, 1, 0, 0, 0, 0),
        "a second loss after keep everything",
    )

    # Seeded choices differ by seed, are the same for the same seed, and tear
    # some writes.
    var outcomes = List[List[UInt8]]()
    var torn = False
    for seed in range(64):
        var a = fs.crash(Crash.power(Keep.seeded(UInt64(seed)))).current(EntryFile.DATA)
        var b = fs.crash(Crash.power(Keep.seeded(UInt64(seed)))).current(EntryFile.DATA)
        assert_true(Bool(a), String("seed ", seed, ": the data file is lost"))
        assert_true(Bool(b), String("seed ", seed, ": the data file is lost"))
        _assert_bytes(a.value(), b.value(), String("seed ", seed, " is not repeatable"))
        var bytes = a.value().copy()
        if len(bytes) >= 4:
            var has_new = False
            var has_old = False
            for i in range(4):
                if bytes[i] == 2:
                    has_new = True
                if bytes[i] == 1:
                    has_old = True
            if has_new and has_old:
                torn = True
        var seen = False
        for i in range(len(outcomes)):
            if _same_bytes(outcomes[i], bytes):
                seen = True
        if not seen:
            outcomes.append(bytes^)
    assert_true(len(outcomes) > 3, String("distinct seeded outcomes: ", len(outcomes)))
    assert_true(torn, "some seed keeps a torn prefix of the 4-byte write")


def test_a_rename_is_durable_only_after_the_directory_sync() raises:
    """A rename shows the new snapshot at once, is lost by a power loss that
    keeps nothing until the directory sync, and a rename with no temp fails."""
    var fs = MemFs()
    fs.write_at(EntryFile.SNAPSHOT, 0, _b("old"))
    fs.sync_data(EntryFile.SNAPSHOT)
    fs.sync_dir()
    fs.write_at(EntryFile.SNAPSHOT_TEMP, 0, _b("new"))
    fs.sync_data(EntryFile.SNAPSHOT_TEMP)
    fs.replace_snapshot()
    _current(fs, EntryFile.SNAPSHOT, _b("new"), "after the rename")
    _assert_none(fs.current(EntryFile.SNAPSHOT_TEMP), "the temp after the rename")
    # The bytes of both files are synced, but the name now points at another
    # file than the durable one: not durable until the directory sync.
    assert_false(
        fs.is_durable(EntryFile.SNAPSHOT, 0, 3), "a rename is not durable before the dir sync"
    )
    var lost = fs.crash(Crash.power(Keep.NOTHING))
    _current(lost, EntryFile.SNAPSHOT, _b("old"), "power loss keeping nothing before the dir sync")
    var kept = fs.crash(Crash.power(Keep.EVERYTHING))
    _current(kept, EntryFile.SNAPSHOT, _b("new"), "power loss keeping everything")
    _assert_none(kept.current(EntryFile.SNAPSHOT_TEMP), "the temp after keeping everything")
    fs.sync_dir()
    assert_true(
        fs.is_durable(EntryFile.SNAPSHOT, 0, 3), "a rename is durable after the dir sync"
    )
    _current(
        fs.crash(Crash.power(Keep.NOTHING)),
        EntryFile.SNAPSHOT,
        _b("new"),
        "power loss keeping nothing after the dir sync",
    )
    # No temp to rename.
    assert_equal(_replace_error(fs), "MemFs: snapshot temp: not found", "rename with no temp")


def test_a_process_crash_keeps_the_page_cache_and_what_it_does_not_make_durable() raises:
    """A process crash keeps the unsynced bytes, a power loss after it still
    loses them, and the restarted file system is separate from the dead one."""
    var fs = MemFs()
    fs.write_at(EntryFile.DATA, 0, _b("x"))
    var after = fs.crash(Crash.PROCESS)
    _current(after, EntryFile.DATA, _b("x"), "after the process crash")
    # A power loss after the process crash still loses the unsynced write.
    _assert_none(
        after.crash(Crash.power(Keep.NOTHING)).current(EntryFile.DATA),
        "power loss after a process crash",
    )
    # The restart's file system is separate from the dead process's.
    after.write_at(EntryFile.DATA, 0, _b("y"))
    _current(fs, EntryFile.DATA, _b("x"), "the dead process's file system")
    _current(after, EntryFile.DATA, _b("y"), "the restarted file system")


def test_a_share_is_the_same_file_system_and_a_crash_is_a_new_one() raises:
    """A share sees the writes of its handle and the crash text of each kind
    of loss is its name."""
    var fs = MemFs()
    var other = fs.share()
    fs.write_at(EntryFile.DATA, 0, _b("s"))
    _current(other, EntryFile.DATA, _b("s"), "the share sees the write")
    other.write_at(EntryFile.DATA, 1, _b("t"))
    _current(fs, EntryFile.DATA, _b("st"), "the original sees the share's write")
    assert_equal(String(Crash.PROCESS), "process", "process crash name")
    assert_equal(
        String(Crash.power(Keep.NOTHING)), "power loss (nothing)", "keep nothing name"
    )
    assert_equal(
        String(Crash.power(Keep.EVERYTHING)), "power loss (everything)", "keep everything name"
    )
    assert_equal(
        String(Crash.power(Keep.seeded(3))), "power loss (seed 3)", "seeded name"
    )
    assert_true(Crash.PROCESS.is_process(), "a process crash is a process crash")
    assert_false(Crash.power(Keep.NOTHING).is_process(), "a power loss is not")


def test_an_injected_failure_hits_the_nth_matching_call_once_and_has_no_effect() raises:
    """An injected failure hits the nth matching call once with the given
    kind, changes nothing, is left out of the counts, and every other
    operation can be made to fail."""
    var fs = MemFs()
    fs.fail(Op.WRITE_AT, _any(EntryFile.JOURNAL), 1, String("storage_full"))
    fs.write_at(EntryFile.DATA, 0, _b("d"))  # another file: not counted
    fs.write_at(EntryFile.JOURNAL, 0, _b("a"))
    assert_equal(
        _write_error(fs, EntryFile.JOURNAL, 0, "b"),
        "MemFs: injected write_at failure: storage_full",
        "the second journal write",
    )
    _current(fs, EntryFile.JOURNAL, _b("a"), "the failed write has no effect")
    fs.write_at(EntryFile.JOURNAL, 0, _b("c"))
    assert_equal(
        Int(fs.count(Op.WRITE_AT, _any(EntryFile.JOURNAL))),
        2,
        "the failed call is not counted",
    )
    assert_equal(Int(fs.count(Op.WRITE_AT, _any(EntryFile.DATA))), 1, "data writes counted")
    # A fault on any file.
    fs.fail(Op.READ, None, 0, String("interrupted"))
    assert_equal(
        _read_error(fs, EntryFile.SNAPSHOT),
        "MemFs: injected read failure: interrupted",
        "a read of any file",
    )
    _assert_bytes(fs.read_range(EntryFile.DATA, 0, 3), _u(100, 0, 0), "read_range past the end")
    assert_equal(
        _read_range_error(fs, EntryFile.SNAPSHOT, 0, 1),
        "MemFs: snapshot: not found",
        "read_range of a missing file",
    )
    fs.fail(Op.SET_LEN, None, 0, String("other"))
    fs.fail(Op.SYNC_DATA, None, 0, String("other"))
    fs.fail(Op.PUNCH_DATA, None, 0, String("other"))
    fs.fail(Op.REPLACE_SNAPSHOT, None, 0, String("other"))
    fs.fail(Op.SYNC_DIR, None, 0, String("other"))
    fs.write_at(EntryFile.SNAPSHOT_TEMP, 0, _b("t"))
    assert_equal(
        _set_len_error(fs, EntryFile.DATA, 9), "MemFs: injected set_len failure: other", "set_len"
    )
    assert_equal(
        _sync_data_error(fs, EntryFile.DATA),
        "MemFs: injected sync_data failure: other",
        "sync_data",
    )
    assert_equal(
        _punch_error(fs, 0, 1), "MemFs: injected punch_data failure: other", "punch_data"
    )
    assert_equal(
        _replace_error(fs),
        "MemFs: injected replace_snapshot failure: other",
        "replace_snapshot",
    )
    assert_equal(
        _sync_dir_error(fs), "MemFs: injected sync_dir failure: other", "sync_dir"
    )
    _current(fs, EntryFile.DATA, _b("d"), "the failed calls have no effect")
    _assert_none(fs.durable(EntryFile.DATA), "no failed sync made the data durable")


def test_after_the_crash_point_every_call_fails_with_no_effect() raises:
    """After the chosen number of mutations every call fails, the call that
    dies and the later ones with their own text, reads included, with no
    effect and no count, and the restarted file system is alive again."""
    var fs = MemFs()
    fs.die_after(2)
    fs.write_at(EntryFile.DATA, 0, _b("1"))
    _assert_some(fs.read(EntryFile.DATA), _b("1"), "reads are no crash point")
    fs.sync_data(EntryFile.DATA)
    assert_false(fs.dead(), "alive before the crash point is passed")
    assert_equal(
        _write_error(fs, EntryFile.DATA, 0, "2"),
        "MemFs: the process died here",
        "the call that dies",
    )
    assert_true(fs.dead(), "dead after the crash point")
    assert_equal(
        _read_error(fs, EntryFile.DATA),
        "MemFs: the process is dead",
        "a dead process reads nothing either",
    )
    assert_equal(_sync_dir_error(fs), "MemFs: the process is dead", "a dead process syncs nothing")
    assert_equal(Int(fs.mutations()), 2, "only the calls that took effect are counted")
    _current(fs, EntryFile.DATA, _b("1"), "the call that died has no effect")
    var restarted = fs.crash(Crash.PROCESS)
    assert_false(restarted.dead(), "the restart is alive")
    assert_equal(Int(restarted.mutations()), 0, "the restart's count is cleared")
    restarted.write_at(EntryFile.DATA, 0, _b("3"))
    _current(restarted, EntryFile.DATA, _b("3"), "the restart accepts writes")


def test_syncing_or_punching_a_missing_file_is_not_found() raises:
    """A sync of a missing file and a punch with no data file are not found,
    and a punch keeps the file's size, ignoring what lies past its end."""
    var fs = MemFs()
    assert_equal(
        _sync_data_error(fs, EntryFile.JOURNAL),
        "MemFs: journal: not found",
        "sync of a missing file",
    )
    assert_equal(_punch_error(fs, 0, 1), "MemFs: data: not found", "punch with no data file")
    fs.set_len(EntryFile.DATA, 4)
    fs.punch_data(2, 100)
    fs.punch_data(9, 1)
    _current(fs, EntryFile.DATA, _zeros(4), "a punch keeps the size")


def test_corruption_changes_the_durable_and_the_current_bytes_alike() raises:
    """A corruption flips the byte in the durable and the current copy, and
    one past the end or of a missing file does nothing."""
    var fs = MemFs()
    fs.write_at(EntryFile.DATA, 0, _filled(2, 0x0F))
    fs.sync_data(EntryFile.DATA)
    fs.sync_dir()
    fs.corrupt(EntryFile.DATA, 1, UInt8(0xFF))
    fs.corrupt(EntryFile.DATA, 5, UInt8(0xFF))  # past the end: nothing
    fs.corrupt(EntryFile.JOURNAL, 0, UInt8(0xFF))  # no such file: nothing
    _current(fs, EntryFile.DATA, _u(0x0F, 0xF0), "after the corruption")
    _durable(fs, EntryFile.DATA, _u(0x0F, 0xF0), "after the corruption")
    _assert_none(fs.current(EntryFile.JOURNAL), "a corruption makes no file")


def test_only_a_read_is_not_a_mutation() raises:
    """Every operation but a read is a mutation, the files have their
    suffixes in order, and the names list the existing files in that order."""
    assert_true(Op.WRITE_AT.mutates(), "write_at mutates")
    assert_true(Op.SET_LEN.mutates(), "set_len mutates")
    assert_true(Op.SYNC_DATA.mutates(), "sync_data mutates")
    assert_true(Op.PUNCH_DATA.mutates(), "punch_data mutates")
    assert_true(Op.REPLACE_SNAPSHOT.mutates(), "replace_snapshot mutates")
    assert_true(Op.SYNC_DIR.mutates(), "sync_dir mutates")
    assert_false(Op.READ.mutates(), "read does not mutate")
    assert_equal(EntryFile.DATA.suffix(), ".pack", "data suffix")
    assert_equal(EntryFile.JOURNAL.suffix(), ".jnl", "journal suffix")
    assert_equal(EntryFile.SNAPSHOT.suffix(), ".meta", "snapshot suffix")
    assert_equal(EntryFile.SNAPSHOT_TEMP.suffix(), ".meta.tmp", "snapshot temp suffix")
    var fs = MemFs()
    assert_equal(len(fs.names()), 0, "a new file system has no files")
    fs.write_at(EntryFile.SNAPSHOT, 0, _b("m"))
    fs.write_at(EntryFile.DATA, 0, _b("p"))
    var names = fs.names()
    assert_equal(len(names), 2, "two files")
    assert_true(names[0] == EntryFile.DATA, "the data file is first")
    assert_true(names[1] == EntryFile.SNAPSHOT, "the snapshot is second")


def test_a_torn_empty_write_keeps_nothing_and_breaks_nothing() raises:
    """An empty write torn by any seed leaves the file missing or empty."""
    var fs = MemFs()
    fs.write_at(EntryFile.JOURNAL, 0, List[UInt8]())
    for seed in range(16):
        var after = fs.crash(Crash.power(Keep.seeded(UInt64(seed))))
        var got = after.current(EntryFile.JOURNAL)
        if got:
            assert_equal(len(got.value()), 0, String("seed ", seed, ": the journal has bytes"))


def main() raises:
    test_a_write_is_read_at_once_and_is_durable_only_after_its_sync_and_the_directorys()
    test_a_power_loss_keeps_what_was_synced_and_of_the_rest_what_keep_chooses()
    test_a_rename_is_durable_only_after_the_directory_sync()
    test_a_process_crash_keeps_the_page_cache_and_what_it_does_not_make_durable()
    test_a_share_is_the_same_file_system_and_a_crash_is_a_new_one()
    test_an_injected_failure_hits_the_nth_matching_call_once_and_has_no_effect()
    test_after_the_crash_point_every_call_fails_with_no_effect()
    test_syncing_or_punching_a_missing_file_is_not_found()
    test_corruption_changes_the_durable_and_the_current_bytes_alike()
    test_only_a_read_is_not_a_mutation()
    test_a_torn_empty_write_keeps_nothing_and_breaks_nothing()
    print("test_fake_fs: PASS")
