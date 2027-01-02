# =============================================================================
# test_put_cache_room.mojo: a staged write that finds the volume full has the
# cache on the stage's volume evict for it, over a real cache directory
# (tierstore_cache's entries and evictor) beside the stage.
#
# It follows the Rust release's put store and cache (crates/tierstore/src/
# server/treefs/put/store.rs, `write`: on a full volume the room is asked for
# `min_free_bytes` and the write's length, and the write made once more, a
# second failure the write's error; crates/tierstore/src/server/local_cache/
# evict.rs, `make_room`: the cache evicts its least recently used entries
# until the bytes are free, and what may not go stays; local_cache/large/
# stack.rs, `attach`: the room is shared only when both are on one file
# system).
#
# The full volume is Linux's full device, `/dev/full`, every write to which
# the system refuses with `ENOSPC` (a `FlakyStage` with `full_writes` makes
# that many writes there through the stage's own write), and the free bytes
# of the volume are the ones the `FlakyStage` says, grown by what the cache
# freed. macOS has no such device, and skips the cases that write to it,
# saying so.
# =============================================================================

from std.collections import Optional
from std.memory import ArcPointer
from std.os import makedirs
from std.sys.info import CompilationTarget
from std.testing import assert_equal, assert_false, assert_true

from libc.path_calls import lstat

from tierstore_cache import CacheRoom, EntryStore, HolderId, PackId, PackRoot
from tierstore_cache.evictor import EvictConfig, Evictor, GRACE_MS
from tierstore_cache.evictor_lock import EvictorLock
from tierstore_cache.open_entries import OpenEntries
from tierstore_cache.pack_entry import PackEntry

from tierstore_fs.put_error import EIO, ENOSPC, PutError
from tierstore_fs.put_stage import StageDir, share_room, stage_name
from tierstore_fs.put_testing import (
    FULL_DEVICE,
    START_MS,
    FlakyStage,
    PutRig,
    put_dir,
    read_text,
    write_refusal,
)

comptime DIR = "cas/b/1/n"
comptime MIB = UInt64(1 << 20)
comptime _FULL_SKIP = "macOS has no /dev/full, the device whose writes the system refuses with ENOSPC"


struct _Cache(Movable):
    """The cache directory of a rig: its entries and the room its evictor
    makes, whose grace window has passed."""

    var store: EntryStore
    var entries: ArcPointer[OpenEntries]
    var room: CacheRoom

    def __init__(out self, dir: String, made_ms: UInt64 = 0, grace_ms: UInt64 = 0) raises:
        """The cache of `dir`, its evictor made at `made_ms` with a grace of
        `grace_ms` (by default passed at once)."""
        self.store = EntryStore(dir)
        var entries = ArcPointer[OpenEntries](OpenEntries())
        var evictor = Evictor(EvictorLock.acquire(dir), EvictConfig(budget_bytes=0, grace_ms=grace_ms), made_ms)
        self.room = CacheRoom(dir, entries, ArcPointer[Evictor](evictor^))
        self.entries = entries^

    def add(mut self, key: String, cells: Int, last_use: UInt64) raises -> ArcPointer[PackEntry]:
        """An entry of `key` with `cells` claimed cells, last used at
        `last_use`."""
        var pack = PackId(String(key), PackRoot.digest(List[UInt8](length=32, fill=UInt8(5))))
        var entry = self.entries[].add(self.store.open(pack, UInt64(cells) * MIB))
        for c in range(cells):
            assert_true(entry[].claim(UInt32(c)))
        entry[].touch(last_use)
        return entry^


def _has_files(entry: ArcPointer[PackEntry]) raises -> Bool:
    return Bool(lstat(entry[].paths.data()))


def _stage(rig: PutRig, cache: _Cache) -> FlakyStage:
    """The rig's stage with the cache's room, shared as the start shares it
    (`share_room`: the stage, not made yet, is on the cache's volume)."""
    return FlakyStage(rig.stage, share_room(rig.stage, cache.room.copy()))


def _suffix(asked: UInt64, freed: UInt64) -> String:
    """The end of the refusal of a write whose volume stayed full."""
    return String("; the cache on the volume was asked for ", asked, " bytes free and freed ", freed)


def test_a_full_volume_has_the_cache_evict_its_least_recently_used_unheld_entries_and_the_write_lands() raises:
    """With 1.5 MiB kept free and no byte free, a write the system refuses
    with `ENOSPC` asks once for 1.5 MiB and its 5 bytes: the cache removes
    its two entries used longest ago (2 MiB, the least whole entries that
    have the bytes) with their files, keeps the newest, and the write made
    again lands with its bytes. As the Rust store's `write` and the cache's
    `make_room`. Catches room that asks the cache for nothing, evicts the
    newest first, or evicts more than the bytes asked."""
    var rig = PutRig("cache-room-lru")
    var least = MIB + MIB // 2
    rig.settings.min_free_bytes = Optional(least)
    var cache = _Cache(rig.cache)
    var new = cache.add("new", 1, 30_000)
    var old = cache.add("old", 1, 10_000)
    var mid = cache.add("mid", 1, 20_000)
    var files = _stage(rig, cache)
    files.free = Optional(least)
    var store = rig.open_with(files^, START_MS)
    var handle = store.create(put_dir(DIR), "a.part", START_MS)
    assert_equal(len(store._files.asked), 0)
    store._files.free = Optional(UInt64(0))
    store._files.full_writes = 1
    assert_false(Bool(write_refusal(store, handle, 0, "hello")))
    assert_equal(len(store._files.asked), 1)
    assert_equal(store._files.asked[0], least + 5)
    assert_false(_has_files(old) or _has_files(mid))
    assert_true(_has_files(new))
    assert_equal(len(cache.entries[]), 1)
    assert_equal(store._files.free.value(), 2 * MIB)
    assert_equal(read_text(String(rig.stage, "/", stage_name(0))), "hello")


def test_a_held_entry_is_never_evicted_for_a_full_volume() raises:
    """The two entries used longest ago are held, one by an open tree and
    one by a fill: the room for a write on a full volume removes the newest
    entry, the only unheld one, and the held ones keep their files. As the
    Rust cache's room, which takes no pinned or written entry. Catches room
    that removes an entry a tree or a fill is reading."""
    var rig = PutRig("cache-room-held")
    var cache = _Cache(rig.cache)
    var tree = cache.add("tree", 1, 10_000)
    var fill = cache.add("fill", 1, 20_000)
    var free = cache.add("free", 1, 30_000)
    tree[].hold(HolderId(1))
    fill[].hold(HolderId(2))
    var files = _stage(rig, cache)
    files.free = Optional(UInt64(0))
    files.full_writes = 1
    var store = rig.open_with(files^, START_MS)
    var handle = store.create(put_dir(DIR), "a.part", START_MS)
    assert_false(Bool(write_refusal(store, handle, 0, "hello")))
    assert_false(_has_files(free))
    assert_true(_has_files(tree) and _has_files(fill))
    assert_equal(len(cache.entries[]), 2)
    assert_equal(read_text(String(rig.stage, "/", stage_name(0))), "hello")


def test_a_cache_that_cannot_free_enough_refuses_the_write_enospc_with_the_numbers_once() raises:
    """With 2 MiB kept free, no byte free and only one unheld entry of
    1 MiB, the room frees that entry and no held one, the volume is still
    full, and the write is refused `ENOSPC` with the bytes asked (2 MiB and
    5) and freed (1 MiB): one ask and two writes, no more, and the file holds
    none of the bytes. As the Rust store's `write`, whose second failure is
    the write's error. Catches a store that asks and writes until the volume
    has room, a refusal that is not `ENOSPC`, or one that hides the numbers."""
    var rig = PutRig("cache-room-short")
    var least = 2 * MIB
    rig.settings.min_free_bytes = Optional(least)
    var cache = _Cache(rig.cache)
    var held = cache.add("held", 1, 10_000)
    var spare = cache.add("spare", 1, 20_000)
    held[].hold(HolderId(3))
    var files = _stage(rig, cache)
    files.free = Optional(least)
    var store = rig.open_with(files^, START_MS)
    var handle = store.create(put_dir(DIR), "a.part", START_MS)
    store._files.free = Optional(UInt64(0))
    store._files.full_writes = 3
    var refused = write_refusal(store, handle, 0, "hello")
    assert_true(Bool(refused), "the write was not refused")
    assert_equal(refused.value().errno(), ENOSPC)
    var text = String(refused.value())
    assert_true(text.startswith("the stage: "), text)
    assert_true(text.endswith(_suffix(least + 5, MIB)), text)
    assert_equal(len(store._files.asked), 1)
    assert_equal(store._files.full_writes, 1)
    assert_false(_has_files(spare))
    assert_true(_has_files(held))
    assert_equal(read_text(String(rig.stage, "/", stage_name(0))), "")


def test_a_stage_on_another_volume_than_the_cache_has_no_room_from_it() raises:
    """The stage and the cache on one volume share the room (the stage not
    made yet counts as the directory above it); a stage on another volume
    (under `/dev`, the full device's, never made) has none, and a path whose
    volume cannot be read has none: a full volume there asks no eviction.
    As the Rust service, which shares the room only on one file system.
    Catches a room that evicts the cache for a volume it frees no byte of."""
    var rig = PutRig("cache-room-volumes")
    var cache = _Cache(rig.cache)
    var entry = cache.add("k", 1, 1)
    assert_true(Bool(share_room(rig.stage, cache.room.copy())))
    assert_false(Bool(share_room("no-such-relative-dir/stage", cache.room.copy())))
    var lost = CacheRoom("no-such-relative-dir/cache", cache.entries, cache.room._evictor)
    assert_false(Bool(share_room(rig.stage, lost^)))
    var other = String(FULL_DEVICE, "-tierstore-stage")
    var dev = lstat("/dev")
    var here = lstat(rig.root)
    if not dev or dev.value().device == here.value().device:
        print("SKIP test_a_stage_on_another_volume_than_the_cache_has_no_room_from_it: /dev is not its own volume here")
        return
    assert_false(Bool(share_room(other, cache.room.copy())))
    var stage = StageDir(rig.stage, share_room(other, cache.room.copy()))
    assert_equal(stage.make_room_at(MIB, 0), UInt64(0))
    assert_true(_has_files(entry))
    assert_equal(len(cache.entries[]), 1)


def test_a_volume_with_the_bytes_free_asks_the_cache_for_none() raises:
    """A volume with exactly the bytes asked free asks the cache for none;
    one byte short, the cache removes its least recently used entry; a stage
    whose volume does not say its free bytes (its directory is not there)
    asks for none. As the Rust cache's room, which evicts only while the
    file system has less than the bytes free, and asks nothing of one that
    does not say. Catches room asked of a volume that has it, or an ask
    made on a free count that was never read."""
    var rig = PutRig("cache-room-free")
    var cache = _Cache(rig.cache)
    var old = cache.add("old", 1, 1)
    var new = cache.add("new", 1, 2)
    makedirs(rig.stage, exist_ok=True)
    var stage = StageDir(rig.stage, share_room(rig.stage, cache.room.copy()))
    assert_equal(stage.make_room_at(100, 100), UInt64(0))
    assert_true(_has_files(old))
    assert_equal(stage.make_room(5), UInt64(0))
    assert_true(_has_files(old))
    assert_equal(stage.make_room_at(100, 99), MIB)
    assert_false(_has_files(old))
    assert_true(_has_files(new))
    var nowhere = StageDir(String(rig.root, "/never-made"), share_room(rig.stage, cache.room.copy()))
    assert_equal(nowhere.make_room(MIB), UInt64(0))
    assert_true(_has_files(new))


def test_a_second_failure_that_is_not_a_full_volume_is_the_write_s_own_refusal() raises:
    """A write that finds the volume full, has the cache evict for it, and
    then fails with `EIO` is refused `EIO` with the stage's words alone, not
    the room's numbers. As the Rust store's `write`, whose second failure is
    the write's error. Catches a refusal re-made `ENOSPC`, or the numbers of
    a room written on a failure that was not a full volume."""
    var rig = PutRig("cache-room-then-eio")
    var cache = _Cache(rig.cache)
    var entry = cache.add("k", 1, 1)
    var files = _stage(rig, cache)
    files.free = Optional(UInt64(0))
    var store = rig.open_with(files^, START_MS)
    var handle = store.create(put_dir(DIR), "a.part", START_MS)
    store._files.failing_writes.append(ENOSPC)
    store._files.failing_writes.append(EIO)
    var refused = write_refusal(store, handle, 0, "hello")
    assert_equal(refused.value(), PutError.io(EIO, "the test refused the write"))
    assert_equal(len(store._files.asked), 1)
    assert_false(_has_files(entry))


def test_a_full_volume_in_the_cache_s_grace_window_is_refused_with_nothing_freed() raises:
    """The cache's evictor is in its grace window (made at the end of time):
    a write on a full volume asks it once, it removes no entry, and the
    write is refused `ENOSPC` with the bytes asked and 0 freed. As the Rust
    evictor, which removes nothing before the mounts rebound their holds.
    Catches room that evicts in the grace window, or a refusal of the
    evictor that stops the store."""
    var rig = PutRig("cache-room-grace")
    var cache = _Cache(rig.cache, UInt64.MAX - 1, GRACE_MS)
    var entry = cache.add("k", 1, 1)
    var files = _stage(rig, cache)
    files.free = Optional(UInt64(0))
    files.failing_writes.append(ENOSPC)
    files.failing_writes.append(ENOSPC)
    var store = rig.open_with(files^, START_MS)
    var handle = store.create(put_dir(DIR), "a.part", START_MS)
    var refused = write_refusal(store, handle, 0, "hello")
    assert_equal(
        refused.value(),
        PutError.io(ENOSPC, String("the test refused the write", _suffix(5, 0))),
    )
    assert_true(_has_files(entry))
    assert_equal(len(cache.entries[]), 1)


def main() raises:
    test_a_stage_on_another_volume_than_the_cache_has_no_room_from_it()
    test_a_volume_with_the_bytes_free_asks_the_cache_for_none()
    test_a_second_failure_that_is_not_a_full_volume_is_the_write_s_own_refusal()
    test_a_full_volume_in_the_cache_s_grace_window_is_refused_with_nothing_freed()
    # The cases that write to /dev/full.
    comptime if CompilationTarget.is_linux():
        test_a_full_volume_has_the_cache_evict_its_least_recently_used_unheld_entries_and_the_write_lands()
        test_a_held_entry_is_never_evicted_for_a_full_volume()
        test_a_cache_that_cannot_free_enough_refuses_the_write_enospc_with_the_numbers_once()
    else:
        print(
            "SKIP test_a_full_volume_has_the_cache_evict_its_least_recently_used_unheld_entries_and_the_write_lands: "
            + _FULL_SKIP
        )
        print("SKIP test_a_held_entry_is_never_evicted_for_a_full_volume: " + _FULL_SKIP)
        print("SKIP test_a_cache_that_cannot_free_enough_refuses_the_write_enospc_with_the_numbers_once: " + _FULL_SKIP)
