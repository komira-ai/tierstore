# =============================================================================
# pack_layout.mojo: where an entry of the cache's `packs-v2/` directory lives
# (docs/stored-formats.md, "Cache entry").
#
# An entry's files are `<cache>/packs-v2/<aa>/<bb>/<hash>` with a suffix:
#
#   - `.pack`, the sparse data file: the pack's size, its cells at their
#     offsets (cell n at n MiB), holes where no cell is;
#   - `.jnl`, the journal, and `.meta`, the snapshot (`.meta.tmp` while one
#     is written), whose bytes the journal of step T7 reads and writes.
#
# `<hash>` is the lowercase hex SHA-256 of the pack's id, and `<aa>` and
# `<bb>` are its first two bytes. The hash's input is the Rust release's
# (`file_hash` in crates/tierstore-entry/src/layout.rs), so both releases name
# an entry by the same file: the 18 bytes `tierstore-entry/1` and a NUL, the
# key's length in bytes (u64, little-endian), the key's UTF-8 bytes, the
# root's kind (0 for a digest, 1 for an ETag) and the root's bytes. The
# lengths and the kinds keep two ids from giving the same input, and the root
# keeps a changed pack from reusing an old pack's file.
# =============================================================================

from crypto import hex_lower_array_32, sha256

from .pack_id import PackId

comptime PACKS_DIR = "packs-v2"
comptime DATA_SUFFIX = ".pack"
comptime JOURNAL_SUFFIX = ".jnl"
comptime SNAPSHOT_SUFFIX = ".meta"
comptime SNAPSHOT_TEMP_SUFFIX = ".meta.tmp"
comptime _HASH_TAG = "tierstore-entry/1"


def entry_file_hash(pack: PackId) -> String:
    """The 64 lowercase hex digits that name `pack`'s files."""
    var input = List[UInt8]()
    var tag_text = String(_HASH_TAG)
    var tag = tag_text.as_bytes()
    for i in range(len(tag)):
        input.append(tag[i])
    input.append(UInt8(0))
    var key = pack.key.as_bytes()
    var length = UInt64(len(key))
    for i in range(8):
        input.append(UInt8(Int((length >> UInt64(8 * i)) & UInt64(0xFF))))
    for i in range(len(key)):
        input.append(key[i])
    input.append(pack.root._kind)
    for i in range(len(pack.root._bytes)):
        input.append(pack.root._bytes[i])
    return hex_lower_array_32(sha256(Span(input)))


@fieldwise_init
struct EntryPaths(Copyable, Movable):
    """The files of one entry: `dir` is `<cache>/packs-v2/<aa>/<bb>` and
    `hash` names each file in it."""

    var dir: String
    var hash: String

    def data(self) -> String:
        """The sparse data file, `<hash>.pack`."""
        return String(self.dir, "/", self.hash, DATA_SUFFIX)

    def journal(self) -> String:
        """The journal, `<hash>.jnl`."""
        return String(self.dir, "/", self.hash, JOURNAL_SUFFIX)

    def snapshot(self) -> String:
        """The snapshot, `<hash>.meta`."""
        return String(self.dir, "/", self.hash, SNAPSHOT_SUFFIX)

    def snapshot_temp(self) -> String:
        """The snapshot being written, `<hash>.meta.tmp`."""
        return String(self.dir, "/", self.hash, SNAPSHOT_TEMP_SUFFIX)


def entry_paths(packs_dir: String, pack: PackId) -> EntryPaths:
    """The files of `pack`'s entry under the entries' directory `packs_dir`
    (`<cache>/packs-v2`)."""
    var hash = entry_file_hash(pack)
    var dir = String(packs_dir, "/", hash[byte=0:2], "/", hash[byte=2:4])
    return EntryPaths(dir^, hash^)
