# =============================================================================
# test_tree_ids.mojo: the tree of a folder has the id the Rust release gives
# it, byte for byte (crates/tierstore/src/folder_tree_tests.rs).
#
# Two ids pin the encoders: the folder `model` of crates/tierstore/examples/
# trees/ (staged at its path by BUCK's `test_data`), whose id the Rust docs
# print in crates/tierstore/docs/trees.md, and the folder `mixed` of the Rust
# release's golden test, `a_golden_folder_has_a_fixed_id`, built here by the
# same steps. Either id moves when a byte of the list moves: a mode, a key, an
# offset, the packing rule, the order of the entries.
# =============================================================================

from std.testing import assert_equal, assert_true

from tstr_codec import TreeDigest

from tierstore_trees.folder_tree import ObjectKind, ends_pack, tree_from_folder
from tierstore_trees.testing import fixture_bytes, make_mixed, scratch, write_file

comptime MODEL = "crates/tierstore/examples/trees/model"
comptime MODEL_ID = "fdb3f472ea0f5663e6f79b02ad0dbd7cee41edcf7a0ff8fab8b50ec3ff890722"
comptime MIXED_ID = "b8790c8c832e922b24ba5bac77b9bd5e21419db14338044a3be46322056e11e5"
comptime FOLDER = ".tierstore/"
comptime MIB = 1 << 20


def test_the_model_folder_has_the_id_the_rust_release_prints() raises:
    """`tierstore tree put ./model` prints this id in the Rust docs: two small
    files in one pack, one folder below the root."""
    var tree = tree_from_folder(MODEL, FOLDER)
    assert_equal(tree.id.hex(), MODEL_ID)
    assert_equal(tree.files, 2)
    assert_equal(tree.folders, 1)
    assert_equal(tree.bytes, UInt64(84))
    assert_equal(len(tree.objects), 1)
    assert_true(tree.objects[0].kind == ObjectKind.PACK)
    assert_equal(tree.objects[0].key, String(FOLDER, "l/", tree.objects[0].sha256.hex()))


def test_the_mixed_folder_has_the_golden_id_of_the_rust_release() raises:
    """Every kind of entry at once: a file its owner may run, an empty file,
    empty folders, a link, a whole file of 4 MiB and 3 bytes, a copy, and
    twelve files of 1.5 MB that make several packs."""
    var root = scratch("golden")
    make_mixed(root, False)
    var tree = tree_from_folder(root, FOLDER)
    assert_equal(tree.id.hex(), MIXED_ID)
    var whole = 0
    var packs = 0
    for i in range(len(tree.objects)):
        if tree.objects[i].kind == ObjectKind.WHOLE:
            whole += 1
        else:
            packs += 1
    assert_equal(whole, 1)
    assert_true(packs > 1)


def test_the_same_folder_gives_the_same_tree_at_another_path() raises:
    """The folder made in the other order at another path gives the same list,
    id, manifest and objects, and the id is the SHA-256 of the list."""
    var one = scratch("same_one")
    var two = scratch("same_two_at_a_longer_path")
    make_mixed(one, False)
    make_mixed(two, True)
    var first = tree_from_folder(one, FOLDER)
    var again = tree_from_folder(one, FOLDER)
    var other = tree_from_folder(two, FOLDER)
    assert_true(first.list == again.list)
    assert_true(first.list == other.list)
    assert_true(first.manifest == other.manifest)
    assert_true(first.id == other.id)
    assert_equal(len(first.objects), len(other.objects))
    for i in range(len(first.objects)):
        assert_true(first.objects[i] == other.objects[i])
    assert_true(first.id == TreeDigest.of(Span(first.list)))


def test_a_pack_ends_before_it_would_pass_32_mib() raises:
    """Ten files of 3.5 MiB whose paths end no pack: nine fill the first pack
    to 31.5 MiB, and the tenth, which would take it past 32 MiB, starts the
    next."""
    comptime SIZE = 3 * MIB + MIB // 2
    var root = scratch("pack_bound")
    var names = List[String]()
    var i = 0
    while len(names) < 10:
        var name = String("f", 1000 + i, ".bin")
        i += 1
        if not ends_pack(name, UInt64(SIZE)):
            names.append(name)
    for n in range(len(names)):
        write_file(String(root, "/", names[n]), fixture_bytes(UInt64(n + 1), SIZE), 0o644)
    var tree = tree_from_folder(root, FOLDER)
    assert_equal(len(tree.objects), 2)
    assert_true(tree.objects[0].kind == ObjectKind.PACK)
    assert_equal(tree.objects[0].size, UInt64(9 * SIZE))
    assert_equal(len(tree.objects[0].files), 9)
    assert_equal(tree.objects[1].files[0].path, names[9])


def test_two_files_of_the_same_bytes_share_one_whole_object() raises:
    """Two files of the same 4 MiB are one whole object, kept once, under the
    first file's path."""
    var root = scratch("whole_twice")
    var bytes = fixture_bytes(7, 4 * MIB)
    write_file(String(root, "/a.bin"), bytes, 0o644)
    write_file(String(root, "/b.bin"), bytes, 0o644)
    var tree = tree_from_folder(root, FOLDER)
    assert_equal(len(tree.objects), 1)
    assert_true(tree.objects[0].kind == ObjectKind.WHOLE)
    assert_equal(tree.objects[0].files[0].path, "a.bin")
    assert_equal(tree.files, 2)


def main() raises:
    test_the_model_folder_has_the_id_the_rust_release_prints()
    test_the_mixed_folder_has_the_golden_id_of_the_rust_release()
    test_the_same_folder_gives_the_same_tree_at_another_path()
    test_a_pack_ends_before_it_would_pass_32_mib()
    test_two_files_of_the_same_bytes_share_one_whole_object()
    print("test_tree_ids: PASS")
