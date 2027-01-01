# =============================================================================
# test_tree_shared.mojo: one tree store shared through `SharedTrees`: copies of
# a handle are one store, so a placement made or released through one is what
# every other finds, and a call that is refused gives the lock back.
#
# The time is an argument of every call, so no test reads a clock.
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true

from tstr_codec import BuiltTree
from tierstore_cache.tree_location import Location, PlacementId
from tierstore_cache.tree_shared import SharedTrees
from tierstore_cache.tree_store import ErrorKind
from tierstore_cache.tree_store_testing import at_one, fs_at, open_store, scratch, small_tree


def _create_refusal(mut trees: SharedTrees, built: BuiltTree, at: List[Location]) -> Optional[ErrorKind]:
    """The kind of the refusal of a create of `built` at `at`, none if it is made."""
    try:
        _ = trees.create(built, at, None, False, 0)
    except e:
        return e.kind
    return None


def _release_refusal(mut trees: SharedTrees, id: PlacementId, now_ms: UInt64) -> Optional[ErrorKind]:
    """The kind of the refusal of a release of `id`, none if it is released."""
    try:
        trees.release(id, now_ms)
    except e:
        return e.kind
    return None


def test_a_placement_made_through_one_copy_is_found_through_another() raises:
    """The provider's copy makes a placement at a path under the mount; the
    mount's copy finds the path as that placement, the directory above it as a
    directory, and the store's counts through either copy are the same.
    Catches: two stores over one directory, where the mount finds nothing the
    provider placed until a restart."""
    var provider = SharedTrees(open_store(scratch("shared-made")))
    var mount = provider.copy()
    var built = small_tree()
    var at = at_one(fs_at("mount-provider/61/62/0"))
    var made = provider.create(built, at, None, False, 0)
    assert_true(made.created)
    var place = mount.mount_place("mount-provider/61/62/0", 1)
    assert_true(place.id.value() == PlacementId.of(built.root, at))
    assert_true(mount.mount_place("mount-provider/61", 1).above)
    assert_equal(mount.placement_count(), 1)
    assert_equal(mount.tree_count(), provider.tree_count())
    assert_true(Bool(mount.locate_fs("mount-provider/61/62/0", 1)))


def test_a_release_through_one_copy_is_gone_from_every_copy() raises:
    """A placement released through the provider's copy is no placement of the
    mount's copy at once, and its path is nothing. Catches: a mount that serves
    a released tree until its lease ends."""
    var provider = SharedTrees(open_store(scratch("shared-released")))
    var mount = provider.copy()
    var built = small_tree()
    var at = at_one(fs_at("mount-provider/61/62/1"))
    var made = provider.create(built, at, None, False, 0)
    provider.release(made.placement, 1)
    assert_false(Bool(mount.placement(made.placement, 2)))
    assert_false(Bool(mount.mount_place("mount-provider/61/62/1", 2).id))
    assert_false(mount.mount_place("mount-provider/61/62/1", 2).above)
    assert_equal(mount.placement_count(), 0)


def test_a_refused_call_gives_the_lock_back() raises:
    """A create at a location inside another placement's is refused `OVERLAPS`, and
    a release of a placement the store does not hold is refused
    `UNKNOWN_PLACEMENT`, each with the store's own refusal; after each, a call
    through another copy is answered (it would wait for ever on a lock a
    refusal kept). Catches: a refusal that leaves the store locked, after which
    every lookup of the mount hangs."""
    var provider = SharedTrees(open_store(scratch("shared-refused")))
    var mount = provider.copy()
    var at = at_one(fs_at("mount-provider/61/62/2"))
    var made = provider.create(small_tree(), at, None, False, 0)
    var taken = _create_refusal(provider, small_tree(), at_one(fs_at("mount-provider/61/62/2/below")))
    assert_true(taken.value() == ErrorKind.OVERLAPS)
    assert_equal(mount.placement_count(), 1)
    provider.release(made.placement, 1)
    var unknown = _release_refusal(provider, made.placement, 2)
    assert_true(unknown.value() == ErrorKind.UNKNOWN_PLACEMENT)
    assert_equal(mount.placement_count(), 0)
    assert_equal(len(mount.fs_paths(3)), 0)


def test_a_store_is_taken_where_a_handle_is_wanted() raises:
    """A `TreeStore` given where a `SharedTrees` is wanted becomes the store of
    the handle: what it held before is what the handle answers. Catches: a
    conversion that opens or copies a second store."""
    var root = scratch("shared-taken")
    var store = open_store(root)
    var built = small_tree()
    _ = store.create(built, at_one(fs_at("jobs/7")), None, False, 0)
    var handle: SharedTrees = store^
    assert_equal(handle.placement_count(), 1)
    assert_equal(handle.root(), root)
    assert_true(Bool(handle.locate_fs("jobs/7", 1)))


def main() raises:
    test_a_placement_made_through_one_copy_is_found_through_another()
    test_a_release_through_one_copy_is_gone_from_every_copy()
    test_a_refused_call_gives_the_lock_back()
    test_a_store_is_taken_where_a_handle_is_wanted()
