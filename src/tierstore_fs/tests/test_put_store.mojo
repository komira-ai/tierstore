# =============================================================================
# test_put_store.mojo: a job's creates, writes, renames and unlinks in the put
# directory, its quotas and its bounds (the Rust release's
# crates/tierstore/src/server/treefs/put/store_tests.rs,
# store_frontend_tests.rs, store_index_tests.rs and store_bounds_tests.rs).
# =============================================================================

from std.collections import Optional
from std.os import makedirs
from std.testing import assert_equal, assert_false, assert_true

from libc.owned_fd import OwnedFd
from libc.path_calls import lstat

from tierstore_fs.put_error import (
    EBADF,
    EBUSY,
    EDQUOT,
    EEXIST,
    EFBIG,
    EINVAL,
    EIO,
    ENAMETOOLONG,
    ENOENT,
    ENOSPC,
    EPERM,
    PutError,
)
from tierstore_fs.put_replay import Entry
from tierstore_fs.put_stage import StageDir, stage_name
from tierstore_fs.put_store import DirUse, Gauge
from tierstore_fs.put_testing import (
    START_MS,
    FlakyStage,
    PutRig,
    bytes_of,
    create_refusal,
    put_dir,
    read_text,
    rename_refusal,
    staged,
    unlink_refusal,
    write_refusal,
    write_text,
    written,
)
from tierstore_fs.put_upload import PutOutcome
from tierstore_trees.testing import scratch

comptime DIR = "cas/b/1/n"


def _errno(refusal: Optional[PutError]) raises -> Int32:
    assert_true(Bool(refusal), "the request was not refused")
    return refusal.value().errno()


def test_a_created_file_is_staged_under_a_number_of_20_digits() raises:
    """A create makes `<20 digits>.stage` in the stage, mode 0600, journals
    it, and the name is found as an empty staged file of its directory.
    Catches: a staged file named by its key (which a file system that folds
    case could merge with another) or readable by other users."""
    var rig = PutRig("put-store-create")
    var store = rig.open()
    var handle = store.create(put_dir(DIR), "a.part", START_MS)
    assert_equal(handle, 1)
    var id = store.find(put_dir(DIR), "a.part").value()
    assert_equal(id, 0)
    assert_equal(store.entry(id).value(), Entry(DIR, "a.part", START_MS, 0))
    var made = lstat(String(rig.stage, "/00000000000000000000.stage"))
    assert_true(Bool(made))
    assert_equal(made.value().mode & 0o777, 0o600)
    assert_equal(rig.journal(), '{"op":"create","id":0,"dir":"cas/b/1/n","name":"a.part","ms":1800000000000}\n')
    assert_equal(store.dir_use(put_dir(DIR)), DirUse(1, 0))
    var names = store.names_in(put_dir(DIR))
    assert_equal(len(names), 1)
    assert_equal(names[0], "a.part")


def test_a_create_is_refused_for_a_bad_name_a_final_name_or_a_name_held() raises:
    """A name with white space is `EINVAL`, a key past 1024 bytes
    `ENAMETOOLONG`, a final name `EPERM`, a name held `EEXIST`; nothing is
    staged for any. Catches: a job's file made under a name a put could not
    carry, or two files under one name."""
    var rig = PutRig("put-store-create-refused")
    var store = rig.open()
    _ = staged(store, DIR, "a.part", "x")
    var long = String()
    for _ in range(1020):
        long += "x"
    assert_equal(_errno(create_refusal(store, DIR, "a b.part")), EINVAL)
    assert_equal(_errno(create_refusal(store, DIR, String(long, ".part"))), ENAMETOOLONG)
    assert_equal(_errno(create_refusal(store, DIR, "a")), EPERM)
    assert_equal(String(create_refusal(store, DIR, "a").value()), "not permitted in the put directory: a new file's name ends in .part")
    assert_equal(_errno(create_refusal(store, DIR, "a.part")), EEXIST)
    assert_equal(len(rig.stage_files()), 2)


def test_a_directory_at_its_limit_of_files_refuses_a_create() raises:
    """A directory holding `max_dir_files` names refuses a create with
    `EDQUOT` naming files, and another directory does not. Catches: a limit
    counted across directories, or not at all."""
    var rig = PutRig("put-store-dir-files")
    rig.settings.max_dir_files = Optional(UInt64(2))
    var store = rig.open()
    _ = staged(store, DIR, "a.part", "1")
    _ = staged(store, DIR, "b.part", "2")
    var refused = create_refusal(store, DIR, "c.part")
    assert_equal(_errno(refused), EDQUOT)
    assert_equal(String(refused.value()), "the put directory is at its limit of files")
    assert_false(Bool(create_refusal(store, "cas/b/1/m", "c.part")))


def test_a_create_short_of_free_space_asks_the_cache_for_room_once() raises:
    """A create with less than `min_free_bytes` free asks the cache once for
    that room and is made when the room is there; when it is not, it is
    `ENOSPC` with the space after the ask. Catches: a create that fills the
    volume the cache needs, or one refused without asking the cache."""
    var rig = PutRig("put-store-room")
    rig.settings.min_free_bytes = Optional(UInt64(100))
    var files = FlakyStage(rig.stage)
    files.free = Optional(UInt64(40))
    files.freed_per_ask = 60
    var store = rig.open_with(files^, START_MS)
    assert_false(Bool(create_refusal(store, DIR, "a.part")))
    var short = FlakyStage(String(rig.root, "/stage2"))
    short.free = Optional(UInt64(40))
    short.freed_per_ask = 10
    var tight = rig.open_with(short^, START_MS)
    var refused = create_refusal(tight, DIR, "a.part")
    assert_equal(_errno(refused), ENOSPC)
    assert_equal(String(refused.value()), "the stage has 50 bytes free, under the 100 it keeps")


def test_a_create_at_the_staged_budget_is_refused_naming_the_budget() raises:
    """At its budget of staged files a create is `EDQUOT` with the budget,
    held and needed, counted as a refusal; the stage and the journal are
    unchanged; a commit frees a place. Catches: a stage that grows past the
    descriptors carved out for it."""
    var rig = PutRig("put-store-budget")
    rig.settings.staged_budget = 2
    var store = rig.open()
    _ = staged(store, "cas/b/1/a", "x.part", "1")
    _ = staged(store, "cas/b/1/b", "x.part", "2")
    var journal = rig.journal()
    var refused = create_refusal(store, "cas/b/1/c", "x.part")
    assert_equal(_errno(refused), EDQUOT)
    assert_equal(
        String(refused.value()),
        "the put directory is at its budget of staged_files: budget 2, held 2 (2 in use), needed 1: every item"
        " that holds it is in use",
    )
    assert_equal(rig.journal(), journal)
    assert_equal(store.staged_gauge(), Gauge(2, 2, 1))
    store.unlink(put_dir("cas/b/1/a"), "x.part")
    assert_false(Bool(create_refusal(store, "cas/b/1/c", "x.part")))


def test_a_failed_create_leaves_nothing_and_its_number_is_used_again() raises:
    """A create whose staged file cannot be made is refused with the stage's
    error, leaves no name, and the next create takes its number. Catches: a
    name shown with no file, or numbers that run ahead on each failure."""
    var rig = PutRig("put-store-create-fails")
    var files = FlakyStage(rig.stage)
    files.fail_make = True
    var store = rig.open_with(files^, START_MS)
    assert_equal(_errno(create_refusal(store, DIR, "a.part")), EIO)
    assert_false(Bool(store.find(put_dir(DIR), "a.part")))
    assert_equal(len(rig.stage_files()), 1)
    store._files.fail_make = False
    assert_false(Bool(create_refusal(store, DIR, "a.part")))
    assert_equal(store.find(put_dir(DIR), "a.part").value(), 0)


def test_writes_land_at_their_offsets_and_count_the_directory_bytes() raises:
    """Writes at offsets land in the staged file, a sparse write extends it
    with zeros, a write of no bytes is fine, and the directory counts the
    bytes. Catches: a write that appends where it was asked to land."""
    var rig = PutRig("put-store-writes")
    var store = rig.open()
    var handle = written(store, DIR, "a.part", "hello")
    _ = store.write(handle, 0, Span(bytes_of("J")))
    _ = store.write(handle, 7, Span(bytes_of("!")))
    _ = store.write(handle, 3, Span(List[UInt8]()))
    var id = store.find(put_dir(DIR), "a.part").value()
    assert_equal(store.entry(id).value().size, 8)
    assert_equal(store.dir_use(put_dir(DIR)), DirUse(1, 8))
    var text = read_text(String(rig.stage, "/", stage_name(id)))
    assert_equal(text.byte_length(), 8)
    assert_true(text.startswith("Jello"))


def test_a_write_is_refused_past_its_limits_or_with_no_handle() raises:
    """A write of a handle not open is `EBADF`; one past `max_object_bytes`
    is `EFBIG`; one past `max_dir_bytes` `EDQUOT` naming bytes; one whose
    end overflows `EFBIG`; none of them counts bytes. Catches: a limit that
    lets the bytes in and refuses the commit only, or a count that drifts."""
    var rig = PutRig("put-store-write-limits")
    rig.settings.max_object_bytes = Optional(UInt64(10))
    rig.settings.max_dir_bytes = Optional(UInt64(12))
    var store = rig.open()
    var handle = written(store, DIR, "a.part", "12345678")
    var other = written(store, DIR, "b.part", "1234")
    assert_equal(_errno(write_refusal(store, 99, 0, "x")), EBADF)
    assert_equal(_errno(write_refusal(store, handle, 10, "x")), EFBIG)
    var refused = write_refusal(store, other, 4, "x")
    assert_equal(_errno(refused), EDQUOT)
    assert_equal(String(refused.value()), "the put directory is at its limit of bytes")
    assert_equal(_errno(write_refusal(store, handle, UInt64.MAX, "x")), EFBIG)
    assert_equal(store.dir_use(put_dir(DIR)), DirUse(2, 12))
    # A write within what the file holds is not counted again.
    assert_false(Bool(write_refusal(store, other, 0, "abcd")))


def test_a_write_that_finds_the_volume_full_asks_for_room_and_is_made_again() raises:
    """A write the volume refuses with `ENOSPC` asks the cache for the bytes
    kept free and its own, and is written once more; a second refusal is
    the write's error, the bytes given back and the hash unknown. Catches: a
    job's write failed for room the cache could have made."""
    var rig = PutRig("put-store-write-room")
    rig.settings.min_free_bytes = Optional(UInt64(1000))
    var files = FlakyStage(rig.stage)
    files.free = Optional(UInt64(5000))
    var store = rig.open_with(files^, START_MS)
    var handle = store.create(put_dir(DIR), "a.part", START_MS)
    store._files.failing_writes.append(ENOSPC)
    assert_false(Bool(write_refusal(store, handle, 0, "hello")))
    assert_equal(len(store._files.asked), 1)
    assert_equal(store._files.asked[0], 1005)
    store._files.failing_writes.append(ENOSPC)
    store._files.failing_writes.append(ENOSPC)
    assert_equal(_errno(write_refusal(store, handle, 5, "more")), ENOSPC)
    store._files.failing_writes.append(EIO)
    assert_equal(_errno(write_refusal(store, handle, 5, "more")), EIO)
    var id = store.find(put_dir(DIR), "a.part").value()
    assert_equal(store.entry(id).value().size, 5)
    assert_equal(store.dir_use(put_dir(DIR)), DirUse(1, 5))
    _ = store.release(handle)
    var commit = store.rename(put_dir(DIR), "a.part", "a").value().copy()
    assert_equal(commit.size, 5)
    store.end(commit)


def test_a_part_rename_changes_the_name_and_journals_it() raises:
    """A rename to another `.part` name moves the name, keeps the file's
    handles and bytes, and is journaled; a rename to itself changes
    nothing; a rename from a final name is `EPERM`, of no name `ENOENT`, to
    a name held `EEXIST`. Catches: a rename that leaves both names, or one
    lost at a restart."""
    var rig = PutRig("put-store-rename")
    var store = rig.open()
    var handle = written(store, DIR, "a.part", "abc")
    _ = staged(store, DIR, "c.part", "c")
    assert_false(Bool(store.rename(put_dir(DIR), "a.part", "b.part")))
    assert_false(Bool(store.find(put_dir(DIR), "a.part")))
    assert_equal(store.find(put_dir(DIR), "b.part").value(), 0)
    assert_false(Bool(write_refusal(store, handle, 3, "d")))
    assert_false(Bool(store.rename(put_dir(DIR), "b.part", "b.part")))
    assert_equal(_errno(rename_refusal(store, DIR, "b", "x.part")), EPERM)
    assert_equal(_errno(rename_refusal(store, DIR, "z.part", "x.part")), ENOENT)
    assert_equal(_errno(rename_refusal(store, DIR, "b.part", "c.part")), EEXIST)
    assert_true(rig.journal().endswith('{"op":"rename","id":0,"name":"b.part"}\n'))


def test_an_unlink_aborts_a_staged_file_and_ends_its_handles() raises:
    """An unlink of a `.part` name removes the name, the staged file and
    every handle of it, and is journaled; a final name is `EPERM`, no name
    `ENOENT`; a name whose file is already gone is still removed. Catches:
    an abort that leaves the bytes on the stage, or a handle that writes to
    a removed file."""
    var rig = PutRig("put-store-unlink")
    var store = rig.open()
    var handle = written(store, DIR, "a.part", "abc")
    var second = store.adopt(0)
    store.unlink(put_dir(DIR), "a.part")
    assert_false(Bool(store.find(put_dir(DIR), "a.part")))
    assert_equal(len(rig.stage_files()), 1)
    assert_equal(_errno(write_refusal(store, handle, 0, "x")), EBADF)
    assert_equal(_errno(write_refusal(store, second, 0, "x")), EBADF)
    assert_true(rig.journal().endswith('{"op":"remove","id":0}\n'))
    assert_equal(_errno(unlink_refusal(store, DIR, "a")), EPERM)
    assert_equal(_errno(unlink_refusal(store, DIR, "a.part")), ENOENT)
    _ = staged(store, DIR, "b.part", "b")
    var id = store.find(put_dir(DIR), "b.part").value()
    _ = store._files.remove(id)
    assert_false(Bool(unlink_refusal(store, DIR, "b.part")))
    assert_false(store.holds(DIR))
    assert_equal(store.dirs_emptied(), 2)


def test_handles_are_released_and_taken_over_for_a_staged_file_alone() raises:
    """A release gives the file of its handle and a second release none; a
    handle is taken over only for a staged file (`EBADF` for a committed
    name or no file); the handles of a file are told least first. Catches:
    a handle handed over to a name with no bytes behind it."""
    var rig = PutRig("put-store-handles")
    var store = rig.open()
    var handle = written(store, DIR, "a.part", "abc")
    var second = store.adopt(0)
    var handles = store.handles_of(0)
    assert_equal(len(handles), 2)
    assert_equal(handles[0], handle)
    assert_equal(handles[1], second)
    assert_equal(store.release(handle).value(), 0)
    assert_false(Bool(store.release(handle)))
    assert_equal(store.release(second).value(), 0)
    assert_equal(len(store.handles_of(0)), 0)
    var commit = store.rename(put_dir(DIR), "a.part", "a").value().copy()
    store.finish(commit, PutOutcome.CREATED, START_MS)
    var refused = False
    try:
        _ = store.adopt(0)
    except e:
        refused = e.errno() == EBADF
    assert_true(refused)


def test_the_directories_that_hold_names_are_told() raises:
    """The directories that hold a name are told in byte order, a directory
    holds what is directly in it, and holds under it what a directory below
    holds. Catches: a directory of the put directory removed while a job's
    file is in one under it."""
    var rig = PutRig("put-store-dirs")
    var store = rig.open()
    _ = staged(store, "cas/b/1/n/sub", "a.part", "1")
    _ = staged(store, "cas/b/1/m", "a.part", "2")
    var dirs = store.dirs()
    assert_equal(len(dirs), 2)
    assert_equal(dirs[0], "cas/b/1/m")
    assert_equal(dirs[1], "cas/b/1/n/sub")
    assert_true(store.holds("cas/b/1/m"))
    assert_false(store.holds("cas/b/1/n"))
    assert_true(store.holds_under("cas/b/1/n"))
    assert_true(store.holds_under("cas/b/1/m"))
    assert_false(store.holds_under("cas/b/1/x"))
    assert_false(store.holds_under("cas/b/1/n/s"))


def test_the_stage_of_the_system_says_its_free_bytes_and_refuses_what_is_not_its_file() raises:
    """With `min_free_bytes` the free bytes are the volume's; a staged file
    replaced by a directory is refused at its write and its commit's hash,
    naming it; a create over a file already at its number is refused with
    the system's errno and its number is used again. Catches: a write
    through something put in the place of a staged file, or a create that
    takes over a file it did not make."""
    var rig = PutRig("put-store-stage-dir")
    rig.settings.min_free_bytes = Optional(UInt64(1))
    var store = rig.open()
    var handle = store.create(put_dir(DIR), "a.part", START_MS)
    var path = String(rig.stage, "/", stage_name(0))
    _ = store._files.remove(0)
    makedirs(path, exist_ok=True)
    var refused = write_refusal(store, handle, 0, "x")
    assert_equal(String(refused.value()), String("the stage: ", path, ": not a regular file"))
    _ = store.release(handle)
    assert_equal(_errno(rename_refusal(store, DIR, "a.part", "a")), EIO)
    write_text(String(rig.stage, "/", stage_name(1)), "foreign")
    assert_equal(_errno(create_refusal(store, DIR, "b.part")), EEXIST)
    assert_equal(read_text(String(rig.stage, "/", stage_name(1))), "foreign")
    assert_false(Bool(store.find(put_dir(DIR), "b.part")))
    assert_equal(store._files.free_bytes() > 0, True)


def _stage_refusal_of_write(mut stage: StageDir) -> Optional[PutError]:
    """What a write to the staged file 0 of `stage` is refused with."""
    var bytes = bytes_of("x")
    try:
        stage.write_at(0, 0, Span(bytes))
    except e:
        return Optional[PutError](e^)
    return None


def _stage_refusal_of_free_bytes(mut stage: StageDir) -> Optional[PutError]:
    """What the free bytes of `stage` are refused with."""
    try:
        _ = stage.free_bytes()
    except e:
        return Optional[PutError](e^)
    return None


def test_a_stage_that_the_system_cannot_look_in_is_refused_as_an_io_error() raises:
    """A stage whose directory lies below a file cannot be looked in: a write
    and the volume's free bytes are each refused as an I/O error, `EIO`, and a
    stage directory that is not there has no volume to ask. Catches: a failure
    of the system taken for a staged file that is gone, or a refusal that
    carries no errno."""
    var root = scratch("put-stage-system")
    write_text(String(root, "/f"), "a file")
    var below = StageDir(String(root, "/f/stage"))
    assert_equal(_errno(_stage_refusal_of_write(below)), EIO)
    assert_equal(_errno(_stage_refusal_of_free_bytes(below)), EIO)
    var missing = StageDir(String(root, "/missing"))
    assert_equal(_errno(_stage_refusal_of_free_bytes(missing)), EIO)
    assert_equal(missing.directory(), String(root, "/missing"))


def test_a_journal_that_cannot_be_written_refuses_a_create_and_a_rename_but_not_an_unlink() raises:
    """With the journal's file gone from under the store, a create is refused
    `EIO` saying the put journal, and leaves no staged file and no name; a
    rename of a `.part` name is refused `EIO` and the name stays; an unlink
    still takes the staged file away (the change stands, the failure is
    said). Catches: a create that keeps a file the journal does not know, a
    rename that changes a name the journal never heard of, or an unlink that
    waits on a journal that cannot be written."""
    var rig = PutRig("put-store-journal-gone")
    var store = rig.open()
    var handle = store.create(put_dir(DIR), "a.part", START_MS)
    _ = store.release(handle)
    var before = rig.stage_files()
    store._journal._fd = OwnedFd(Int32(-1))
    var created = create_refusal(store, DIR, "b.part")
    assert_equal(_errno(created), EIO)
    assert_true(created.value().why.startswith("the put journal: "), created.value().why)
    assert_false(Bool(store.find(put_dir(DIR), "b.part")))
    assert_equal(len(rig.stage_files()), len(before))
    var renamed = rename_refusal(store, DIR, "a.part", "c.part")
    assert_equal(_errno(renamed), EIO)
    assert_true(Bool(store.find(put_dir(DIR), "a.part")))
    assert_false(Bool(store.find(put_dir(DIR), "c.part")))
    store.unlink(put_dir(DIR), "a.part")
    assert_false(Bool(store.find(put_dir(DIR), "a.part")))
    assert_equal(len(rig.stage_files()), len(before) - 1)


def main() raises:
    test_a_created_file_is_staged_under_a_number_of_20_digits()
    test_a_create_is_refused_for_a_bad_name_a_final_name_or_a_name_held()
    test_a_directory_at_its_limit_of_files_refuses_a_create()
    test_a_create_short_of_free_space_asks_the_cache_for_room_once()
    test_a_create_at_the_staged_budget_is_refused_naming_the_budget()
    test_a_failed_create_leaves_nothing_and_its_number_is_used_again()
    test_writes_land_at_their_offsets_and_count_the_directory_bytes()
    test_a_write_is_refused_past_its_limits_or_with_no_handle()
    test_a_write_that_finds_the_volume_full_asks_for_room_and_is_made_again()
    test_a_part_rename_changes_the_name_and_journals_it()
    test_an_unlink_aborts_a_staged_file_and_ends_its_handles()
    test_handles_are_released_and_taken_over_for_a_staged_file_alone()
    test_the_directories_that_hold_names_are_told()
    test_the_stage_of_the_system_says_its_free_bytes_and_refuses_what_is_not_its_file()
    test_a_stage_that_the_system_cannot_look_in_is_refused_as_an_io_error()
    test_a_journal_that_cannot_be_written_refuses_a_create_and_a_rename_but_not_an_unlink()
