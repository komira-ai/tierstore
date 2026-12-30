# =============================================================================
# test_fs_tree.mojo: a tree of the mount made from what the node's tree store
# gives: a flattened tree of records, checked, or the image of a version 2
# list (the Rust release's crates/tierstore/src/server/treefs/tree_tests.rs and
# the `tree_of` tests of core/placed_flat_tests.rs).
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true

from tierstore_cache import FlatEntry, FlatKind, FlatTree, PlacementId
from tstr_codec import BlobSource, TreeDigest
from tstree_codec import ListEntry, TreeList, encode_v2

from tierstore_trees.fs_tree import FsTree, tree_of_flat, tree_of_image

comptime HEX = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"


def _flat(var entries: List[FlatEntry], packs: Int = 2) -> FlatTree:
    """A flattened tree at `a/b` of `entries`, with the packs `p0`, `p1`, ...
    up to `packs`."""
    var paths = List[String]()
    paths.append("a/b")
    var names = List[String]()
    for i in range(packs):
        names.append(String("p", i))
    return FlatTree(paths^, names^, entries^)


def _root_and_d() -> List[FlatEntry]:
    """A root (0755) and its directory `d` (0700)."""
    var out = List[FlatEntry]()
    out.append(FlatEntry(None, "", 0o755, FlatKind.DIR))
    out.append(FlatEntry(UInt32(0), "d", 0o700, FlatKind.DIR))
    return out^


def _refused(flat: FlatTree) -> String:
    """The refusal of `flat` at `a/b`."""
    try:
        _ = tree_of_flat(flat, "a/b")
    except e:
        return String(e)
    return String("the tree was accepted")


def test_a_well_formed_flat_tree_becomes_a_tree_with_modes_and_its_location() raises:
    """A root, `d` (0700) and `d/f` (0755, 5 bytes, pack 1 at 7) make a tree of
    three entries at `a/b` whose entries keep their stored modes, kinds,
    digest and source, found by name below their directories. Catches: a mode
    made up from the kind, a pack taken by the wrong place, or a lost
    location."""
    var entries = _root_and_d()
    entries.append(
        FlatEntry(UInt32(1), "f", 0o755, FlatKind.FILE, size=5, sha256=String(HEX), pack=UInt32(1), offset=7)
    )
    var tree = tree_of_flat(_flat(entries^), "a/b")
    assert_equal(tree.len(), 3)
    assert_equal(tree.location(), "a/b")
    assert_equal(tree.entry(0).mode, 0o755)
    assert_equal(tree.entry(1).mode, 0o700)
    assert_equal(tree.entry(2).mode, 0o755)
    assert_false(tree.has(3))
    assert_equal(tree.child(0, "d").value(), 1)
    assert_equal(tree.child(1, "f").value(), 2)
    assert_true(tree.kind(0) == FlatKind.DIR)
    var f = tree.entry(2)
    assert_true(f.kind == FlatKind.FILE)
    assert_equal(f.sha256.hex(), String(HEX))
    assert_equal(f.size, 5)
    assert_true(f.has_source)
    assert_equal(f.pack, "p1")
    assert_equal(f.offset, 7)


def test_files_without_exec_bits_empty_files_and_links_are_read_as_they_are() raises:
    """An empty file without a pack has no source, a link keeps its target
    and its mode 0777, a file of a pack has its source. Catches: an empty
    file given a source, or a link that loses its target."""
    var entries = List[FlatEntry]()
    entries.append(FlatEntry(None, "", 0o755, FlatKind.DIR))
    entries.append(FlatEntry(UInt32(0), "e", 0o644, FlatKind.FILE, size=0, sha256=String(HEX)))
    entries.append(FlatEntry(UInt32(0), "l", 0o777, FlatKind.SYMLINK, target=String("e")))
    entries.append(
        FlatEntry(UInt32(0), "p", 0o644, FlatKind.FILE, size=3, sha256=String(HEX), pack=UInt32(0), offset=0)
    )
    var tree = tree_of_flat(_flat(entries^, 1), "a/b")
    assert_false(tree.entry(1).has_source)
    assert_equal(tree.entry(1).size, 0)
    assert_equal(tree.entry(2).target, "e")
    assert_equal(tree.entry(2).mode, 0o777)
    assert_true(tree.kind(2) == FlatKind.SYMLINK)
    assert_true(tree.entry(3).has_source)
    assert_equal(tree.entry(3).pack, "p0")


def test_a_flat_tree_with_no_root_is_refused_naming_its_path() raises:
    """No entries is `no root`; a file first, or a root that names a parent,
    is an entry not below a directory before it; each names `a/b`. Catches: a
    tree with no root taken, which every lookup in it would index past."""
    assert_equal(_refused(_flat(List[FlatEntry]())), "the flattened tree at a/b is damaged: no root")
    var file_root = List[FlatEntry]()
    file_root.append(FlatEntry(None, "", 0o644, FlatKind.FILE, size=0, sha256=String(HEX)))
    assert_equal(
        _refused(_flat(file_root^)), "the flattened tree at a/b is damaged: an entry is not below a directory before it"
    )
    var held_root = List[FlatEntry]()
    held_root.append(FlatEntry(UInt32(0), "", 0o755, FlatKind.DIR))
    assert_equal(
        _refused(_flat(held_root^)), "the flattened tree at a/b is damaged: an entry is not below a directory before it"
    )


def test_an_entry_that_is_not_below_a_directory_before_it_is_refused() raises:
    """An entry whose parent comes after it, is itself, is a file, or that has
    no parent, is refused naming `a/b`. Catches: a tree whose walk up from an
    entry does not end at the root."""
    var parents = List[Optional[UInt32]]()
    parents.append(Optional(UInt32(3)))
    parents.append(Optional(UInt32(2)))
    parents.append(Optional(UInt32(1)))
    parents.append(None)
    for i in range(len(parents)):
        var entries = List[FlatEntry]()
        entries.append(FlatEntry(None, "", 0o755, FlatKind.DIR))
        entries.append(FlatEntry(UInt32(0), "f", 0o644, FlatKind.FILE, size=0, sha256=String(HEX)))
        entries.append(FlatEntry(parents[i], "x", 0o644, FlatKind.FILE, size=0, sha256=String(HEX)))
        assert_equal(
            _refused(_flat(entries^)),
            "the flattened tree at a/b is damaged: an entry is not below a directory before it",
        )


def test_a_flat_tree_of_more_entries_than_the_mount_numbers_is_refused() raises:
    """A tree of three entries is refused `too many entries` where the most is
    two, and taken where it is three. Catches: a tree whose indices run past
    the 24 bits of an inode number's index."""
    var entries = _root_and_d()
    entries.append(FlatEntry(UInt32(1), "e", 0o700, FlatKind.DIR))
    var flat = _flat(entries^)
    var said = String("taken")
    try:
        _ = tree_of_flat(flat, "a/b", 2)
    except e:
        said = String(e)
    assert_equal(said, "the flattened tree at a/b is damaged: too many entries")
    assert_equal(tree_of_flat(flat, "a/b", 3).len(), 3)


def test_a_file_with_an_unknown_pack_or_a_bad_digest_is_refused() raises:
    """A file naming the pack past the list is `a pack`; a digest `xyz` or in
    upper case is `a digest`. Catches: a read that indexes past the packs, or
    a digest the cache cannot name taken."""
    var past = _root_and_d()
    past.append(FlatEntry(UInt32(1), "f", 0o644, FlatKind.FILE, size=1, sha256=String(HEX), pack=UInt32(2)))
    assert_equal(_refused(_flat(past^)), "the flattened tree at a/b is damaged: a pack")
    for digest in [String("xyz"), String(HEX).upper()]:
        var bad = _root_and_d()
        bad.append(FlatEntry(UInt32(1), "f", 0o644, FlatKind.FILE, size=1, sha256=digest, pack=UInt32(0)))
        assert_equal(_refused(_flat(bad^)), "the flattened tree at a/b is damaged: a digest")


def test_children_are_found_by_name_and_a_directory_links_its_subdirectories() raises:
    """In a root of `a/` `b` `c/` `d` (in name order), each child is found by
    its name and nothing else is: a missing name, a name looked for in a file,
    the root's own empty name; the root has 2 links and one for each
    subdirectory, a directory with none has 2, and a tree of a root alone has
    no children. Catches: a search that misses the first or last child, or a
    link count that counts files."""
    var entries = List[FlatEntry]()
    entries.append(FlatEntry(None, "", 0o755, FlatKind.DIR))
    entries.append(FlatEntry(UInt32(0), "a", 0o755, FlatKind.DIR))
    entries.append(FlatEntry(UInt32(0), "b", 0o644, FlatKind.FILE, size=0, sha256=String(HEX)))
    entries.append(FlatEntry(UInt32(0), "c", 0o755, FlatKind.DIR))
    entries.append(FlatEntry(UInt32(0), "d", 0o777, FlatKind.SYMLINK, target=String("b")))
    entries.append(FlatEntry(UInt32(1), "x", 0o644, FlatKind.FILE, size=0, sha256=String(HEX)))
    var tree = tree_of_flat(_flat(entries^), "t")
    var names = ["a", "b", "c", "d"]
    for i in range(4):
        assert_equal(tree.child(0, names[i]).value(), UInt32(i + 1))
        assert_equal(tree.kid(0, i), UInt32(i + 1))
    assert_equal(tree.child_count(0), 4)
    assert_equal(tree.child(1, "x").value(), 5)
    assert_false(Bool(tree.child(0, "e")))
    assert_false(Bool(tree.child(0, "")))
    assert_false(Bool(tree.child(0, "x")))
    assert_false(Bool(tree.child(2, "x")))
    assert_equal(tree.links(0), 4)
    assert_equal(tree.links(1), 2)
    assert_equal(tree.links(3), 2)
    var alone = List[FlatEntry]()
    alone.append(FlatEntry(None, "", 0o755, FlatKind.DIR))
    var root_only = tree_of_flat(_flat(alone^), "t")
    assert_equal(root_only.child_count(0), 0)
    assert_equal(root_only.links(0), 2)


def test_an_image_becomes_a_tree_numbered_by_its_place_in_the_list() raises:
    """The version 2 list of `bin/cc` (0755, a source), `e` (empty) and `l ->
    bin` is a tree whose entries are numbered breadth first from the root as
    the list lays them out, with their stored modes, sources and targets, at
    its location; bytes that are no list are refused naming the location.
    Catches: an image read with other numbers than the list's, which the
    inodes the kernel keeps would then point past."""
    var list = List[ListEntry]()
    var cc = TreeDigest.of(String("cc").as_bytes())
    list.append(ListEntry.file("bin/cc", 0o755, 2, BlobSource(String("p"), 9), cc))
    list.append(ListEntry.file("e", 0o600, 0, None, TreeDigest.of(String("").as_bytes())))
    list.append(ListEntry.symlink("l", "bin"))
    var bytes = encode_v2(TreeList(list^))
    var tree = tree_of_image(bytes, "img")
    assert_equal(tree.len(), 5)
    assert_equal(tree.location(), "img")
    var bin = tree.child(0, "bin").value()
    assert_equal(bin, 1)
    assert_equal(tree.child(0, "e").value(), 2)
    assert_equal(tree.child(0, "l").value(), 3)
    assert_equal(tree.child(bin, "cc").value(), 4)
    var file = tree.entry(4)
    assert_equal(file.mode, 0o755)
    assert_equal(file.size, 2)
    assert_true(file.sha256 == cc)
    assert_equal(file.pack, "p")
    assert_equal(file.offset, 9)
    assert_equal(tree.entry(2).mode, 0o600)
    assert_false(tree.entry(2).has_source)
    assert_equal(tree.entry(3).target, "bin")
    assert_equal(tree.links(0), 3)
    var junk = List[UInt8]()
    junk.extend(String("not a list").as_bytes())
    var said = String("read")
    try:
        _ = tree_of_image(junk, "img")
    except e:
        said = String(e)
    assert_true(said.startswith("the image at img: "), said)


def test_an_id_that_is_not_thirty_two_lower_case_hex_digits_is_no_placement() raises:
    """Upper case, 31 or 33 digits, a `g` and nothing are no placement ids, so
    they have no key (the key is made only of a parsed id). Catches: a key
    made of an id the tree store cannot name."""
    for text in [
        String("0123456789ABCDEF0123456789ABCDEF"),
        String("0123456789abcdef0123456789abcde"),
        String("0123456789abcdef0123456789abcdef0"),
        String("0123456789abcdef0123456789abcdeg"),
        String(""),
    ]:
        assert_false(Bool(PlacementId.parse(text)), text)


def main() raises:
    test_a_well_formed_flat_tree_becomes_a_tree_with_modes_and_its_location()
    test_files_without_exec_bits_empty_files_and_links_are_read_as_they_are()
    test_a_flat_tree_with_no_root_is_refused_naming_its_path()
    test_an_entry_that_is_not_below_a_directory_before_it_is_refused()
    test_a_flat_tree_of_more_entries_than_the_mount_numbers_is_refused()
    test_a_file_with_an_unknown_pack_or_a_bad_digest_is_refused()
    test_children_are_found_by_name_and_a_directory_links_its_subdirectories()
    test_an_image_becomes_a_tree_numbered_by_its_place_in_the_list()
    test_an_id_that_is_not_thirty_two_lower_case_hex_digits_is_no_placement()
