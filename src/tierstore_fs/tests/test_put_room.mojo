# =============================================================================
# test_put_room.mojo: a staged write that finds its volume full, as the system
# says it (the Rust release's crates/tierstore/src/server/treefs/put/
# room_tests.rs and the write of store.rs): the store asks the cache for room
# once and writes again, and a volume still full is the write's `ENOSPC`.
#
# The full volume is Linux's full device, `/dev/full`, every write to which
# the system refuses with `ENOSPC`: a `FlakyStage` with `full_writes` makes
# that many writes there through the stage's own write. macOS has no such
# device, and skips the cases that write to it, saying so.
# =============================================================================

from std.collections import Optional
from std.sys.info import CompilationTarget
from std.testing import assert_equal, assert_false, assert_true

from libc.sys_error import SysError

from tierstore_fs.put_error import EDQUOT, EIO, ENOSPC, PutError
from tierstore_fs.put_stage import failed_write, stage_name
from tierstore_fs.put_store import DirUse
from tierstore_fs.put_testing import (
    START_MS,
    FlakyStage,
    PutRig,
    put_dir,
    read_text,
    write_refusal,
)

comptime DIR = "cas/b/1/n"
comptime _FULL_SKIP = "macOS has no /dev/full, the device whose writes the system refuses with ENOSPC"


def _refused(text: String) -> String:
    """The message of the refusal of a write of `text` to the full device."""
    var n = String(text.byte_length())
    return String(
        "the stage: /dev/full: write(2) returned -1 for a ",
        n,
        "-byte call with ",
        n,
        " of ",
        n,
        " bytes unwritten. The byte stream is TRUNCATED; refusing to report success over a partial write:",
        " ENOSPC (errno 28)",
    )


def test_a_write_that_finds_the_volume_full_makes_room_once_and_is_written_again() raises:
    """A write the system refuses with `ENOSPC` asks the cache once for the
    bytes kept free and its own, and the write made again lands: the staged
    file holds its bytes and its commit has their size. Catches: a full
    volume taken as any other failure of the stage (`EIO`, or the process
    stopped), so that a job's write fails for room the cache could have
    made."""
    var rig = PutRig("put-room-made")
    rig.settings.min_free_bytes = Optional(UInt64(1000))
    var files = FlakyStage(rig.stage)
    files.free = Optional(UInt64(5000))
    files.full_writes = 1
    var store = rig.open_with(files^, START_MS)
    var handle = store.create(put_dir(DIR), "a.part", START_MS)
    assert_false(Bool(write_refusal(store, handle, 0, "hello")))
    assert_equal(store._files.full_writes, 0)
    assert_equal(len(store._files.asked), 1)
    assert_equal(store._files.asked[0], 1005)
    assert_equal(read_text(String(rig.stage, "/", stage_name(0))), "hello")
    assert_equal(store.dir_use(put_dir(DIR)), DirUse(1, 5))
    _ = store.release(handle)
    var commit = store.rename(put_dir(DIR), "a.part", "a").value().copy()
    assert_equal(commit.size, 5)
    store.end(commit)


def test_a_volume_still_full_after_room_was_made_is_the_write_s_enospc() raises:
    """A write the system refuses with `ENOSPC` again after the cache was
    asked for room is refused with `ENOSPC` and the system's words, with one
    ask and no more writes: the bytes are given back and the file holds none
    of them. Catches: a full volume answered `EIO`, or a store that asks and
    writes again until the volume has room."""
    var rig = PutRig("put-room-still-full")
    var files = FlakyStage(rig.stage)
    files.full_writes = 3
    var store = rig.open_with(files^, START_MS)
    var handle = store.create(put_dir(DIR), "a.part", START_MS)
    var refused = write_refusal(store, handle, 0, "hello")
    assert_true(Bool(refused), "the write was not refused")
    assert_equal(refused.value().errno(), ENOSPC)
    assert_equal(String(refused.value()), _refused("hello"))
    assert_equal(store._files.full_writes, 1)
    assert_equal(len(store._files.asked), 1)
    assert_equal(store._files.asked[0], 5)
    assert_equal(store.dir_use(put_dir(DIR)), DirUse(1, 0))
    assert_equal(read_text(String(rig.stage, "/", stage_name(0))), "")
    store._files.full_writes = 0
    assert_false(Bool(write_refusal(store, handle, 0, "hello")))
    assert_equal(read_text(String(rig.stage, "/", stage_name(0))), "hello")


def test_a_full_quota_is_the_write_s_edquot_and_makes_no_room() raises:
    """A write refused with `EDQUOT` is answered `EDQUOT`, as the Rust store
    answers it, and asks the cache for no room: only a full volume does.
    Catches: a quota taken for a full volume, evicting the cache for a limit
    eviction does not lift."""
    var rig = PutRig("put-room-quota")
    var store = rig.open()
    var handle = store.create(put_dir(DIR), "a.part", START_MS)
    store._files.failing_writes.append(EDQUOT)
    var refused = write_refusal(store, handle, 0, "hello")
    assert_equal(refused.value().errno(), EDQUOT)
    assert_equal(len(store._files.asked), 0)


def test_a_failed_write_keeps_a_full_volume_or_quota_and_is_eio_otherwise() raises:
    """The refusal of a failed write is `ENOSPC` for the system's full volume
    and `EDQUOT` for its full quota (each platform's number), with the
    system's words, and `EIO` for any other errno. Catches: a full volume or
    quota answered `EIO`, or another failure answered with an errno the put
    directory does not give."""
    assert_equal(failed_write(SysError("w", 28)), PutError.io(ENOSPC, "w: ENOSPC (errno 28)"))
    comptime if CompilationTarget.is_linux():
        assert_equal(failed_write(SysError("w", 122)), PutError.io(EDQUOT, "w: EDQUOT (errno 122)"))
    else:
        assert_equal(failed_write(SysError("w", 69)), PutError.io(EDQUOT, "w: EDQUOT (errno 69)"))
    assert_equal(failed_write(SysError("w", 9)), PutError.io(EIO, "w: EBADF (errno 9)"))


def main() raises:
    test_a_full_quota_is_the_write_s_edquot_and_makes_no_room()
    test_a_failed_write_keeps_a_full_volume_or_quota_and_is_eio_otherwise()
    # The cases that write to /dev/full.
    comptime if CompilationTarget.is_linux():
        test_a_write_that_finds_the_volume_full_makes_room_once_and_is_written_again()
        test_a_volume_still_full_after_room_was_made_is_the_write_s_enospc()
    else:
        print(
            "SKIP test_a_write_that_finds_the_volume_full_makes_room_once_and_is_written_again: "
            + _FULL_SKIP
        )
        print("SKIP test_a_volume_still_full_after_room_was_made_is_the_write_s_enospc: " + _FULL_SKIP)
