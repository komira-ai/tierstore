# =============================================================================
# test_cache_room.mojo: the room the cache's eviction makes on its volume for
# a writer beside it (`Evictor.make_room`, `CacheRoom`), over real entries of
# a scratch cache directory.
#
# It follows the Rust release's room pass for a writer beside the cache
# (crates/tierstore/src/server/local_cache/evict.rs, `make_room` and
# `room_pass`: the least recently used go first until the bytes asked are
# free, and what may not go stays), with the entries and holds of the
# `packs-v2/` evictor (crates/tierstore-evict): a held entry is never removed.
# Time is the `now_ms` a test passes, or, for `CacheRoom`, an evictor whose
# grace window has passed (0 ms from 0) or never ends (made at the end of
# time).
# =============================================================================

from std.memory import ArcPointer
from std.os import getenv, makedirs
from std.testing import assert_equal, assert_false, assert_true

from libc.path_calls import lstat

from tierstore_cache import CacheRoom, EntryStore, HolderId, PackId, PackRoot
from tierstore_cache.evictor import EvictConfig, Evictor, GRACE_MS
from tierstore_cache.evictor_lock import EvictorLock
from tierstore_cache.open_entries import OpenEntries
from tierstore_cache.pack_entry import PackEntry

comptime MIB = UInt64(1 << 20)


def _pack(key: String) raises -> PackId:
    return PackId(String(key), PackRoot.digest(List[UInt8](length=32, fill=UInt8(3))))


def _scratch(name: String) raises -> String:
    var tmp = getenv("TEST_TMPDIR", "")
    assert_true(tmp.byte_length() > 0, "TEST_TMPDIR is unset; run under the test runner")
    var dir = String(tmp, "/", name)
    makedirs(dir, exist_ok=True)
    return dir^


def _add(
    store: EntryStore, mut entries: OpenEntries, key: String, cells: Int, last_use: UInt64
) raises -> ArcPointer[PackEntry]:
    """An entry of `key` with `cells` claimed cells, last used at `last_use`."""
    var entry = entries.add(store.open(_pack(key), UInt64(cells) * MIB))
    for c in range(cells):
        assert_true(entry[].claim(UInt32(c)))
    entry[].touch(last_use)
    return entry^


def _has_files(entry: ArcPointer[PackEntry]) raises -> Bool:
    return Bool(lstat(entry[].paths.data()))


def _room(dir: String, entries: ArcPointer[OpenEntries], grace_ms: UInt64, made_ms: UInt64) raises -> CacheRoom:
    """The room of the cache directory `dir` over `entries`, its evictor made
    at `made_ms` with a grace of `grace_ms`."""
    var evictor = Evictor(EvictorLock.acquire(dir), EvictConfig(budget_bytes=0, grace_ms=grace_ms), made_ms)
    return CacheRoom(dir, entries, ArcPointer[Evictor](evictor^))


def test_room_removes_the_least_recently_used_unheld_entries_until_the_bytes_asked_went() raises:
    """Entries of 2, 1 and 1 cells used at 10, 20 and 30 s, and a held one
    used at 0: room for 2 MiB and one byte removes the two used longest ago
    (3 MiB, the least whole entries that have the bytes), keeps the newest
    and the held one with their files, and a second ask for one byte removes
    the newest alone. Catches room that stops short of the bytes asked, that
    removes more than it needs, or that takes a held entry."""
    var store = EntryStore(_scratch("room-lru"))
    var entries = OpenEntries()
    var old = _add(store, entries, "old", 2, 10_000)
    var mid = _add(store, entries, "mid", 1, 20_000)
    var new = _add(store, entries, "new", 1, 30_000)
    var held = _add(store, entries, "held", 1, 0)
    held[].hold(HolderId(4))
    var evictor = Evictor(EvictorLock.acquire(_scratch("room-lru-lock")), EvictConfig.of(0), 0)
    var r = evictor.make_room(entries, 2 * MIB + 1, GRACE_MS)
    assert_equal(r.entries_removed, UInt32(2))
    assert_equal(r.removed_bytes, 3 * MIB)
    assert_equal(r.used_before, 5 * MIB)
    assert_equal(r.used_after, 2 * MIB)
    assert_false(_has_files(old) or _has_files(mid))
    assert_true(_has_files(new) and _has_files(held))
    var again = evictor.make_room(entries, 1, GRACE_MS)
    assert_equal(again.entries_removed, UInt32(1))
    assert_equal(again.removed_bytes, MIB)
    assert_false(_has_files(new))
    assert_true(_has_files(held))
    assert_equal(len(entries), 1)


def test_room_for_nothing_removes_nothing_and_room_past_the_use_removes_every_unheld_entry() raises:
    """Room for 0 bytes removes no entry; room for more than the whole use
    removes every unheld entry and keeps the held one, freeing less than was
    asked. Catches a target that wraps below 0 or an ask of 0 taken as
    "evict all"."""
    var store = EntryStore(_scratch("room-bounds"))
    var entries = OpenEntries()
    var a = _add(store, entries, "a", 1, 1)
    var b = _add(store, entries, "b", 2, 2)
    var held = _add(store, entries, "held", 1, 3)
    held[].hold(HolderId(1))
    var evictor = Evictor(EvictorLock.acquire(_scratch("room-bounds-lock")), EvictConfig.of(0), 0)
    var none = evictor.make_room(entries, 0, GRACE_MS)
    assert_equal(none.entries_removed, UInt32(0))
    assert_equal(none.removed_bytes, UInt64(0))
    assert_equal(len(entries), 3)
    var all = evictor.make_room(entries, 100 * MIB, GRACE_MS)
    assert_equal(all.entries_removed, UInt32(2))
    assert_equal(all.removed_bytes, 3 * MIB)
    assert_equal(all.used_after, MIB)
    assert_false(_has_files(a) or _has_files(b))
    assert_true(_has_files(held))


def test_a_cache_room_frees_from_the_entries_it_shares_with_the_cache() raises:
    """A `CacheRoom` over the cache's shared entries frees the bytes of the
    least recently used unheld entry for an ask of one byte: the entry is gone
    from the set the cache holds too, a hold the cache takes afterwards keeps
    its entry from the next ask, and the room names its cache directory.
    Catches a room over a copy of the entries, which would free nothing the
    cache sees, or would evict an entry the cache holds."""
    var dir = _scratch("room-shared")
    var store = EntryStore(dir)
    var entries = ArcPointer[OpenEntries](OpenEntries())
    var first = _add(store, entries[], "first", 1, 1)
    var second = _add(store, entries[], "second", 1, 2)
    var room = _room(dir, entries, 0, 0)
    assert_equal(room.directory(), dir)
    assert_equal(room.free(1), MIB)
    assert_false(_has_files(first))
    assert_false(Bool(entries[].get(_pack("first"))))
    second[].hold(HolderId(9))
    assert_equal(room.free(1), UInt64(0))
    assert_true(_has_files(second))
    assert_equal(len(entries[]), 1)


def test_a_cache_room_in_the_grace_window_frees_nothing() raises:
    """A room whose evictor's grace window has not ended (made at the end of
    time) removes no entry and frees 0, where the evictor refuses. Catches a
    room that evicts before the mounts rebound their holds, or whose refusal
    stops the writer."""
    var dir = _scratch("room-grace")
    var store = EntryStore(dir)
    var entries = ArcPointer[OpenEntries](OpenEntries())
    var e = _add(store, entries[], "k", 1, 1)
    var room = _room(dir, entries, GRACE_MS, UInt64.MAX - 1)
    assert_equal(room.free(MIB), UInt64(0))
    assert_true(_has_files(e))
    assert_equal(len(entries[]), 1)


def test_a_removal_that_fails_frees_nothing_and_the_next_entry_goes() raises:
    """The least recently used entry cannot unlink its journal path: the
    room counts nothing for it, it stays, and the next entry goes for the
    ask. Catches a failed removal counted as freed."""
    var dir = _scratch("room-failure")
    var store = EntryStore(dir)
    var entries = ArcPointer[OpenEntries](OpenEntries())
    var stuck = _add(store, entries[], "stuck", 1, 1)
    var next = _add(store, entries[], "next", 2, 2)
    makedirs(stuck[].paths.journal(), exist_ok=True)
    with open(String(stuck[].paths.journal(), "/inside"), "w") as f:
        f.write("inside")
    var room = _room(dir, entries, 0, 0)
    assert_equal(room.free(1), 2 * MIB)
    assert_true(Bool(entries[].get(_pack("stuck"))))
    assert_false(_has_files(next))


def main() raises:
    test_room_removes_the_least_recently_used_unheld_entries_until_the_bytes_asked_went()
    test_room_for_nothing_removes_nothing_and_room_past_the_use_removes_every_unheld_entry()
    test_a_cache_room_frees_from_the_entries_it_shares_with_the_cache()
    test_a_cache_room_in_the_grace_window_frees_nothing()
    test_a_removal_that_fails_frees_nothing_and_the_next_entry_goes()
    print("test_cache_room: PASS")
