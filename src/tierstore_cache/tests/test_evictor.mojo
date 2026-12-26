# =============================================================================
# test_evictor.mojo: eviction order 1 of the evictor: whole unheld entries,
# least recently used first, over real entries of a scratch cache directory.
#
# It ports crates/tierstore-evict/tests/eviction.rs:
#   - unheld_entries_are_removed_least_recently_used_first_and_held_ones_kept
#   - entries_used_at_the_same_time_are_removed_in_pack_order
#   - nothing_is_evicted_when_use_is_at_the_target
#   - a_failed_removal_is_reported_and_the_entry_is_then_punched (the
#     removal part; the punch is order 2)
#   - nothing_is_evicted_before_the_grace_window_has_passed
#   - the_reports_and_errors_say_what_happened (the grace text and the
#     failure text)
# and the order of `PackId` (crates/tierstore-fetch-api/src/ids.rs) the ties
# go by. Not ported: the tests of eviction order 2 (cells of held entries),
# `evict_from`, the metrics and the entry that is held or gone between the
# listing and its removal (a call here lists and removes in one step).
# Time is the `now_ms` the test passes.
# =============================================================================

from std.memory import ArcPointer
from std.os import getenv, makedirs
from std.testing import assert_equal, assert_false, assert_true

from libc.path_calls import lstat

from tierstore_cache import EntryStore, HolderId, PackId, PackRoot
from tierstore_cache.evictor import EvictConfig, EvictFailure, Evictor, GRACE_MS, pack_less
from tierstore_cache.evictor_lock import EvictorLock
from tierstore_cache.open_entries import OpenEntries
from tierstore_cache.pack_entry import PackEntry

comptime MIB = UInt64(1 << 20)


def _pack(key: String) raises -> PackId:
    return PackId(String(key), PackRoot.digest(List[UInt8](length=32, fill=UInt8(2))))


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


def _evictor(name: String, now_ms: UInt64 = 0) raises -> Evictor:
    """An evictor of a scratch cache made at `now_ms`: its grace window ends
    at `now_ms + GRACE_MS`."""
    return Evictor(EvictorLock.acquire(_scratch(name)), EvictConfig.of(0), now_ms)


def _has_files(entry: ArcPointer[PackEntry]) raises -> Bool:
    return Bool(lstat(entry[].paths.data()))


def test_unheld_entries_go_least_recently_used_first_and_held_ones_stay() raises:
    """Three unheld entries of 4 cells used at 30, 10 and 20 s and a held one:
    down to 8 MiB removes the two least recently used (10 s and 20 s), keeps
    the 30 s entry and the held one with their files, and the report counts
    16 MiB before, 8 MiB after, two entries and 8 MiB removed."""
    var store = EntryStore(_scratch("evictor-lru"))
    var entries = OpenEntries()
    var e1 = _add(store, entries, "k1", 4, 30_000)
    var e2 = _add(store, entries, "k2", 4, 10_000)
    var e3 = _add(store, entries, "k3", 4, 20_000)
    var held = _add(store, entries, "k4", 4, 0)
    held[].hold(HolderId(7))
    var evictor = _evictor("evictor-lru-lock")
    var r = evictor.evict(entries, 8 * MIB, GRACE_MS)
    assert_equal(r.used_before, 16 * MIB)
    assert_equal(r.used_after, 8 * MIB)
    assert_equal(r.entries_removed, UInt32(2))
    assert_equal(r.removed_bytes, 8 * MIB)
    assert_equal(len(r.failures), 0)
    assert_equal(len(entries), 2)
    assert_true(Bool(entries.get(_pack("k1"))))
    assert_true(Bool(entries.get(_pack("k4"))))
    assert_false(Bool(entries.get(_pack("k2"))))
    assert_false(Bool(entries.get(_pack("k3"))))
    assert_true(_has_files(e1) and _has_files(held))
    assert_false(_has_files(e2) or _has_files(e3))
    assert_equal(held[].used_cells(), UInt64(4))


def test_a_held_entry_is_not_evicted_though_least_recently_used_and_target_is_zero() raises:
    """The held entry is the least recently used and the target is 0: the
    unheld entry is removed, the held entry keeps its files and its place,
    and the use left is the held entry's 3 MiB, above the target."""
    var store = EntryStore(_scratch("evictor-held-only"))
    var entries = OpenEntries()
    var held = _add(store, entries, "held", 3, 1)
    var other = _add(store, entries, "other", 2, 9_000)
    held[].hold(HolderId(1))
    var evictor = _evictor("evictor-held-only-lock")
    var r = evictor.evict(entries, 0, GRACE_MS)
    assert_equal(r.used_before, 5 * MIB)
    assert_equal(r.used_after, 3 * MIB)
    assert_equal(r.entries_removed, UInt32(1))
    assert_equal(r.removed_bytes, 2 * MIB)
    assert_equal(len(entries), 1)
    assert_true(_has_files(held))
    assert_false(_has_files(other))
    # A second pass with the only entry held removes nothing.
    var again = evictor.evict(entries, 0, GRACE_MS)
    assert_equal(again.used_before, 3 * MIB)
    assert_equal(again.used_after, 3 * MIB)
    assert_equal(again.entries_removed, UInt32(0))
    assert_equal(again.removed_bytes, UInt64(0))
    assert_true(_has_files(held))
    # Once its holder lets go, the entry is removed too.
    assert_true(held[].release(HolderId(1)))
    var last = evictor.evict(entries, 0, GRACE_MS)
    assert_equal(last.used_after, UInt64(0))
    assert_equal(last.entries_removed, UInt32(1))
    assert_equal(len(entries), 0)
    assert_false(_has_files(held))


def test_entries_used_at_the_same_time_are_removed_in_pack_order() raises:
    """Three entries of one last use, added in the order k3, k1, k2: down to
    2 MiB removes k1 and k2 (pack order), not the first added."""
    var store = EntryStore(_scratch("evictor-ties"))
    var entries = OpenEntries()
    var e3 = _add(store, entries, "k3", 2, 5)
    var e1 = _add(store, entries, "k1", 2, 5)
    var e2 = _add(store, entries, "k2", 2, 5)
    var evictor = _evictor("evictor-ties-lock")
    var r = evictor.evict(entries, 2 * MIB, GRACE_MS)
    assert_equal(r.used_after, 2 * MIB)
    assert_equal(r.entries_removed, UInt32(2))
    assert_false(_has_files(e1) or _has_files(e2))
    assert_true(_has_files(e3))
    assert_equal(len(entries), 1)
    assert_true(Bool(entries.get(_pack("k3"))))


def test_the_pack_order_is_key_then_root_kind_then_root_bytes() raises:
    """`pack_less` orders by the key's bytes (a prefix before its extension),
    then a digest root before an ETag root, then the root's bytes."""
    var low = List[UInt8](length=32, fill=UInt8(1))
    var high = List[UInt8](length=32, fill=UInt8(9))
    var a = PackId(String("a"), PackRoot.digest(high.copy()))
    var ab = PackId(String("ab"), PackRoot.digest(low.copy()))
    assert_true(pack_less(a, ab))
    assert_false(pack_less(ab, a))
    var digest = PackId(String("k"), PackRoot.digest(high.copy()))
    var etag = PackId(String("k"), PackRoot.etag(List[UInt8](length=16, fill=UInt8(0))))
    assert_true(pack_less(digest, etag))
    assert_false(pack_less(etag, digest))
    var d_low = PackId(String("k"), PackRoot.digest(low.copy()))
    assert_true(pack_less(d_low, digest))
    assert_false(pack_less(digest, d_low))
    assert_false(pack_less(digest, digest))


def test_nothing_is_evicted_at_or_under_the_target() raises:
    """With 3 MiB used, a target of 3 MiB or more removes nothing and keeps
    every file; the report says so, and an empty set reports zeros."""
    var store = EntryStore(_scratch("evictor-target"))
    var entries = OpenEntries()
    var evictor = _evictor("evictor-target-lock")
    var none = evictor.evict(entries, 0, GRACE_MS)
    assert_equal(none.used_before, UInt64(0))
    assert_equal(none.used_after, UInt64(0))
    assert_equal(none.entries_removed, UInt32(0))
    var e = _add(store, entries, "k1", 3, 1)
    var at = evictor.evict(entries, 3 * MIB, GRACE_MS)
    assert_equal(at.used_before, 3 * MIB)
    assert_equal(at.used_after, 3 * MIB)
    assert_equal(at.entries_removed, UInt32(0))
    assert_equal(at.removed_bytes, UInt64(0))
    var over = evictor.evict(entries, 100 * MIB, GRACE_MS)
    assert_equal(over.used_after, 3 * MIB)
    assert_true(_has_files(e))
    assert_equal(len(entries), 1)
    # One byte under the use is over the target: the entry goes whole.
    var under = evictor.evict(entries, 3 * MIB - 1, GRACE_MS)
    assert_equal(under.used_after, UInt64(0))
    assert_equal(under.entries_removed, UInt32(1))
    assert_false(_has_files(e))


def test_use_counts_whole_cells_present_claimed_and_a_short_last_cell_whole() raises:
    """An entry of 2 MiB + 1 byte has 3 cells: claimed, published and the
    short last cell each count 1 MiB (3 MiB), while an abandoned cell and a
    cell marked bad count nothing; removal takes the counted bytes."""
    var store = EntryStore(_scratch("evictor-accounting"))
    var entries = OpenEntries()
    var short = entries.add(store.open(_pack("short"), 2 * MIB + 1))
    assert_true(short[].claim(0))
    var bytes = List[UInt8](length=Int(MIB), fill=UInt8(3))
    short[].publish(0, Span(bytes))
    assert_true(short[].claim(1))
    assert_true(short[].claim(2))
    var mixed = entries.add(store.open(_pack("mixed"), 4 * MIB))
    assert_true(mixed[].claim(0))
    assert_true(mixed[].abandon(0))
    assert_true(mixed[].claim(1))
    assert_true(mixed[].mark_bad(1))
    assert_true(mixed[].claim(2))
    short[].touch(1)
    mixed[].touch(2)
    var evictor = _evictor("evictor-accounting-lock")
    var r = evictor.evict(entries, 1 * MIB, GRACE_MS)
    assert_equal(r.used_before, 4 * MIB)
    assert_equal(r.entries_removed, UInt32(1))
    assert_equal(r.removed_bytes, 3 * MIB)
    assert_equal(r.used_after, 1 * MIB)
    assert_false(_has_files(short))
    assert_true(_has_files(mixed))


def test_least_recently_used_goes_first_when_use_times_differ_from_pack_order() raises:
    """A pack that sorts last but was used first is removed before packs that
    sort first: the use time decides before the pack."""
    var store = EntryStore(_scratch("evictor-lru-first"))
    var entries = OpenEntries()
    var a = _add(store, entries, "a", 1, 300)
    var b = _add(store, entries, "b", 1, 200)
    var z = _add(store, entries, "z", 1, 100)
    var evictor = _evictor("evictor-lru-first-lock")
    var r = evictor.evict(entries, 2 * MIB, GRACE_MS)
    assert_equal(r.entries_removed, UInt32(1))
    assert_false(_has_files(z))
    assert_true(_has_files(a) and _has_files(b))


def test_a_remove_that_fails_is_a_failure_and_the_entry_stays_then_the_next_goes() raises:
    """The least recently used entry cannot unlink its journal path: it is a
    failure written `removing <key>: <error>`, it stays in the set and does
    not count as removed; the next entry is removed and the use left counts
    only that removal."""
    var store = EntryStore(_scratch("evictor-failure"))
    var entries = OpenEntries()
    var stuck = _add(store, entries, "stuck", 2, 1)
    var next = _add(store, entries, "next", 3, 2)
    makedirs(stuck[].paths.journal(), exist_ok=True)
    with open(String(stuck[].paths.journal(), "/inside"), "w") as f:
        f.write("inside")
    var evictor = _evictor("evictor-failure-lock")
    var r = evictor.evict(entries, 0, GRACE_MS)
    assert_equal(len(r.failures), 1)
    assert_true(r.failures[0].pack == _pack("stuck"))
    var text = String(r.failures[0])
    assert_true(
        text.startswith("removing stuck: EntryError: pack `stuck`: unlink entry file: "),
        String("unexpected: ", text),
    )
    assert_equal(r.entries_removed, UInt32(1))
    assert_equal(r.removed_bytes, 3 * MIB)
    assert_equal(r.used_before, 5 * MIB)
    assert_equal(r.used_after, 2 * MIB)
    assert_equal(len(entries), 1)
    assert_true(Bool(entries.get(_pack("stuck"))))
    assert_false(_has_files(next))


def test_a_failure_writes_removing_the_key_and_the_error() raises:
    """`EvictFailure` is written `removing <key>: <error>`."""
    var failure = EvictFailure(_pack("some/key"), String("boom"))
    assert_equal(String(failure), "removing some/key: boom")


def test_nothing_is_evicted_before_the_grace_window_ends() raises:
    """An evictor made at 1000 ms with a 5000 ms grace refuses at 5999 ms
    with the exact text and removes nothing, and at 6000 ms the pass runs."""
    var store = EntryStore(_scratch("evictor-grace"))
    var entries = OpenEntries()
    var e = _add(store, entries, "k1", 2, 1)
    var evictor = Evictor(
        EvictorLock.acquire(_scratch("evictor-grace-lock")), EvictConfig(budget_bytes=0, grace_ms=5000), 1000
    )
    assert_equal(evictor.grace_until_ms(), UInt64(6000))
    assert_equal(evictor.config().grace_ms, UInt64(5000))
    var refusal = String("")
    try:
        _ = evictor.evict(entries, 0, 5999)
    except err:
        refusal = String(err)
    assert_equal(refusal, "EvictError: eviction waits for the grace window: 5999 ms of 6000 ms")
    assert_true(_has_files(e))
    assert_equal(len(entries), 1)
    var r = evictor.evict(entries, 0, 6000)
    assert_equal(r.entries_removed, UInt32(1))
    assert_false(_has_files(e))


def test_the_default_grace_is_a_minute_and_the_end_of_it_saturates() raises:
    """`EvictConfig.of` gives the budget and a grace of `GRACE_MS`, and an
    evictor made so near the end of time that the sum overflows waits until
    UInt64.MAX instead of wrapping."""
    var config = EvictConfig.of(7 * MIB)
    assert_equal(config.budget_bytes, 7 * MIB)
    assert_equal(config.grace_ms, GRACE_MS)
    assert_equal(GRACE_MS, UInt64(60_000))
    var late = UInt64.MAX - 10
    var evictor = Evictor(EvictorLock.acquire(_scratch("evictor-saturate-lock")), config, late)
    assert_equal(evictor.grace_until_ms(), UInt64.MAX)
    var entries = OpenEntries()
    var refusal = String("")
    try:
        _ = evictor.evict(entries, 0, late)
    except err:
        refusal = String(err)
    assert_equal(
        refusal,
        String("EvictError: eviction waits for the grace window: ", late, " ms of ", UInt64.MAX, " ms"),
    )
    var r = evictor.evict(entries, 0, UInt64.MAX)
    assert_equal(r.used_before, UInt64(0))


def test_eleven_entries_go_in_use_order_with_ties_in_pack_order() raises:
    """Eleven unheld entries of one cell, added in an order unlike their use
    (with two ties of use): down to 5 MiB removes exactly the six used
    longest ago, a tie broken by the pack's key, and keeps the five used
    last. Catches a sort that is wrong past its first run of two or four,
    or that breaks a tie by the order of the adds."""
    var store = EntryStore(_scratch("evictor-eleven"))
    var entries = OpenEntries()
    var keys = [String("k"), String("c"), String("h"), String("a"), String("j"), String("e"), String("b"), String("i"), String("f"), String("d"), String("g")]
    var uses = [UInt64(90), UInt64(20), UInt64(40), UInt64(70), UInt64(30), UInt64(40), UInt64(10), UInt64(20), UInt64(80), UInt64(60), UInt64(50)]
    var held = List[ArcPointer[PackEntry]]()
    for i in range(len(keys)):
        held.append(_add(store, entries, keys[i], 1, uses[i]))
    var evictor = _evictor("evictor-eleven-lock")
    var r = evictor.evict(entries, 5 * MIB, GRACE_MS)
    assert_equal(r.entries_removed, UInt32(6))
    assert_equal(r.used_after, 5 * MIB)
    # Removed, oldest first: b (10), c and i (20, c before i), j (30), e and h (40, e before h).
    var gone = [String("b"), String("c"), String("i"), String("j"), String("e"), String("h")]
    for i in range(len(keys)):
        var removed = False
        for g in range(len(gone)):
            if gone[g] == keys[i]:
                removed = True
        assert_equal(_has_files(held[i]), not removed, String("the files of ", keys[i]))
        assert_equal(Bool(entries.get(_pack(keys[i]))), not removed, String("the set has ", keys[i]))


def main() raises:
    test_unheld_entries_go_least_recently_used_first_and_held_ones_stay()
    test_a_held_entry_is_not_evicted_though_least_recently_used_and_target_is_zero()
    test_entries_used_at_the_same_time_are_removed_in_pack_order()
    test_the_pack_order_is_key_then_root_kind_then_root_bytes()
    test_nothing_is_evicted_at_or_under_the_target()
    test_use_counts_whole_cells_present_claimed_and_a_short_last_cell_whole()
    test_least_recently_used_goes_first_when_use_times_differ_from_pack_order()
    test_a_remove_that_fails_is_a_failure_and_the_entry_stays_then_the_next_goes()
    test_a_failure_writes_removing_the_key_and_the_error()
    test_nothing_is_evicted_before_the_grace_window_ends()
    test_the_default_grace_is_a_minute_and_the_end_of_it_saturates()
    test_eleven_entries_go_in_use_order_with_ties_in_pack_order()
    print("test_evictor: PASS")
