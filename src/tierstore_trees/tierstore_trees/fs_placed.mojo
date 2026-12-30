# =============================================================================
# fs_placed.mojo: the names the mount gives the trees of placements and the
# directories above their fs locations (the Rust release's
# crates/tierstore/src/server/treefs/core/placed.rs: `key_of`, `placement_of`,
# `dir_ino`).
#
# A tree is numbered under its placement and location, not its digest: one
# tree placed at two locations, by two placements or by one, is two trees of
# the mount, so no directory has two paths. The key is the placement's sixteen
# bytes of id, the eight bytes `tsplaced`, and the first eight bytes of the
# SHA-256 of the location's path; a digest of any other tree has those eight
# bytes in that place with a chance of one in 2^64. A process that reads the
# tree again finds the location among the placement's by the hash.
#
# A directory above the locations is numbered by the hash of its path
# (fs_ino.mojo `placed_dir`): the first eight bytes of the SHA-256 of the path,
# read as a little-endian integer.
# =============================================================================

from tstr_codec import TreeDigest
from tierstore_cache import PlacementId

from .fs_ino import placed_dir

comptime PLACED: StaticString = "tsplaced"
"""The bytes 16 to 24 of the key the tree of a placement at a location is
numbered under."""


def path_hash(path: String) -> UInt64:
    """The first eight bytes of the SHA-256 of `path`, as a little-endian
    integer."""
    var digest = TreeDigest.of(path.as_bytes())
    var out = UInt64(0)
    for i in range(8):
        out |= UInt64(digest.byte(i)) << UInt64(8 * i)
    return out


def _nibble(c: UInt8) -> UInt8:
    """The value of the lower-case hex digit `c`."""
    if c >= 97:
        return c - 87
    return c - 48


def key_of(id: PlacementId, path: String) -> TreeDigest:
    """The key the tree of the placement `id` at the fs location `path` is
    numbered under."""
    var text = id.as_str()
    var hex = text.as_bytes()
    var key = List[UInt8](capacity=32)
    for i in range(16):
        key.append((_nibble(hex[2 * i]) << 4) | _nibble(hex[2 * i + 1]))
    var placed = PLACED.as_bytes()
    for i in range(8):
        key.append(placed[i])
    var hash = path_hash(path)
    for i in range(8):
        key.append(UInt8((hash >> UInt64(8 * i)) & 0xFF))
    return TreeDigest.from_bytes(Span(key)).value()


@fieldwise_init
struct PlacedKey(Copyable, Movable):
    """What a key of a placed tree says: the placement, and the hash of the
    path of its location."""

    var id: PlacementId
    var hash: UInt64


def placement_of(key: TreeDigest) -> Optional[PlacedKey]:
    """The placement whose tree at a location `key` is the key of, and the
    hash of the location's path; none for a digest that is no such key."""
    var placed = PLACED.as_bytes()
    for i in range(8):
        if key.byte(16 + i) != placed[i]:
            return None
    var digits = "0123456789abcdef".as_bytes()
    var hex = String()
    for i in range(16):
        var b = key.byte(i)
        hex += chr(Int(digits[Int(b >> 4)]))
        hex += chr(Int(digits[Int(b & 0xF)]))
    var id = PlacementId.parse(hex)
    if not id:
        return None
    var hash = UInt64(0)
    for i in range(8):
        hash |= UInt64(key.byte(24 + i)) << UInt64(8 * i)
    return PlacedKey(id.take(), hash)


def dir_ino(path: String) -> UInt64:
    """The inode number of the directory `path` above the fs locations."""
    return placed_dir(path_hash(path))
