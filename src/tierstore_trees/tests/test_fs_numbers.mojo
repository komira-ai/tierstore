# =============================================================================
# test_fs_numbers.mojo: the inode numbers of the mount and the keys the trees
# of placements are numbered under (the Rust release's
# crates/tierstore/src/server/treefs/ino_tests.rs and the key and directory
# tests of core/placed_flat_tests.rs).
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true

from tierstore_cache import PlacementId
from tstr_codec import TreeDigest

from tierstore_trees.fs_ino import (
    INDEX_MASK,
    MOST_TREES,
    ROOT,
    TREES,
    index_of_ino,
    ino_of,
    is_namespace,
    is_placed_dir,
    placed_dir,
    tree_of_ino,
)
from tierstore_trees.fs_placed import dir_ino, key_of, path_hash, placement_of

comptime ID = "0123456789abcdef0123456789abcdef"


def _id(text: String) raises -> PlacementId:
    var id = PlacementId.parse(text)
    assert_true(Bool(id), String(text, " is no placement id"))
    return id.take()


def test_a_number_is_the_tree_number_over_the_index_and_splits_back() raises:
    """A number is the tree's number above the entry's index of 24 bits, and
    splits back into both, at the ends: the namespace (tree 0), tree 1, the
    last index of a tree and the last tree. Catches: an index of another
    width, or a split that loses the top bits of the tree number."""
    assert_equal(ino_of(0, 1), ROOT)
    assert_equal(ino_of(0, 2), TREES)
    assert_equal(ino_of(1, 0), UInt64(1) << 24)
    var last = UInt32(INDEX_MASK)
    var cases = List[UInt64]()
    cases.append(0)
    cases.append(1)
    cases.append(7)
    cases.append(MOST_TREES)
    for i in range(len(cases)):
        for index in [UInt32(0), UInt32(1), last]:
            var ino = ino_of(cases[i], index)
            assert_equal(tree_of_ino(ino), cases[i])
            assert_equal(index_of_ino(ino), index)
    assert_equal(ino_of(MOST_TREES, last), (UInt64(1) << 62) - 1)


def test_only_numbers_made_by_placed_dir_are_in_the_placed_range() raises:
    """Every hash, the ends included, makes a number of the placed range, and
    no number of the namespace or of a tree is in it; every placed number and
    every number of tree 0 is of the namespace, and no number of a tree is.
    Catches: a placed number that can fall on a tree's entry, or one that the
    core takes for an entry of a tree."""
    for hash in [UInt64(0), UInt64(1), UInt64(0x1234_5678_9ABC_DEF0), UInt64.MAX]:
        var ino = placed_dir(hash)
        assert_true(is_placed_dir(ino))
        assert_true(is_namespace(ino))
        assert_true(tree_of_ino(ino) > MOST_TREES)
    assert_false(is_placed_dir(ROOT))
    assert_false(is_placed_dir(TREES))
    assert_false(is_placed_dir(ino_of(1, 0)))
    assert_false(is_placed_dir(ino_of(MOST_TREES, UInt32(INDEX_MASK))))
    assert_true(is_namespace(ROOT))
    assert_true(is_namespace(TREES))
    assert_false(is_namespace(ino_of(1, 0)))
    assert_false(is_namespace(ino_of(MOST_TREES, 5)))


def test_a_placement_key_reads_back_to_its_id_and_the_hash_of_its_path() raises:
    """The key of a placement at a path is the id's 16 bytes, `tsplaced` and
    the first 8 bytes of the SHA-256 of the path, little-endian; it reads back
    to the id and the hash, the same key every time; two paths give two keys
    of the same id. Catches: a key that does not read back, or one that does
    not tell two locations of one placement apart."""
    var id = _id(ID)
    var key = key_of(id, "jobs/1/root")
    var bytes = key.to_bytes()
    var want = List[UInt8]()
    for b in [0x01, 0x23, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF, 0x01, 0x23, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF]:
        want.append(UInt8(b))
    want.extend(String("tsplaced").as_bytes())
    var path = String("jobs/1/root")
    var sha = TreeDigest.of(path.as_bytes())
    for i in range(8):
        want.append(sha.byte(i))
    assert_true(bytes == want)
    var hash = UInt64(0)
    for i in range(8):
        hash |= UInt64(sha.byte(i)) << UInt64(8 * i)
    assert_equal(path_hash(path), hash)
    var back = placement_of(key)
    assert_true(Bool(back))
    assert_equal(back.value().id.as_str(), String(ID))
    assert_equal(back.value().hash, hash)
    assert_true(key_of(id, "jobs/1/root") == key)
    var other = key_of(id, "jobs/2/root")
    assert_false(other == key)
    assert_equal(placement_of(other).value().id.as_str(), String(ID))


def test_an_ordinary_digest_is_not_a_placement_key() raises:
    """The SHA-256 of `x` and the digest of zeros are no keys. Catches: a
    tree's digest under `trees/` taken for a placed tree."""
    var x = String("x")
    assert_false(Bool(placement_of(TreeDigest.of(x.as_bytes()))))
    assert_false(Bool(placement_of(TreeDigest())))


def test_the_number_of_a_directory_above_locations_is_its_own() raises:
    """`dir_ino` of `jobs`, `jobs/1f3a` and the empty path are of the placed
    range, each the same every time and each another. Catches: directories
    above locations that share a number, or a number that changes between two
    lookups."""
    var a = dir_ino("jobs")
    var b = dir_ino("jobs/1f3a")
    var c = dir_ino("")
    for ino in [a, b, c]:
        assert_true(is_placed_dir(ino))
    assert_equal(dir_ino("jobs"), a)
    assert_true(a != b and b != c and a != c)
    assert_equal(a, placed_dir(path_hash("jobs")))


def main() raises:
    test_a_number_is_the_tree_number_over_the_index_and_splits_back()
    test_only_numbers_made_by_placed_dir_are_in_the_placed_range()
    test_a_placement_key_reads_back_to_its_id_and_the_hash_of_its_path()
    test_an_ordinary_digest_is_not_a_placement_key()
    test_the_number_of_a_directory_above_locations_is_its_own()
