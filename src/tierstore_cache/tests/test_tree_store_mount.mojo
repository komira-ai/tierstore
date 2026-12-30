# =============================================================================
# test_tree_store_mount.mojo: what the tree store tells the mount: where a
# path under the mount is (`mount_place`) and the tree of a placement
# (`mount_tree`), flattened if it is a tree of records (the Rust release's
# crates/tierstore/src/server/local_cache/trees/flat_tests.rs, and
# read_tests.rs for a damaged tree).
#
# The fixture case opens a copy of crates/tierstore/tests/stored_formats/
# fixtures/tree_store of this repository (staged by BUCK's `test_data`; the
# SHA-256 of its files are named in src/tierstore_trees/tests/test_fs_lookup.mojo)
# and holds the flattening of its tree of records to the entries the Rust
# release gives.
# =============================================================================

from std.os import remove
from std.testing import assert_equal, assert_false, assert_true

from tstr_codec import NewEntry, TreeDigest

from tierstore_cache.tree_files import tree_dir
from tierstore_cache.tree_location import PlacementId
from tierstore_cache.tree_mount import FlatKind, FlatTree, MountErrorKind, flatten
from tierstore_cache.tree_state import make_directory, read_file, write_file
from tierstore_cache.tree_store import TreeStore
from tierstore_cache.tree_store_testing import (
    PACK,
    at_one,
    at_two,
    built_of,
    fs_at,
    open_store,
    put,
    s3_at,
    scratch,
    small_tree,
)

comptime FIXTURES = "crates/tierstore/tests/stored_formats/fixtures/"
comptime NOW: UInt64 = 1_800_000_001_000
comptime REC_TREE = "704da45d28e77b0205d40810455f478caa92ca0b7d31271b49c0794ae901d899"
comptime IMG_TREE = "fec08016bb468cc39dc5155cada5ebfe6806cdb10b5d0cb58b7df724f6ac72dc"
comptime ID_REC = "1ea84a645b67ca2df9564c4d6b6401a8"
comptime ID_IMG = "d8471bc0cf711835fef56ba7a683f15e"


def _rep(pair: String, count: Int) -> String:
    var out = String()
    for _ in range(count):
        out += pair
    return out^


def _id(text: String) -> PlacementId:
    return PlacementId.parse(text).value().copy()


def _copy_fixtures(into: String) raises:
    var files = List[String]()
    files.append(String("trees/", REC_TREE, "/records"))
    files.append(String("trees/", REC_TREE, "/sources"))
    files.append(String("trees/", IMG_TREE, "/image"))
    files.append(String("placements/", ID_REC))
    files.append(String("placements/", ID_IMG))
    make_directory(String(into, "/trees/", REC_TREE))
    make_directory(String(into, "/trees/", IMG_TREE))
    make_directory(String(into, "/placements"))
    for i in range(len(files)):
        var bytes = read_file(String(FIXTURES, "tree_store/", files[i]))
        write_file(String(into, "/", files[i]), Span(bytes))


def _entry_text(flat: FlatTree, i: Int) -> String:
    """An entry of `flat` in words: parent, name, mode, kind, and a file's
    size, digest, pack and offset, or a link's target."""
    var e = flat.entries[i].copy()
    var out = String(String(e.parent.value()) if e.parent else String("-"), " ", e.name, " ", e.mode, " ", e.kind)
    if e.kind == FlatKind.FILE:
        out += String(" ", e.size, " ", e.sha256, " ", String(e.pack.value()) if e.pack else String("-"), " ", e.offset)
    elif e.kind == FlatKind.SYMLINK:
        out += String(" -> ", e.target)
    return out^


def _flat(mut store: TreeStore, id: PlacementId, now: UInt64) raises -> FlatTree:
    var tree = store.mount_tree(id, now)
    assert_false(Bool(tree.image))
    return tree.flat.take()


def _refusal(store: TreeStore, id: PlacementId, now: UInt64) -> String:
    """`<kind>: <message>` of the refusal of the tree of `id`, or `given`."""
    try:
        _ = store.mount_tree(id, now)
    except e:
        return String(e.kind, ": ", e)
    return String("given")


def test_the_fixture_tree_of_records_flattens_as_the_rust_release_flattens_it() raises:
    """The fixture tree of records at `rec` (its S3 location not listed)
    flattens to the root, `bin` (01777), `bin/a.txt`, `cc`, `empty.h`, `lib ->
    bin` and `su` (04755), depth first in name order, with the packs in the
    order their files are first met; the image tree at `img` is given by its
    digest, unread. Catches: a flattening in another order (whose indices the
    mount's inode numbers are), a pack listed twice, or a mode lost."""
    var root = scratch("mount-fixture")
    _copy_fixtures(root)
    var store = open_store(root, NOW)
    var flat = _flat(store, _id(ID_REC), NOW)
    assert_equal(len(flat.paths), 1)
    assert_equal(flat.paths[0], "rec")
    assert_equal(len(flat.packs), 3)
    assert_equal(flat.packs[0], String("cas/l/", "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"))
    assert_equal(flat.packs[1], String("cas/l/", _rep("22", 32)))
    assert_equal(flat.packs[2], "cas/d/n7/b2/0000000000000041")
    var want = List[String]()
    want.append(String("- ", " ", 0o755, " dir"))
    want.append(String("0 bin ", 0o1777, " dir"))
    want.append(
        String("1 a.txt ", 0o644, " file 3 ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad 0 0")
    )
    want.append(String("0 cc ", 0o755, " file 1048576 ", _rep("22", 32), " 1 0"))
    want.append(
        String("0 empty.h ", 0o644, " file 0 e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 - 0")
    )
    want.append(String("0 lib ", 0o777, " symlink -> bin"))
    want.append(String("0 su ", 0o4755, " file 16 ", _rep("33", 32), " 2 524288"))
    assert_equal(len(flat.entries), len(want))
    for i in range(len(want)):
        assert_equal(_entry_text(flat, i), want[i])
    var image = store.mount_tree(_id(ID_IMG), NOW)
    assert_equal(image.image.value().hex(), String(IMG_TREE))
    assert_false(Bool(image.flat))
    assert_equal(image.paths[0], "img")
    assert_equal(String(store.mount_place("rec", NOW)), String("placement ", ID_REC))
    assert_equal(String(store.mount_place("img", NOW)), String("placement ", ID_IMG))
    assert_equal(String(store.mount_place("rec/bin", NOW)), "nothing")


def test_a_placement_is_flattened_root_first_and_depth_first_in_name_order() raises:
    """The small tree at `jobs/1/root` (and the S3 prefix `jobs/1/root/`)
    flattens to the root, `bin` with `other` and `tool` (04755), `empty`,
    `lib` with `deep` with `data`, `link -> bin/tool` and the empty `zero`
    with no pack, every other file of the one pack at its offset. Catches: a
    directory's children taken out of name order, or an empty file given a
    pack."""
    var store = open_store(scratch("mount-small"))
    var made = put(store, small_tree(), at_two(fs_at("jobs/1/root"), s3_at("jobs/1/root/")))
    var flat = _flat(store, made.placement, 0)
    assert_equal(len(flat.paths), 1)
    assert_equal(flat.paths[0], "jobs/1/root")
    assert_equal(len(flat.packs), 1)
    assert_equal(flat.packs[0], String(PACK))
    var names = List[String]()
    for i in range(len(flat.entries)):
        names.append(String(flat.entries[i].name, ":", String(flat.entries[i].parent.value()) if flat.entries[i].parent else String("-")))
    var joined = String()
    for i in range(len(names)):
        joined += String(names[i], " ")
    assert_equal(joined, ":- bin:0 other:1 tool:1 empty:0 lib:0 deep:5 data:6 link:0 zero:0 ")
    assert_equal(flat.entries[3].mode, 0o4755)
    assert_equal(flat.entries[3].offset, 0)
    assert_equal(flat.entries[2].offset, 1000)
    assert_equal(flat.entries[7].offset, 3000)
    assert_equal(flat.entries[8].target, "bin/tool")
    assert_false(Bool(flat.entries[9].pack))
    assert_equal(flat.entries[9].size, 0)


def test_a_child_tree_held_twice_is_listed_at_both_places() raises:
    """A tree holding the small tree by digest as `a` and as `b` lists its
    entries below each, and its pack once. Catches: a closure tree read only
    the first time it is met, or packs listed once per place."""
    var store = open_store(scratch("mount-twice"))
    var base = put(store, small_tree(), at_one(fs_at("base")))
    var entries = List[NewEntry]()
    entries.append(NewEntry.tree("a", base.tree))
    entries.append(NewEntry.tree("b", base.tree))
    var made = put(store, built_of(entries), at_one(fs_at("both")))
    var flat = _flat(store, made.placement, 0)
    assert_equal(len(flat.entries), 1 + 2 * 10)
    assert_equal(flat.entries[1].name, "a")
    assert_equal(flat.entries[11].name, "b")
    assert_equal(flat.entries[12].name, "bin")
    assert_equal(flat.entries[12].parent.value(), 11)
    assert_equal(len(flat.packs), 1)


def test_a_path_is_the_placement_above_it_or_nothing() raises:
    """`jobs/1/root` is the placement, `jobs` and `jobs/1` are above it, and
    `job`, `jobs/2`, `jobs/1/roo`, `jobs/1/rootx`, a path inside the location
    and `other` are nothing; an S3 location makes no directory; a released
    placement is nothing, and so are the directories above it. Catches: a
    location found by a prefix of letters, or a bucket's keys shown in the
    mount."""
    var store = open_store(scratch("mount-place"))
    var made = put(store, small_tree(), at_two(fs_at("jobs/1/root"), s3_at("s3only/")))
    assert_equal(String(store.mount_place("jobs/1/root", 0)), String("placement ", made.placement))
    assert_equal(String(store.mount_place("jobs", 0)), "above")
    assert_equal(String(store.mount_place("jobs/1", 0)), "above")
    for path in [
        String("job"),
        String("jobs/2"),
        String("jobs/1/roo"),
        String("jobs/1/rootx"),
        String("jobs/1/root/bin"),
        String("jobs/1/root/bin/tool"),
        String("other"),
        String("s3only"),
    ]:
        assert_equal(String(store.mount_place(path, 0)), "nothing", path)
    store.release(made.placement, 0)
    assert_equal(String(store.mount_place("jobs/1/root", 0)), "nothing")
    assert_equal(String(store.mount_place("jobs", 0)), "nothing")


def test_a_placement_that_is_unknown_bucket_only_or_released_is_not_flattened() raises:
    """An id the store never gave, a placement at a bucket alone, one whose
    lease has ended and one released are `none: no such placement`. Catches:
    a tree served for a placement the mount does not show."""
    var store = open_store(scratch("mount-none"))
    var bucket = put(store, small_tree(), at_one(s3_at("only/")))
    var ended = store.create(small_tree(), at_one(fs_at("ended")), UInt64(1000), False, 0)
    var released = put(store, small_tree(), at_one(fs_at("gone")))
    store.release(released.placement, 0)
    assert_equal(_refusal(store, _id("0123456789abcdef0123456789abcdef"), 0), "none: no such placement")
    assert_equal(_refusal(store, bucket.placement, 0), "none: no such placement")
    assert_equal(_refusal(store, ended.placement, 1000), "none: no such placement")
    assert_equal(_refusal(store, released.placement, 0), "none: no such placement")
    assert_equal(_refusal(store, ended.placement, 999), "given")


def test_a_tree_with_damaged_records_or_sources_is_not_flattened() raises:
    """A records file cut by 4 bytes, overwritten with `X`, or gone is
    `damaged` naming the root record; restored, the tree flattens again; a
    sources file that is gone is `damaged` naming the sources. Catches: a
    damaged tree flattened in part, which would serve a tree with files
    missing."""
    var root = scratch("mount-damaged")
    var store = open_store(root)
    var made = put(store, small_tree(), at_one(fs_at("jobs")))
    var records = String(tree_dir(root, made.tree), "/records")
    var sources = String(tree_dir(root, made.tree), "/sources")
    var good = read_file(records)
    var head = String("damaged: the tree's files are damaged: record ", made.tree.hex())
    write_file(records, Span(good)[0 : len(good) - 4])
    assert_true(_refusal(store, made.placement, 0).startswith(head), _refusal(store, made.placement, 0))
    var xs = List[UInt8](length=len(good), fill=UInt8(88))
    write_file(records, Span(xs))
    assert_true(_refusal(store, made.placement, 0).startswith(head), _refusal(store, made.placement, 0))
    remove(records)
    assert_true(_refusal(store, made.placement, 0).startswith(head), _refusal(store, made.placement, 0))
    write_file(records, Span(good))
    assert_equal(_refusal(store, made.placement, 0), "given")
    remove(sources)
    assert_true(
        _refusal(store, made.placement, 0).startswith(
            String("damaged: the tree's files are damaged: the sources of ", made.tree.hex(), ": ")
        ),
        _refusal(store, made.placement, 0),
    )


def test_a_tree_of_more_entries_than_the_mount_numbers_is_not_flattened() raises:
    """The small tree (ten entries) is refused `too large`, `the tree has
    more than 9 entries`, where the most is nine, and flattened whole where
    it is ten. Catches: a flattening that runs past the entries an inode
    number's index can number."""
    var root = scratch("mount-large")
    var store = open_store(root)
    var made = put(store, small_tree(), at_one(fs_at("jobs")))
    var closure = List[TreeDigest]()
    closure.append(made.tree)
    var said = String("flattened")
    try:
        _ = flatten(root, made.tree, closure, List[String](), 9)
    except e:
        assert_true(e.kind == MountErrorKind.TOO_LARGE)
        said = String(e)
    assert_equal(said, "the tree has more than 9 entries")
    assert_equal(len(flatten(root, made.tree, closure, List[String](), 10).entries), 10)


def main() raises:
    test_the_fixture_tree_of_records_flattens_as_the_rust_release_flattens_it()
    test_a_placement_is_flattened_root_first_and_depth_first_in_name_order()
    test_a_child_tree_held_twice_is_listed_at_both_places()
    test_a_path_is_the_placement_above_it_or_nothing()
    test_a_placement_that_is_unknown_bucket_only_or_released_is_not_flattened()
    test_a_tree_with_damaged_records_or_sources_is_not_flattened()
    test_a_tree_of_more_entries_than_the_mount_numbers_is_not_flattened()
