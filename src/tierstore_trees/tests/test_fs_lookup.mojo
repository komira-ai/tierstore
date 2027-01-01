# =============================================================================
# test_fs_lookup.mojo: lookups, attributes and links of the tree core over the
# fixtures' tree store (the Rust release's crates/tierstore/src/server/treefs/
# core_tests.rs and core/placed_tests.rs, core/placed_image_tests.rs).
#
# The tree store is a copy of crates/tierstore/tests/stored_formats/fixtures/
# tree_store of this repository, staged by BUCK's `test_data`: its files and
# their SHA-256 are
#   trees/704da45d28e77b0205d40810455f478caa92ca0b7d31271b49c0794ae901d899/records
#     62e04372f7a4e50b9ae6b72457022d28dbfc18e22ab652bbe5fdc89c4342ba95
#   trees/704da45d28e77b0205d40810455f478caa92ca0b7d31271b49c0794ae901d899/sources
#     4dfe3555b306746916af69811961fdd19d61f28d390f174a6b39e8289ee1de59
#   trees/fec08016bb468cc39dc5155cada5ebfe6806cdb10b5d0cb58b7df724f6ac72dc/image
#     fec08016bb468cc39dc5155cada5ebfe6806cdb10b5d0cb58b7df724f6ac72dc
#   placements/1ea84a645b67ca2df9564c4d6b6401a8
#     678dd1437d64b53d1855feb043d52ab775f2b910d96e9cee714f61cd4f89dbe7
#   placements/d8471bc0cf711835fef56ba7a683f15e
#     90f35cd0a9dc2b6ff7c9c1c4a747377055c938c7117b51321c1dd6784d5e765f
# A tree of records (`bin/a.txt`, `cc`, `empty.h`, `lib -> bin`, `su`) placed
# at `rec`, and an image tree (`bin/cc`, `include/empty.h`, `lib -> bin`,
# `share/doc.txt`, `tmp`) placed at `img`, both for an hour from
# 1800000000000.
# =============================================================================

from std.os import remove
from std.testing import assert_equal, assert_false, assert_true

from tierstore_cache import PlacementId
from tierstore_cache.tree_files import image_path, tree_dir
from tierstore_cache.tree_store_testing import small_tree
from tstr_codec import TreeDigest

from tierstore_trees.fs_core import TREE_TTL_S
from tierstore_trees.fs_ino import ROOT, TREES, ino_of
from tierstore_trees.fs_placed import dir_ino, key_of
from tierstore_trees.fs_testing import (
    FIXTURE_END,
    REC_ID,
    at_paths,
    attr_text,
    empty_core,
    fixture_core,
    found,
    getattr_said,
    lookup_said,
    namespace_text,
    open_said,
    opendir_said,
    place,
    readlink_said,
)

comptime REC_TREE = "704da45d28e77b0205d40810455f478caa92ca0b7d31271b49c0794ae901d899"
comptime IMG_TREE = "fec08016bb468cc39dc5155cada5ebfe6806cdb10b5d0cb58b7df724f6ac72dc"
comptime T = TREE_TTL_S


def test_the_namespace_is_two_directories_nobody_lists() raises:
    """The root (3 links) and `trees/` (2) are directories 0711 of root with a
    time to keep of 0; `trees` is found in the root; neither can be opened
    for listing; another number of the namespace is not there. Catches: a
    namespace a user could list, or one the kernel keeps past a placement's
    end."""
    var core = empty_core("fs-namespace")
    assert_equal(getattr_said(core, ROOT), namespace_text(ROOT, 3))
    assert_equal(getattr_said(core, TREES), namespace_text(TREES, 2))
    assert_equal(lookup_said(core, ROOT, "trees"), namespace_text(TREES, 2))
    assert_equal(opendir_said(core, ROOT), "EACCES")
    assert_equal(opendir_said(core, TREES), "EACCES")
    assert_equal(getattr_said(core, ino_of(0, 7)), "ENOENT")
    assert_equal(lookup_said(core, ino_of(0, 7), "x"), "ENOENT")


def test_a_tree_of_records_is_found_at_its_location_with_its_modes() raises:
    """`rec` is the root of the fixture tree of records: number 1 of the
    table, its stored mode 0755, 3 links, a time to keep of 0; below it each
    entry has its stored mode (the set-id and sticky bits kept), its size (a
    link's is its target's length), its links, the owner of the mount and
    `TREE_TTL_S`, and its inode is the tree's number over its index in the
    flattened tree. Catches: a mode made up from the kind, set-id bits lost,
    a root the kernel keeps after the placement ends, or numbers that are not
    the flattened tree's."""
    var core = fixture_core("fs-rec")
    var root = ino_of(1, 0)
    assert_equal(lookup_said(core, ROOT, "rec"), attr_text(root, "dir", 0o755, 0, 3, 0))
    assert_equal(lookup_said(core, root, "bin"), attr_text(ino_of(1, 1), "dir", 0o1777, 0, 2, T))
    assert_equal(lookup_said(core, ino_of(1, 1), "a.txt"), attr_text(ino_of(1, 2), "file", 0o644, 3, 1, T))
    assert_equal(lookup_said(core, root, "cc"), attr_text(ino_of(1, 3), "file", 0o755, 1048576, 1, T))
    assert_equal(lookup_said(core, root, "empty.h"), attr_text(ino_of(1, 4), "file", 0o644, 0, 1, T))
    assert_equal(lookup_said(core, root, "lib"), attr_text(ino_of(1, 5), "symlink", 0o777, 3, 1, T))
    assert_equal(lookup_said(core, root, "su"), attr_text(ino_of(1, 6), "file", 0o4755, 16, 1, T))
    assert_equal(getattr_said(core, ino_of(1, 6)), attr_text(ino_of(1, 6), "file", 0o4755, 16, 1, T))
    assert_equal(getattr_said(core, root), attr_text(root, "dir", 0o755, 0, 3, T))
    var key = key_of(PlacementId.parse(REC_ID).value(), "rec")
    assert_equal(core.table().find(key).value(), 1)
    assert_equal(core.trees_in_memory(), 1)
    # A second lookup of the location keeps the tree and its number.
    assert_equal(lookup_said(core, ROOT, "rec"), attr_text(root, "dir", 0o755, 0, 3, 0))
    assert_equal(core.table().given(), 1)


def test_an_image_tree_is_found_at_its_location_with_the_modes_as_stored() raises:
    """`img` is the root of the fixture image tree: 2 links and one for each
    of its four subdirectories, and each entry is numbered by its place in
    the list (breadth first: `bin`, `include`, `lib`, `share`, `tmp`, then
    `bin/cc`, `include/empty.h`, `share/doc.txt`), with its stored mode and
    size. Catches: an image numbered otherwise than its list, or the sticky
    bit of `tmp` lost."""
    var core = fixture_core("fs-img")
    _ = found(core, ROOT, "rec")
    var root = ino_of(2, 0)
    assert_equal(lookup_said(core, ROOT, "img"), attr_text(root, "dir", 0o755, 0, 6, 0))
    assert_equal(lookup_said(core, root, "bin"), attr_text(ino_of(2, 1), "dir", 0o755, 0, 2, T))
    assert_equal(lookup_said(core, root, "lib"), attr_text(ino_of(2, 3), "symlink", 0o777, 3, 1, T))
    assert_equal(lookup_said(core, root, "tmp"), attr_text(ino_of(2, 5), "dir", 0o1777, 0, 2, T))
    assert_equal(lookup_said(core, ino_of(2, 1), "cc"), attr_text(ino_of(2, 6), "file", 0o755, 1048576, 1, T))
    assert_equal(lookup_said(core, ino_of(2, 2), "empty.h"), attr_text(ino_of(2, 7), "file", 0o644, 0, 1, T))
    assert_equal(lookup_said(core, ino_of(2, 4), "doc.txt"), attr_text(ino_of(2, 8), "file", 0o644, 12, 1, T))
    assert_equal(readlink_said(core, ino_of(2, 3)), "bin")


def test_an_absent_name_is_a_cached_absence_and_a_bad_parent_is_an_error() raises:
    """A name a directory of a tree does not have is absent for
    `TREE_TTL_S`; a name in a file is `ENOTDIR`; an index past the tree and
    a tree number the table never gave are `ENOENT`. Catches: an absence the
    kernel asks again for every time, or a lookup in a file that answers."""
    var core = fixture_core("fs-absent")
    var root = found(core, ROOT, "rec").attr.ino
    assert_equal(lookup_said(core, root, "zz"), String("absent ttl ", T))
    assert_equal(lookup_said(core, ino_of(1, 3), "x"), "ENOTDIR")
    assert_equal(lookup_said(core, ino_of(1, 99), "x"), "ENOENT")
    assert_equal(getattr_said(core, ino_of(1, 99)), "ENOENT")
    assert_equal(getattr_said(core, ino_of(9, 0)), "ENOENT")
    assert_equal(lookup_said(core, ino_of(9, 0), "x"), "ENOENT")


def test_a_link_says_its_target_and_nothing_else_does() raises:
    """`lib` says `bin`; a file, a directory, the namespace and an index past
    the tree are not links. Catches: a readlink that answers for a file."""
    var core = fixture_core("fs-link")
    _ = found(core, ROOT, "rec")
    assert_equal(readlink_said(core, ino_of(1, 5)), "bin")
    assert_equal(readlink_said(core, ino_of(1, 3)), "EINVAL")
    assert_equal(readlink_said(core, ino_of(1, 1)), "EINVAL")
    assert_equal(readlink_said(core, ROOT), "EINVAL")
    assert_equal(readlink_said(core, dir_ino("jobs")), "EINVAL")
    assert_equal(readlink_said(core, ino_of(1, 99)), "ENOENT")


def test_a_name_that_is_no_location_is_not_found() raises:
    """In the root: a name no placement is at, a path inside a location, a
    name with a newline, `views` and `put` are `ENOENT`; a name in `trees/`
    is `ENOENT`, a placed tree's key and the digest of a tree the store holds
    included (the trees of records of `trees/` are read through the read
    path of a later step). Catches: a placed tree reachable under `trees/`,
    or a lookup of a name no location can have that asks the tree store."""
    var core = fixture_core("fs-no-location")
    for name in [String("nothing"), String("rec/bin"), String("re\nc"), String("views"), String("put")]:
        assert_equal(lookup_said(core, ROOT, name), "ENOENT", name)
    var key = key_of(PlacementId.parse(REC_ID).value(), "rec")
    assert_equal(lookup_said(core, TREES, key.hex()), "ENOENT")
    assert_equal(lookup_said(core, TREES, String(REC_TREE)), "ENOENT")
    assert_equal(lookup_said(core, dir_ino("jobs"), "1f3a"), "ENOENT")
    assert_equal(core.table().given(), 0)


def test_directories_above_a_location_are_namespace_directories_up_to_the_root() raises:
    """A tree placed at `jobs/1/root` is reached through `jobs` and `jobs/1`,
    each a namespace directory (0711, 2 links, a time to keep of 0) that
    cannot be listed, opened, read as a link, and whose attributes are the
    namespace's; the tree's root has a time to keep of 0; `job`, `jobs/2`
    and `jobs/1/roo` are not there. Catches: a directory above a location the
    kernel keeps after the placement ends, or one found by a prefix of
    letters and not of names."""
    var core = empty_core("fs-above")
    _ = place(core, small_tree(), at_paths("jobs/1/root"))
    var jobs = dir_ino("jobs")
    var one = dir_ino("jobs/1")
    assert_equal(lookup_said(core, ROOT, "jobs"), namespace_text(jobs, 2))
    assert_equal(lookup_said(core, jobs, "1"), namespace_text(one, 2))
    var root = found(core, one, "root")
    assert_equal(root.ttl_s, 0)
    assert_equal(root.attr.ino, ino_of(1, 0))
    for ino in [jobs, one]:
        assert_equal(opendir_said(core, ino), "EACCES")
        assert_equal(open_said(core, ino), "EISDIR")
        assert_equal(readlink_said(core, ino), "EINVAL")
        assert_equal(getattr_said(core, ino), namespace_text(ino, 2))
    assert_equal(lookup_said(core, ROOT, "job"), "ENOENT")
    assert_equal(lookup_said(core, jobs, "2"), "ENOENT")
    assert_equal(lookup_said(core, one, "roo"), "ENOENT")


def test_placed_directories_are_found_by_number_without_a_lookup_of_their_names() raises:
    """A core that never looked up `jobs` or `jobs/1` (as after a restart of
    the process, whose kernel still has their numbers) finds `root` in
    `jobs/1` through the tree store's locations; a directory number above no
    location is a namespace directory with nothing in it. Catches: a lookup
    by a directory number that works only after a lookup of its name."""
    var core = empty_core("fs-by-number")
    _ = place(core, small_tree(), at_paths("jobs/1/root"))
    var root = found(core, dir_ino("jobs/1"), "root")
    assert_equal(root.attr.ino, ino_of(1, 0))
    assert_equal(lookup_said(core, dir_ino("jobs"), "1"), namespace_text(dir_ino("jobs/1"), 2))
    assert_equal(lookup_said(core, dir_ino("elsewhere"), "x"), "ENOENT")
    assert_equal(getattr_said(core, dir_ino("elsewhere")), namespace_text(dir_ino("elsewhere"), 2))


def test_a_placement_that_ends_stops_resolving_and_its_tree_leaves_memory() raises:
    """At the end of the fixture leases `rec` is not found; the tree already
    in memory still answers until another tree is read, which drops it; then
    its numbers are `ENOENT`. Catches: a released tree served forever from
    memory, or trees in memory that grow with every placement there ever
    was."""
    var core = fixture_core("fs-ends")
    _ = found(core, ROOT, "rec")
    core.ticks().now = FIXTURE_END
    assert_equal(lookup_said(core, ROOT, "rec"), "ENOENT")
    assert_equal(lookup_said(core, ROOT, "img"), "ENOENT")
    assert_equal(getattr_said(core, ino_of(1, 3)), attr_text(ino_of(1, 3), "file", 0o755, 1048576, 1, T))
    _ = place(core, small_tree(), at_paths("later"))
    _ = found(core, ROOT, "later")
    assert_equal(core.trees_in_memory(), 1)
    assert_equal(getattr_said(core, ino_of(1, 3)), "ENOENT")


def test_a_tree_that_does_not_read_is_an_io_error_and_takes_no_number() raises:
    """With the records of the fixture tree of records gone, `rec` is `EIO`;
    with the image file gone, `img` is `ENOENT` (the tree went with its
    placement); with the image file not a list, `EIO`. None of them takes a
    number. Catches: a damaged tree served as an empty one, or a number given
    to a tree no lookup can read."""
    var core = fixture_core("fs-damaged")
    var root = core.trees().root()
    remove(String(tree_dir(root, TreeDigest.from_hex(REC_TREE)), "/records"))
    assert_equal(lookup_said(core, ROOT, "rec"), "EIO")
    var image = image_path(root, TreeDigest.from_hex(IMG_TREE))
    var bytes = List[UInt8]()
    bytes.extend(String("not a list").as_bytes())
    var file = open(image, "w")
    file.write_bytes(Span(bytes))
    file^.close()
    assert_equal(lookup_said(core, ROOT, "img"), "EIO")
    remove(image)
    assert_equal(lookup_said(core, ROOT, "img"), "ENOENT")
    assert_equal(core.table().given(), 0)
    assert_equal(core.trees_in_memory(), 0)


def test_a_number_that_is_no_placed_tree_is_no_entry_and_an_unreadable_table_is_an_io_error() raises:
    """A number the table gave a digest that is no placement key is
    `ENOENT`; a number whose record cannot be read from the table's file is
    `EIO`. Catches: a table read that fails taken for a tree that is gone."""
    var core = empty_core("fs-table-numbers")
    var number = core.table().number_of(TreeDigest.of(String("x").as_bytes()))
    assert_equal(getattr_said(core, ino_of(number, 0)), "ENOENT")
    var path = core.table().path()
    var header = List[UInt8](length=16, fill=UInt8(0))
    var file = open(path, "w")
    file.write_bytes(Span(header))
    file^.close()
    assert_equal(getattr_said(core, ino_of(number, 0)), "EIO")


def main() raises:
    test_the_namespace_is_two_directories_nobody_lists()
    test_a_tree_of_records_is_found_at_its_location_with_its_modes()
    test_an_image_tree_is_found_at_its_location_with_the_modes_as_stored()
    test_an_absent_name_is_a_cached_absence_and_a_bad_parent_is_an_error()
    test_a_link_says_its_target_and_nothing_else_does()
    test_a_name_that_is_no_location_is_not_found()
    test_directories_above_a_location_are_namespace_directories_up_to_the_root()
    test_placed_directories_are_found_by_number_without_a_lookup_of_their_names()
    test_a_placement_that_ends_stops_resolving_and_its_tree_leaves_memory()
    test_a_tree_that_does_not_read_is_an_io_error_and_takes_no_number()
    test_a_number_that_is_no_placed_tree_is_no_entry_and_an_unreadable_table_is_an_io_error()
