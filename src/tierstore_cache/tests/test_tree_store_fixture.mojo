# =============================================================================
# test_tree_store_fixture.mojo: the tree store of the Rust release's
# stored-format fixtures, written and read.
#
# The fixtures are the directory `fixtures/tree_store` that
# crates/tierstore/tests/stored_formats/tree_store.rs holds the Rust release
# to (staged at their path in the repository by BUCK's `test_data`): a tree of
# records (the tree of `tree_record.rs`) placed at an S3 prefix and a path, and
# an image tree (`tree_list_v2.bin`) placed at a path, with leases of an hour
# from 1800000000000. The cases are:
#
#   - the Mojo store, over an empty directory, makes the two trees and
#     placements, and every file under `trees/` and `placements/` is, by name
#     and by bytes, a file of the fixtures, and none is missing or added;
#   - the Mojo store opened over a copy of the fixtures keeps both trees and
#     both placements, drops nothing, and finds the keys and paths the Rust
#     release finds;
#   - opened at the time the leases end, both placements are dropped (`its
#     lease ended`) and both trees with them.
# =============================================================================

from std.testing import assert_equal, assert_true

from libc.dir_walk import walk_dir
from libc.path_calls import FileKind
from tstr_codec import BlobSource, NewEntry, TreeDigest

from tierstore_cache.tree_files import placements_dir, tree_dir, trees_dir
from tierstore_cache.tree_location import PlacementId
from tierstore_cache.tree_state import TreesConfig, make_directory, names_in, path_exists, sort_strings, write_file
from tierstore_cache.tree_store import TreeStore
from tierstore_cache.tree_store_testing import AllHeld, at_one, at_two, built_of, bytes_of, fs_at, s3_at, scratch

comptime FIXTURES = "crates/tierstore/tests/stored_formats/fixtures/"
comptime NOW: UInt64 = 1_800_000_000_000
comptime LEASE: UInt64 = 3_600_000
comptime ROOT = "704da45d28e77b0205d40810455f478caa92ca0b7d31271b49c0794ae901d899"
comptime IMG = "fec08016bb468cc39dc5155cada5ebfe6806cdb10b5d0cb58b7df724f6ac72dc"
comptime ID_REC = "1ea84a645b67ca2df9564c4d6b6401a8"
comptime ID_IMG = "d8471bc0cf711835fef56ba7a683f15e"


def _rep(pair: String, count: Int) -> String:
    var out = String()
    for _ in range(count):
        out += pair
    return out^


def _record_entries() raises -> List[NewEntry]:
    """The entries of the request of tree_record.rs
    (`a_request_for_the_version_1_tree_builds_the_fixture_records`), in its
    order."""
    var out = List[NewEntry]()
    out.append(NewEntry.symlink("lib", "bin"))
    out.append(
        NewEntry.file(
            "su",
            TreeDigest.from_hex(_rep("33", 32)),
            16,
            mode=UInt16(0o4755),
            source=BlobSource(String("cas/d/n7/b2/0000000000000041"), 524288),
        )
    )
    var empty = List[UInt8]()
    out.append(NewEntry.file("empty.h", TreeDigest.of(Span(empty)), 0))
    out.append(NewEntry.file("cc", TreeDigest.from_hex(_rep("22", 32)), 1048576, mode=UInt16(0o755)))
    var abc = String("abc")
    out.append(NewEntry.file("bin/a.txt", TreeDigest.of(abc.as_bytes()), 3))
    out.append(NewEntry.dir("bin", mode=UInt16(0o1777)))
    return out^


def _files_under(root: String) raises -> List[String]:
    """The paths of the regular files below `root`, relative to it, ascending."""
    var out = List[String]()
    var entries = walk_dir(root)
    for i in range(len(entries)):
        if entries[i].stat.kind == FileKind.REGULAR:
            out.append(entries[i].path.copy())
    sort_strings(out)
    return out^


def _dirname(path: String) -> String:
    var bytes = path.as_bytes()
    var at = -1
    for i in range(len(bytes)):
        if bytes[i] == 47:
            at = i
    if at < 0:
        return String()
    return String(path[byte=0:at])


def _fixture_files() -> List[String]:
    """The files of the fixtures' `tree_store`, relative to it, ascending. The
    fixtures are staged by name, so they are named here and not listed."""
    var out = List[String]()
    out.append(String("trees/", ROOT, "/records"))
    out.append(String("trees/", ROOT, "/sources"))
    out.append(String("trees/", IMG, "/image"))
    out.append(String("placements/", ID_IMG))
    out.append(String("placements/", ID_REC))
    sort_strings(out)
    return out^


def _assert_same_files(made: String) raises:
    """Every file below `made` is a file of the fixtures by name and by bytes,
    and every file of the fixtures is below `made`."""
    var mine = _files_under(made)
    var theirs = _fixture_files()
    assert_equal(len(mine), len(theirs))
    for i in range(len(theirs)):
        assert_equal(mine[i], theirs[i])
        var want = bytes_of(String(FIXTURES, "tree_store/", theirs[i]))
        assert_true(len(want) > 0, String("the fixture ", theirs[i], " is empty"))
        assert_true(bytes_of(String(made, "/", mine[i])) == want, String("the bytes of ", theirs[i], " differ"))


def _copy_fixtures(into: String) raises:
    var files = _fixture_files()
    for i in range(len(files)):
        make_directory(String(into, "/", _dirname(files[i])))
        var bytes = bytes_of(String(FIXTURES, "tree_store/", files[i]))
        write_file(String(into, "/", files[i]), Span(bytes))


def test_the_store_writes_the_fixture_files_byte_for_byte() raises:
    """The Mojo store over an empty directory, at 1800000000000, creates the
    tree of tree_record.rs at [s3 build-cas rec/, fs rec] and the image tree of
    tree_list_v2.bin at [fs img], each with a lease of an hour and not ready;
    the trees get the digests and the placements the ids the fixtures name, and
    every file under `trees/` and `placements/` equals the file of the same
    name in the fixtures, with no other file on either side. Catches: a writer
    of the records, sources, image or placement files that differs from the
    Rust release's by one byte, or one that leaves another file."""
    var root = scratch("tree-fixture-write")
    var store = TreeStore.open(root, TreesConfig(), True, NOW, AllHeld())
    var built = built_of(_record_entries())
    assert_equal(built.root.hex(), String(ROOT))
    var rec_at = at_two(s3_at("rec/"), fs_at("rec"))
    var rec = store.create(built, rec_at, UInt64(LEASE), False, NOW)
    assert_equal(rec.placement.as_str(), String(ID_REC))
    assert_equal(rec.expires_ms, NOW + LEASE)
    assert_true(rec.new_tree)

    var image = bytes_of(String(FIXTURES, "tree_list_v2.bin"))
    var digest = TreeDigest.of(Span(image))
    assert_equal(digest.hex(), String(IMG))
    var img = store.create_image(image^, digest, at_one(fs_at("img")), UInt64(LEASE), False, NOW)
    assert_equal(img.placement.as_str(), String(ID_IMG))
    assert_equal(img.expires_ms, NOW + LEASE)

    _assert_same_files(root)


def test_the_store_keeps_the_fixture_trees_and_placements_and_finds_their_keys() raises:
    """The Mojo store opened, as the owner, over a copy of the fixtures at
    1800000000000 keeps both trees and both placements and drops nothing; each
    placement has its tree, its locations in the order written, its creation
    time and its lease; s3 `build-cas` `rec/bin/a.txt` finds the tree of
    records at `bin/a.txt`, fs `rec/cc` finds it at `cc`, and fs
    `img/bin/cc` finds the image tree at `bin/cc`; and the directory still
    holds every fixture file. Catches: a reader that drops a fixture tree or
    placement, reads a time or a location wrong, or removes a file."""
    var root = scratch("tree-fixture-read")
    _copy_fixtures(root)
    var store = TreeStore.open(root, TreesConfig(), True, NOW, AllHeld())
    assert_equal(len(store.dropped()), 0)
    assert_equal(store.tree_count(), 2)
    assert_equal(store.placement_count(), 2)

    var rec_id = PlacementId.parse(String(ID_REC)).value().copy()
    var img_id = PlacementId.parse(String(ID_IMG)).value().copy()
    var rec = store.placement(rec_id, NOW)
    assert_equal(rec.value().tree.hex(), String(ROOT))
    assert_equal(rec.value().created_ms, NOW)
    assert_equal(rec.value().expires_ms, NOW + LEASE)
    assert_equal(len(rec.value().locations), 2)
    assert_true(rec.value().locations[0] == s3_at("rec/"))
    assert_true(rec.value().locations[1] == fs_at("rec"))
    assert_true(not rec.value().ready)
    var img = store.placement(img_id, NOW)
    assert_equal(img.value().tree.hex(), String(IMG))
    assert_equal(img.value().created_ms, NOW)
    assert_equal(img.value().expires_ms, NOW + LEASE)
    assert_equal(len(img.value().locations), 1)
    assert_true(img.value().locations[0] == fs_at("img"))

    var a_txt = store.locate_s3("build-cas", "rec/bin/a.txt", NOW)
    assert_true(a_txt.value().placement == rec_id)
    assert_equal(a_txt.value().tree.hex(), String(ROOT))
    assert_equal(a_txt.value().path, "bin/a.txt")
    var cc = store.locate_fs("rec/cc", NOW)
    assert_true(cc.value().placement == rec_id)
    assert_equal(cc.value().path, "cc")
    var bin_cc = store.locate_fs("img/bin/cc", NOW)
    assert_true(bin_cc.value().placement == img_id)
    assert_equal(bin_cc.value().tree.hex(), String(IMG))
    assert_equal(bin_cc.value().path, "bin/cc")

    _assert_same_files(root)
    assert_true(path_exists(tree_dir(root, store.trees()[0])))


def test_at_the_end_of_the_lease_the_fixture_placements_and_trees_are_dropped() raises:
    """Opened at 1800003600000, the time the leases end, over a copy of the
    fixtures, the store drops both placements (`its lease ended`) and both
    trees with them, and removes their files; opened a millisecond earlier it
    keeps all of them. Catches: a lease that is read a millisecond off, or a
    tree left on the disk after its last placement ended."""
    var early_root = scratch("tree-fixture-early")
    _copy_fixtures(early_root)
    var early = TreeStore.open(early_root, TreesConfig(), True, NOW + LEASE - 1, AllHeld())
    assert_equal(early.placement_count(), 2)
    assert_equal(early.tree_count(), 2)
    assert_equal(len(early.dropped()), 0)

    var root = scratch("tree-fixture-end")
    _copy_fixtures(root)
    var store = TreeStore.open(root, TreesConfig(), True, NOW + LEASE, AllHeld())
    assert_equal(store.placement_count(), 0)
    assert_equal(store.tree_count(), 0)
    var dropped = store.dropped()
    assert_equal(len(dropped), 2)
    for i in range(len(dropped)):
        assert_true(dropped[i].placement)
        assert_equal(dropped[i].why, "its lease ended")
    assert_equal(len(names_in(trees_dir(root))), 0)
    assert_equal(len(names_in(placements_dir(root))), 0)


def main() raises:
    test_the_store_writes_the_fixture_files_byte_for_byte()
    test_the_store_keeps_the_fixture_trees_and_placements_and_finds_their_keys()
    test_at_the_end_of_the_lease_the_fixture_placements_and_trees_are_dropped()
    print("test_tree_store_fixture: PASS")
