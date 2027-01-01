# =============================================================================
# test_fs_readdir.mojo: listings of the tree core over the fixtures' tree
# store (the Rust release's crates/tierstore/src/server/treefs/core_tests.rs,
# `a_listing_has_the_dots_then_the_children_and_resumes_from_a_position`, and
# core/placed_tests.rs, core/placed_image_tests.rs). The tree store is a copy
# of crates/tierstore/tests/stored_formats/fixtures/tree_store, whose files and
# SHA-256 test_fs_lookup.mojo names.
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true

from tierstore_cache.tree_store_testing import small_tree

from tierstore_trees.fs_core import TREE_TTL_S, DirItem
from tierstore_trees.fs_ino import ROOT, TREES, ino_of
from tierstore_trees.fs_placed import dir_ino
from tierstore_trees.fs_testing import (
    FsCore,
    Listing,
    at_paths,
    attr_text,
    empty_core,
    fixture_core,
    found,
    namespace_text,
    place,
)

comptime T = TREE_TTL_S


def _listed(mut core: FsCore, ino: UInt64, offset: UInt64, most: Int = 1 << 20) raises -> Listing:
    """What a readdir of `ino` from `offset` gives to a listing that takes
    `most`."""
    var listing = Listing(most)
    core.readdir(ino, offset, listing)
    return listing^


def _refused(mut core: FsCore, ino: UInt64) -> String:
    """The errno a readdir of `ino` is refused with, or `listed`."""
    var listing = Listing()
    try:
        core.readdir(ino, 0, listing)
    except e:
        return String(e)
    return String("listed")


def _joined(names: List[String]) -> String:
    var out = String()
    for i in range(len(names)):
        if i > 0:
            out += " "
        out += names[i]
    return out^


def test_a_listing_has_the_dots_then_the_children_and_resumes_from_a_position() raises:
    """The root of `rec` lists `.`, `..`, then `bin cc empty.h lib su` in name
    order, each with the position after it (1, 2, then 3 to 7) and its entry;
    the `..` of a tree's root at a one-name location is the mount's root. A
    listing from position 4 resumes at `empty.h`; from 1 it has `..` first;
    from 7 and past the end it is empty. Catches: dots missing or doubled, a
    child repeated or skipped when the kernel resumes, or a `..` that leaves
    the mount."""
    var core = fixture_core("fs-list")
    var root = found(core, ROOT, "rec").attr.ino
    var all = _listed(core, root, 0)
    assert_equal(_joined(all.names()), ". .. bin cc empty.h lib su")
    for i in range(7):
        assert_equal(all.nexts[i], UInt64(i + 1))
    assert_equal(String(all.items[0].entry), attr_text(root, "dir", 0o755, 0, 3, T))
    assert_equal(String(all.items[1].entry), namespace_text(ROOT, 3))
    assert_equal(String(all.items[2].entry), attr_text(ino_of(1, 1), "dir", 0o1777, 0, 2, T))
    assert_equal(String(all.items[6].entry), attr_text(ino_of(1, 6), "file", 0o4755, 16, 1, T))
    assert_equal(_joined(_listed(core, root, 4).names()), "empty.h lib su")
    assert_equal(_listed(core, root, 4).nexts[0], 5)
    assert_equal(_joined(_listed(core, root, 1).names()), ".. bin cc empty.h lib su")
    assert_equal(_joined(_listed(core, root, 2).names()), "bin cc empty.h lib su")
    assert_equal(len(_listed(core, root, 7).items), 0)
    assert_equal(len(_listed(core, root, UInt64.MAX).items), 0)


def test_the_dots_of_a_directory_below_the_root_are_it_and_its_parent() raises:
    """`bin` of `rec` lists `.` (itself), `..` (the tree's root) and
    `a.txt`. Catches: a `..` of the wrong directory."""
    var core = fixture_core("fs-list-below")
    var root = found(core, ROOT, "rec").attr.ino
    var bin = _listed(core, ino_of(1, 1), 0)
    assert_equal(_joined(bin.names()), ". .. a.txt")
    assert_equal(bin.items[0].entry.attr.ino, ino_of(1, 1))
    assert_equal(String(bin.items[1].entry), attr_text(root, "dir", 0o755, 0, 3, T))


def test_a_listing_stops_when_the_sink_takes_no_more() raises:
    """A sink that takes 1, 2 or 3 entries gets exactly those, and is not
    asked again after it said no. Catches: a listing that keeps giving to a
    full buffer, whose entries the kernel would never see."""
    var core = fixture_core("fs-list-stop")
    var root = found(core, ROOT, "rec").attr.ino
    var cases = List[Tuple[UInt64, Int, String]]()
    cases.append((UInt64(0), 1, String(".")))
    cases.append((UInt64(0), 2, String(". ..")))
    cases.append((UInt64(0), 3, String(". .. bin")))
    cases.append((UInt64(3), 2, String("cc empty.h")))
    for i in range(len(cases)):
        var listing = _listed(core, root, cases[i][0], cases[i][1])
        assert_equal(_joined(listing.names()), cases[i][2])
        assert_equal(listing.past_full, 0)


def test_an_image_directory_lists_its_children_in_name_order() raises:
    """The root of `img` lists `bin include lib share tmp`, and `share` lists
    `doc.txt` with `..` the root. Catches: an image's children listed out of
    the list's order."""
    var core = fixture_core("fs-list-img")
    var root = found(core, ROOT, "img").attr.ino
    assert_equal(_joined(_listed(core, root, 0).names()), ". .. bin include lib share tmp")
    var share = _listed(core, ino_of(1, 4), 0)
    assert_equal(_joined(share.names()), ". .. doc.txt")
    assert_equal(share.items[1].entry.attr.ino, root)
    assert_equal(share.items[2].entry.attr.ino, ino_of(1, 8))


def test_what_is_not_a_directory_of_a_tree_is_not_listed() raises:
    """The namespace and a directory above a location are `EACCES`; a file
    and a link are `ENOTDIR`; an index past the tree is `ENOENT`. Catches: a
    listing of the namespace, which would show every placement of the node."""
    var core = fixture_core("fs-list-refused")
    _ = found(core, ROOT, "rec")
    assert_equal(_refused(core, ROOT), "EACCES")
    assert_equal(_refused(core, TREES), "EACCES")
    assert_equal(_refused(core, dir_ino("jobs")), "EACCES")
    assert_equal(_refused(core, ino_of(1, 3)), "ENOTDIR")
    assert_equal(_refused(core, ino_of(1, 5)), "ENOTDIR")
    assert_equal(_refused(core, ino_of(1, 99)), "ENOENT")


def test_one_tree_at_two_locations_has_two_roots_with_their_own_parents() raises:
    """A tree placed at `jobs/1/root` and `jobs/2/root` has two roots, of two
    numbers, and the `..` of each is its own directory above it; a file of
    each has another inode. Catches: two locations of one tree sharing a root
    whose `..` is wrong for one of them."""
    var core = empty_core("fs-two-roots")
    _ = place(core, small_tree(), at_paths("jobs/1/root", "jobs/2/root"))
    var one = found(core, dir_ino("jobs/1"), "root").attr.ino
    var two = found(core, dir_ino("jobs/2"), "root").attr.ino
    assert_true(one != two)
    assert_equal(_listed(core, one, 1).items[0].entry.attr.ino, dir_ino("jobs/1"))
    assert_equal(_listed(core, two, 1).items[0].entry.attr.ino, dir_ino("jobs/2"))
    assert_true(found(core, one, "zero").attr.ino != found(core, two, "zero").attr.ino)
    assert_equal(_joined(_listed(core, one, 2).names()), "bin empty lib link zero")


def test_a_listing_that_is_full_counts_the_entries_it_is_offered_past_its_most() raises:
    """A listing that takes one entry says it is full after the first and
    keeps nothing of the second, counting it as offered past the end. Catches:
    a listing that grows past what its reader can take."""
    var core = fixture_core("fs-list-full")
    var entry = found(core, ROOT, "rec")
    var listing = Listing(1)
    assert_false(listing.add(1, DirItem(".", entry.copy())))
    assert_equal(listing.past_full, 0)
    assert_false(listing.add(2, DirItem("..", entry.copy())))
    assert_equal(len(listing.items), 1)
    assert_equal(listing.past_full, 1)


def main() raises:
    test_a_listing_has_the_dots_then_the_children_and_resumes_from_a_position()
    test_the_dots_of_a_directory_below_the_root_are_it_and_its_parent()
    test_a_listing_stops_when_the_sink_takes_no_more()
    test_an_image_directory_lists_its_children_in_name_order()
    test_what_is_not_a_directory_of_a_tree_is_not_listed()
    test_one_tree_at_two_locations_has_two_roots_with_their_own_parents()
    test_a_listing_that_is_full_counts_the_entries_it_is_offered_past_its_most()
