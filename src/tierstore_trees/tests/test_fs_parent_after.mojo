# =============================================================================
# test_fs_parent_after.mojo: the two calls of the tree core that the NFS front
# asks and the FUSE adapter does not: the directory that holds an inode
# (`parent`, NFS's `..`) and the children of a directory above an inode
# (`readdir_after`, NFS's READDIRPLUS, whose cookie is the last inode the
# client saw). The Rust release's crates/tierstore/src/server/treefs/core/
# read_tests.rs, `readdir_after_lists_the_entries_above_an_inode` and the
# tests of `parent`, over the fixture tree of records at `rec` (the tree store
# test_fs_lookup.mojo names) and the small tree placed below directories.
# =============================================================================

from std.testing import assert_equal

from tierstore_cache.tree_store_testing import small_tree

from tierstore_trees.fs_core import FsErrno
from tierstore_trees.fs_ino import ROOT, TREES, ino_of
from tierstore_trees.fs_placed import dir_ino
from tierstore_trees.fs_testing import FsCore, Listing, at_paths, empty_core, fixture_core, found, place


def _after(mut core: FsCore, ino: UInt64, after: UInt64, most: Int = 1 << 20) raises -> Listing:
    """What `readdir_after` of `ino` above `after` gives to a listing that
    takes `most`."""
    var listing = Listing(most)
    core.readdir_after(ino, after, listing)
    return listing^


def _after_refused(mut core: FsCore, ino: UInt64) -> String:
    """The errno `readdir_after` of `ino` is refused with, or `listed`."""
    var listing = Listing()
    try:
        core.readdir_after(ino, 0, listing)
    except e:
        return String(e)
    return String("listed")


def _parent_said(mut core: FsCore, ino: UInt64) -> String:
    """The parent of `ino` as a number, or the errno it is refused with."""
    try:
        return String(core.parent(ino))
    except e:
        return String(e)


def _joined(names: List[String]) -> String:
    var out = String()
    for i in range(len(names)):
        if i > 0:
            out += " "
        out += names[i]
    return out^


def test_readdir_after_lists_the_children_above_an_inode_with_no_dots() raises:
    """The root of `rec` above 0 lists `bin cc empty.h lib su`, no `.` and no
    `..`, each given with its own inode, which ascend; above `bin`, or above
    the entry inside `bin` (numbered between `bin` and `cc`), it resumes at
    `cc`; above the last entry it is empty; a listing that takes 2 gets the
    first two; `bin` lists its own child. Catches: dots in an NFS listing, a
    resume that repeats or skips an entry when the cookie is an inode that
    is not a child, or a listing that does not stop when the sink is full."""
    var core = fixture_core("fs-after")
    var root = found(core, ROOT, "rec").attr.ino
    var all = _after(core, root, 0)
    assert_equal(_joined(all.names()), "bin cc empty.h lib su")
    for i in range(len(all.items)):
        assert_equal(all.nexts[i], all.items[i].entry.attr.ino, "each child is given with its inode")
        assert_equal(all.nexts[i], found(core, root, all.items[i].name).attr.ino)
        if i > 0:
            assert_equal(all.nexts[i] > all.nexts[i - 1], True, "the inodes of a directory's children ascend")
    var bin = found(core, root, "bin").attr.ino
    assert_equal(_joined(_after(core, root, bin).names()), "cc empty.h lib su")
    var inside = _after(core, bin, 0)
    assert_equal(len(inside.items), 1)
    var cc = found(core, root, "cc").attr.ino
    assert_equal(inside.nexts[0] > bin and inside.nexts[0] < cc, True, "bin's child is numbered between bin and cc")
    assert_equal(_joined(_after(core, root, inside.nexts[0]).names()), "cc empty.h lib su")
    var su = found(core, root, "su").attr.ino
    assert_equal(len(_after(core, root, su).items), 0)
    assert_equal(len(_after(core, root, su + 100).items), 0)
    assert_equal(_joined(_after(core, root, 0, 2).names()), "bin cc")
    assert_equal(String(_after(core, root, 0).items[1].entry.attr.ino), String(cc))


def test_readdir_after_is_refused_as_opendir_is() raises:
    """The mount's root, `trees/` and a directory above a location are
    `EACCES` (nobody lists the namespace); a file is `ENOTDIR`; a tree the
    table does not know is `ENOENT`. Catches: a listing of the namespace, or
    a file listed as an empty directory."""
    var core = fixture_core("fs-after-refused")
    var root = found(core, ROOT, "rec").attr.ino
    assert_equal(_after_refused(core, ROOT), "EACCES")
    assert_equal(_after_refused(core, TREES), "EACCES")
    assert_equal(_after_refused(core, dir_ino("jobs")), "EACCES")
    assert_equal(_after_refused(core, found(core, root, "cc").attr.ino), "ENOTDIR")
    assert_equal(_after_refused(core, ino_of(9, 0)), "ENOENT")
    assert_equal(_after_refused(core, root), "listed")


def test_parent_leads_up_through_a_tree_to_the_mount_root() raises:
    """The parent of the entry inside `bin` is `bin`, of `bin` the tree's
    root, of the root of `rec` (a one-name location) the mount's root; the
    parent of the mount's root and of `trees/` is the mount's root; another
    number of the namespace, an index the tree lacks and a tree the table
    does not know are `ENOENT`. Catches: a `..` that leaves the mount, or a
    stale number answered with a directory."""
    var core = fixture_core("fs-parent")
    var root = found(core, ROOT, "rec").attr.ino
    var bin = found(core, root, "bin").attr.ino
    var inside = _after(core, bin, 0).nexts[0]
    assert_equal(core.parent(inside), bin)
    assert_equal(core.parent(bin), root)
    assert_equal(core.parent(found(core, root, "su").attr.ino), root)
    assert_equal(core.parent(root), ROOT)
    assert_equal(core.parent(ROOT), ROOT)
    assert_equal(core.parent(TREES), ROOT)
    assert_equal(_parent_said(core, 3), "ENOENT")
    assert_equal(_parent_said(core, ino_of(1, 99)), "ENOENT")
    assert_equal(_parent_said(core, ino_of(9, 0)), "ENOENT")


def test_parent_of_a_tree_below_directories_is_the_directory_above_it() raises:
    """A tree placed at `jobs/1f3a/root`: the parent of its root is
    `jobs/1f3a`, of that `jobs`, of `jobs` the mount's root, also in a core
    that has not looked the directories up (the paths are found through the
    tree store's locations); a directory number above no location is
    `ENOENT`. Catches: a `..` of a placed tree that skips a directory, or
    one that is lost after a restart."""
    var core = empty_core("fs-parent-placed")
    _ = place(core, small_tree(), at_paths("jobs/1f3a/root"))
    var jobs = found(core, ROOT, "jobs").attr.ino
    var hash = found(core, jobs, "1f3a").attr.ino
    var root = found(core, hash, "root").attr.ino
    assert_equal(core.parent(root), hash)
    assert_equal(core.parent(hash), jobs)
    assert_equal(core.parent(jobs), ROOT)
    assert_equal(_parent_said(core, dir_ino("elsewhere")), "ENOENT")
    var fresh = empty_core("fs-parent-placed-fresh")
    _ = place(fresh, small_tree(), at_paths("jobs/1f3a/root"))
    assert_equal(fresh.parent(dir_ino("jobs/1f3a")), dir_ino("jobs"))
    assert_equal(fresh.parent(dir_ino("jobs")), ROOT)


def main() raises:
    test_readdir_after_lists_the_children_above_an_inode_with_no_dots()
    test_readdir_after_is_refused_as_opendir_is()
    test_parent_leads_up_through_a_tree_to_the_mount_root()
    test_parent_of_a_tree_below_directories_is_the_directory_above_it()
