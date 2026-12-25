# =============================================================================
# test_pack_paths.mojo: the `packs-v2` paths of a hash.
#
# An entry's files are named by the hash of its pack's id, and both releases
# must name an entry by the same file, or a cache directory one wrote would
# be empty to the other. The two hashes below are the Rust release's own
# (crates/tierstore-entry/src/tests/store_tests.rs:
# `an_entry_lives_at_packs_v2_aa_bb_hash_with_its_journal_beside_it` and
# `a_digest_root_and_an_etag_root_of_the_same_bytes_name_different_files`).
# =============================================================================

from std.os import getenv, makedirs
from std.testing import assert_equal, assert_false, assert_true

from libc.path_calls import FileKind, lstat

from tierstore_cache import (
    EntryStore,
    PACKS_DIR,
    PackId,
    PackRoot,
    entry_file_hash,
    entry_paths,
)

# The Rust release's hash of the key `p` with the digest root of 32 bytes 2.
comptime HASH_P = "7eedbd0f1327a25265a713754fe186a3fd09690c3faf1fbcc6b3b4196d6a7096"
# The Rust release's hash of the key `p` with the ETag root of 16 bytes 2.
comptime HASH_P_ETAG = "7ec4b9f4dbbd8c53641055669ce057a5c073395ae837b34fe241a6322bf4c953"


def _digest(key: String) raises -> PackId:
    return PackId(String(key), PackRoot.digest(List[UInt8](length=32, fill=UInt8(2))))


def _scratch(name: String) raises -> String:
    var tmp = getenv("TEST_TMPDIR", "")
    assert_true(tmp.byte_length() > 0, "TEST_TMPDIR is unset; run under the test runner")
    var dir = String(tmp, "/", name)
    makedirs(dir, exist_ok=True)
    return dir^


def test_a_digest_root_names_the_rust_releases_file() raises:
    """The key `p` with a digest root hashes to the Rust release's hash, and
    its files are `packs-v2/7e/ed/<hash>` with each suffix."""
    var pack = _digest("p")
    assert_equal(entry_file_hash(pack), HASH_P)
    var paths = entry_paths("/c/packs-v2", pack)
    assert_equal(paths.dir, "/c/packs-v2/7e/ed")
    assert_equal(paths.hash, HASH_P)
    assert_equal(paths.data(), String("/c/packs-v2/7e/ed/", HASH_P, ".pack"))
    assert_equal(paths.journal(), String("/c/packs-v2/7e/ed/", HASH_P, ".jnl"))
    assert_equal(paths.snapshot(), String("/c/packs-v2/7e/ed/", HASH_P, ".meta"))
    assert_equal(paths.snapshot_temp(), String("/c/packs-v2/7e/ed/", HASH_P, ".meta.tmp"))


def test_an_etag_root_of_the_same_bytes_names_another_file() raises:
    """The root's kind is part of the hash: an ETag root of the same bytes
    names the Rust release's other file, in another directory."""
    var etag = PackId("p", PackRoot.etag(List[UInt8](length=16, fill=UInt8(2))))
    assert_equal(entry_file_hash(etag), HASH_P_ETAG)
    assert_equal(entry_paths("/c/packs-v2", etag).dir, "/c/packs-v2/7e/c4")


def test_the_key_counts_by_its_utf8_bytes() raises:
    """A key with letters of two bytes hashes its length in bytes, not in
    letters, and an empty key with a zero root is an id of its own. The
    values are the recipe of docs/stored-formats.md ("Cache entry"), the one
    that gives the two Rust hashes above."""
    assert_equal(
        entry_file_hash(_digest("é/ü")),
        "d5841a2911a368029b7fde4b791c533f172afd7523ff46b384e0cd8cb3335307",
    )
    var empty = PackId("", PackRoot.etag(List[UInt8](length=16, fill=UInt8(0))))
    assert_equal(
        entry_file_hash(empty),
        "f885f10d39646d05f66055ea37af529cc530bdb940b5fa4f8891f1a7f30dad33",
    )


def test_a_root_of_another_length_is_refused() raises:
    """A digest root is 32 bytes and an ETag root 16; one byte fewer or more
    is refused, naming both lengths."""
    var short_digest = String()
    try:
        _ = PackRoot.digest(List[UInt8](length=31, fill=UInt8(2)))
    except e:
        short_digest = String(e)
    assert_equal(short_digest, "EntryError: a digest root is 32 bytes, 31 given")
    var long_etag = String()
    try:
        _ = PackRoot.etag(List[UInt8](length=17, fill=UInt8(2)))
    except e:
        long_etag = String(e)
    assert_equal(long_etag, "EntryError: an ETag root is 16 bytes, 17 given")


def test_an_open_entry_has_its_data_file_at_its_path() raises:
    """The store makes `<cache>/packs-v2`, and an open entry's data file is
    at its path with the pack's size; the journal and the snapshot are named
    beside it and not made (the journal is step T7's)."""
    var cache = _scratch("pack-paths-open")
    var store = EntryStore(cache)
    assert_equal(store.dir, String(cache, "/", PACKS_DIR))
    var entry = store.open(_digest("p"), UInt64(2 << 20) + 7)
    var expected = String(cache, "/packs-v2/7e/ed/", HASH_P)
    assert_equal(entry.paths.data(), String(expected, ".pack"))
    var data = lstat(entry.paths.data())
    assert_true(Bool(data))
    assert_true(data.value().kind == FileKind.REGULAR)
    assert_equal(data.value().size, (2 << 20) + 7)
    assert_false(Bool(lstat(entry.paths.journal())))
    assert_false(Bool(lstat(entry.paths.snapshot())))
    _ = entry^


def main() raises:
    test_a_digest_root_names_the_rust_releases_file()
    test_an_etag_root_of_the_same_bytes_names_another_file()
    test_the_key_counts_by_its_utf8_bytes()
    test_a_root_of_another_length_is_refused()
    test_an_open_entry_has_its_data_file_at_its_path()
    print("test_pack_paths: PASS")
