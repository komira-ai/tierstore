# =============================================================================
# test_tree_store_release.mojo: what the mount provider (step T11) asks of the
# tree store beside a create: the release of a placement at once, the renewal
# of its lease, and the paths under the mount that placements hold.
#
# It ports, for the cases that need no attachments or read holds (the tree
# core, step T12, adds those), the tests of the Rust release's
# crates/tierstore/src/server/local_cache/trees/renew_tests.rs, the release
# cases of life_tests.rs and `the_mounted_paths_are_the_sorted_fs_locations_
# of_live_placements` of flat_tests.rs. The time is an argument of every
# call, so no test reads a clock.
# =============================================================================

from std.collections import Optional
from std.testing import assert_equal, assert_false, assert_true

from tierstore_cache.tree_files import placement_file
from tierstore_cache.tree_location import Location, PlacementId
from tierstore_cache.tree_state import TreesConfig, path_exists
from tierstore_cache.tree_store import ErrorKind, TreeStore, TreeStoreError
from tierstore_cache.tree_store_testing import (
    HOUR,
    AllHeld,
    at_one,
    at_two,
    dir_tree,
    fs_at,
    image_bytes,
    open_store,
    put,
    s3_at,
    scratch,
    small_tree,
)
from tstr_codec import TreeDigest

comptime TTL: UInt64 = 4 * HOUR
"""The lease of a placement made with no ttl: `trees.ttl` of the default
settings."""


def _released(mut store: TreeStore, id: PlacementId, now_ms: UInt64) -> Optional[TreeStoreError]:
    """The error a release of `id` raises, none if it is released."""
    try:
        store.release(id, now_ms)
    except e:
        return e.copy()
    return None


def _renewed(mut store: TreeStore, id: PlacementId, ttl_ms: UInt64, now_ms: UInt64) -> String:
    """When the lease of `id` ends after a renewal, or the text of its
    refusal."""
    try:
        return String(store.renew(id, ttl_ms, now_ms))
    except e:
        return String(e.kind, ": ", e.message)


def _never() raises -> PlacementId:
    var text = String()
    for _ in range(16):
        text += "cd"
    var found = PlacementId.parse(text)
    assert_true(Bool(found))
    return found.value().copy()


def test_a_release_takes_the_placement_and_its_tree_away_at_once() raises:
    """A tree placed at `jobs/1` and released at once: its path is found no
    more, its placement file is gone, the store holds no placement and no
    tree, and a store read again from the directory finds nothing. Catches a
    release that leaves the placement's file (a restart would place it
    again), its location in the table, or the tree no placement reaches."""
    var root = scratch("tree-release-now")
    var store = open_store(root)
    var made = put(store, small_tree(), at_one(fs_at("jobs/1")))
    assert_true(Bool(store.locate_fs("jobs/1", 0)))
    var refused = _released(store, made.placement, 1)
    assert_false(Bool(refused))
    assert_false(Bool(store.locate_fs("jobs/1", 1)))
    assert_false(Bool(store.locate_fs("jobs/1/bin/tool", 1)))
    assert_false(path_exists(placement_file(root, made.placement)))
    assert_equal(store.placement_count(), 0)
    assert_equal(store.tree_count(), 0)
    var again = TreeStore.open(root, TreesConfig(), True, 2, AllHeld())
    assert_equal(again.placement_count(), 0)
    assert_equal(again.tree_count(), 0)


def test_a_tree_two_placements_share_goes_with_the_last_release() raises:
    """One tree placed at `jobs/1` and at `jobs/2`: the first release leaves
    the tree, which `jobs/2` still shows; the second takes it away. Catches a
    release that takes away a tree another placement still has."""
    var root = scratch("tree-release-shared")
    var store = open_store(root)
    var first = put(store, small_tree(), at_one(fs_at("jobs/1")))
    var second = put(store, small_tree(), at_one(fs_at("jobs/2")))
    assert_equal(store.placement_count(), 2)
    assert_equal(store.tree_count(), 1)
    assert_false(Bool(_released(store, first.placement, 1)))
    assert_equal(store.placement_count(), 1)
    assert_equal(store.tree_count(), 1)
    assert_true(Bool(store.locate_fs("jobs/2", 1)))
    assert_false(Bool(_released(store, second.placement, 1)))
    assert_equal(store.placement_count(), 0)
    assert_equal(store.tree_count(), 0)


def test_a_release_of_a_placement_that_is_not_alive_is_refused() raises:
    """A release of a placement never made, of one released already, and of
    one whose lease ended, are each refused `UNKNOWN_PLACEMENT`, `no such
    placement`; the release of the ended one leaves the other placement of the
    store alone. Catches a release that answers success for nothing, or that
    takes away another placement."""
    var root = scratch("tree-release-unknown")
    var store = open_store(root)
    var never = _released(store, _never(), 0)
    assert_true(Bool(never))
    assert_true(never.value().kind == ErrorKind.UNKNOWN_PLACEMENT)
    assert_equal(never.value().message, "no such placement")
    var short = store.create(small_tree(), at_one(fs_at("jobs/1")), UInt64(HOUR), False, 0)
    var long = put(store, dir_tree("bin"), at_one(fs_at("jobs/2")))
    assert_false(Bool(_released(store, short.placement, 1)))
    var twice = _released(store, short.placement, 2)
    assert_true(Bool(twice))
    assert_equal(String(twice.value().kind), "UNKNOWN_PLACEMENT")
    var ended = store.create(small_tree(), at_one(fs_at("jobs/3")), UInt64(HOUR), False, 10)
    var late = _released(store, ended.placement, 10 + HOUR)
    assert_true(Bool(late))
    assert_equal(late.value().message, "no such placement")
    assert_true(Bool(store.locate_fs("jobs/2", 10 + HOUR)))
    assert_true(Bool(store.placement(long.placement, 10 + HOUR)))


def test_a_store_without_the_lock_releases_and_renews_nothing() raises:
    """A store opened without the lock of its directory refuses a release and
    a renewal `READ_ONLY`, with the Rust text, and the placement it read stays
    where it is, file and all. Catches a release by a process that does not
    own the directory, which would remove another's placement file."""
    var root = scratch("tree-release-read-only")
    var store = open_store(root)
    var made = put(store, small_tree(), at_one(fs_at("jobs/1")))
    var reader = TreeStore.open(root, TreesConfig(), False, 1, AllHeld())
    var refused = _released(reader, made.placement, 1)
    assert_true(Bool(refused))
    assert_true(refused.value().kind == ErrorKind.READ_ONLY)
    assert_equal(refused.value().message, "this node does not hold the lock of its cache directory")
    assert_equal(
        _renewed(reader, made.placement, HOUR, 1),
        "READ_ONLY: this node does not hold the lock of its cache directory",
    )
    assert_true(Bool(reader.locate_fs("jobs/1", 1)))
    assert_true(path_exists(placement_file(root, made.placement)))


def test_a_renewal_moves_the_lease_and_a_restart_keeps_it() raises:
    """A renewal three hours into a lease of four moves its end to four hours
    from the renewal and answers that time; the placement is then found past
    the end of its first lease, and a store read again from the directory at
    that time keeps it with the renewed lease and its first creation time.
    Catches a renewal kept only in memory, which a restart undoes."""
    var root = scratch("tree-renew")
    var store = open_store(root)
    var made = put(store, small_tree(), at_one(fs_at("jobs/1")), 1000)
    assert_equal(store.placement(made.placement, 1000).value().expires_ms, 1000 + TTL)
    var renewed = UInt64(1000) + 3 * HOUR
    assert_equal(_renewed(store, made.placement, TTL, renewed), String(renewed + TTL))
    var later = renewed + 2 * HOUR
    assert_true(later > 1000 + TTL)
    assert_true(Bool(store.locate_fs("jobs/1", later)))
    var again = TreeStore.open(root, TreesConfig(), True, later, AllHeld())
    var info = again.placement(made.placement, later)
    assert_true(Bool(info))
    assert_equal(info.value().expires_ms, renewed + TTL)
    assert_equal(info.value().created_ms, UInt64(1000))


def test_a_renewal_takes_at_most_ttl_max_and_never_shortens_a_lease() raises:
    """A renewal of 48 hours is taken as `ttl_max`, 24 hours; a renewal of one
    hour an hour later leaves the later end. Catches a renewal past the node's
    longest lease, or one that shortens a lease."""
    var root = scratch("tree-renew-bounds")
    var store = open_store(root)
    var made = put(store, small_tree(), at_one(fs_at("jobs/1")), 0)
    var longest = 24 * HOUR
    assert_equal(_renewed(store, made.placement, 48 * HOUR, 0), String(longest))
    assert_equal(_renewed(store, made.placement, HOUR, HOUR), String(longest))
    assert_equal(store.placement(made.placement, HOUR).value().expires_ms, longest)


def test_a_renewal_of_a_placement_that_is_not_alive_is_refused() raises:
    """A renewal of a placement never made, of one released, and of one whose
    lease ended, is refused `UNKNOWN_PLACEMENT` and brings none of them back.
    Catches a renewal that brings back a placement that has ended."""
    var root = scratch("tree-renew-gone")
    var store = open_store(root)
    assert_equal(_renewed(store, _never(), HOUR, 0), "UNKNOWN_PLACEMENT: no such placement")
    var made = put(store, small_tree(), at_one(fs_at("jobs/1")), 0)
    var other = put(store, small_tree(), at_one(fs_at("jobs/2")), 0)
    assert_false(Bool(_released(store, other.placement, 0)))
    assert_equal(_renewed(store, other.placement, HOUR, 0), "UNKNOWN_PLACEMENT: no such placement")
    assert_false(Bool(store.locate_fs("jobs/2", 0)))
    assert_equal(_renewed(store, made.placement, HOUR, TTL), "UNKNOWN_PLACEMENT: no such placement")
    assert_false(Bool(store.locate_fs("jobs/1", TTL)))
    assert_false(Bool(store.placement(made.placement, TTL)))


def test_the_mounted_paths_are_the_sorted_fs_locations_of_live_placements() raises:
    """Placements at `b/2` and the S3 prefix `rec/`, at `a/1`, and at `c/3`
    with a lease of one hour: the paths are `a/1` and `b/2` and `c/3`, in that
    order, with no bucket location; past the hour `c/3` is not among them, and
    a released placement is not either. Catches a list of the paths with a
    bucket prefix in it, out of order, or with a placement that ended."""
    var root = scratch("tree-fs-paths")
    var store = open_store(root)
    _ = put(store, small_tree(), at_two(fs_at("b/2"), s3_at("rec/")))
    var first = put(store, dir_tree("bin"), at_one(fs_at("a/1")))
    _ = store.create(small_tree(), at_one(fs_at("c/3")), UInt64(HOUR), False, 0)
    var paths = store.fs_paths(0)
    assert_equal(len(paths), 3)
    assert_equal(paths[0], "a/1")
    assert_equal(paths[1], "b/2")
    assert_equal(paths[2], "c/3")
    var later = store.fs_paths(HOUR)
    assert_equal(len(later), 2)
    assert_equal(later[1], "b/2")
    assert_false(Bool(_released(store, first.placement, HOUR)))
    var left = store.fs_paths(HOUR)
    assert_equal(len(left), 1)
    assert_equal(left[0], "b/2")


def test_the_mounted_paths_are_in_the_order_of_the_tables_keys() raises:
    """Placements at `a` and at `a-b`: `a-b` comes first, as the table's keys
    `a-b/` and `a/` order them (and as the Rust store lists them), though
    `a` sorts before `a-b` as bare text. Catches a list in the order of the
    bare paths."""
    var root = scratch("tree-fs-paths-order")
    var store = open_store(root)
    _ = put(store, small_tree(), at_one(fs_at("a")))
    _ = put(store, dir_tree("bin"), at_one(fs_at("a-b")))
    var paths = store.fs_paths(0)
    assert_equal(len(paths), 2)
    assert_equal(paths[0], "a-b")
    assert_equal(paths[1], "a")


def test_an_image_placement_is_released_as_a_tree_of_records_is() raises:
    """A version 2 list placed as an image at `jobs/1`, then released: its
    path is gone and the image's tree with it. Catches a release that keeps
    an image tree no placement reaches."""
    var root = scratch("tree-release-image")
    var store = open_store(root)
    var bytes = image_bytes()
    var digest = TreeDigest.of(Span(bytes))
    var made = store.create_image(bytes^, digest, at_one(fs_at("jobs/1")), None, False, 0)
    assert_equal(store.tree_count(), 1)
    assert_false(Bool(_released(store, made.placement, 0)))
    assert_false(Bool(store.locate_fs("jobs/1", 0)))
    assert_equal(store.tree_count(), 0)


def main() raises:
    test_a_release_takes_the_placement_and_its_tree_away_at_once()
    test_a_tree_two_placements_share_goes_with_the_last_release()
    test_a_release_of_a_placement_that_is_not_alive_is_refused()
    test_a_store_without_the_lock_releases_and_renews_nothing()
    test_a_renewal_moves_the_lease_and_a_restart_keeps_it()
    test_a_renewal_takes_at_most_ttl_max_and_never_shortens_a_lease()
    test_a_renewal_of_a_placement_that_is_not_alive_is_refused()
    test_the_mounted_paths_are_the_sorted_fs_locations_of_live_placements()
    test_the_mounted_paths_are_in_the_order_of_the_tables_keys()
    test_an_image_placement_is_released_as_a_tree_of_records_is()
