# =============================================================================
# fs_ino.mojo: the inode numbers of the mount (the Rust release's
# crates/tierstore/src/server/treefs/ino.rs; docs/design/virtual-build-fs.md,
# section 6.3).
#
# A 64-bit number is `tree_number << 24 | index`. Tree number 0 is the
# namespace: index 1 is the mount's root, index 2 is `trees/` (index 3 is
# `views/`, which no release makes, and index 4 is `put/`, the put directory of
# a later step; index 0 is never used). A tree number from 1 up is given to a
# tree the first time it is read after the mount was made (fs_table.mojo), and
# an index is the entry's place in the tree, the root being 0. So the number of
# an entry is a function of the tree and the table of tree numbers alone.
#
# The directories the mount passes through above the fs locations of the
# placements (`jobs/` of `jobs/1f3a/root`) are numbered by the hash of their
# path, in the range whose top two bits are `0b10` (fs_placed.mojo). The ranges
# whose top bits are `0b01` (the entries of trees of folder records read
# lazily) and `0b11` (the put directory) are those of later steps: no tree
# number reaches them (`MOST_TREES`).
# =============================================================================

comptime INDEX_BITS: UInt64 = 24
"""The bits of an index, below the tree number."""

comptime INDEX_MASK: UInt64 = (UInt64(1) << INDEX_BITS) - 1
"""The bits of an index."""

comptime ROOT: UInt64 = 1
"""The inode number of the mount's root."""

comptime TREES: UInt64 = 2
"""The inode number of `trees/`."""

comptime MOST_TREES: UInt64 = (UInt64(1) << 38) - 1
"""The tree numbers there are room for in the inode numbers whose top two
bits are clear."""

comptime _TOP_TWO: UInt64 = UInt64(0b11) << 62
"""The top two bits of an inode number."""

comptime _PLACED_RANGE: UInt64 = UInt64(0b10) << 62
"""The top two bits of the inode number of a directory above the fs location
of a placement."""

comptime _LOW_62: UInt64 = (UInt64(1) << 62) - 1
"""The bits below the top two: a directory's hash."""


def ino_of(tree: UInt64, index: UInt32) -> UInt64:
    """The inode number of entry `index` of tree `tree`."""
    return (tree << INDEX_BITS) | UInt64(index)


def tree_of_ino(ino: UInt64) -> UInt64:
    """The tree number an inode number is of (0 for the namespace)."""
    return ino >> INDEX_BITS


def index_of_ino(ino: UInt64) -> UInt32:
    """The index an inode number is of, in its tree."""
    return UInt32(ino & INDEX_MASK)


def placed_dir(hash: UInt64) -> UInt64:
    """The inode number of the directory above the fs locations whose path
    hashes to `hash`."""
    return _PLACED_RANGE | (hash & _LOW_62)


def is_placed_dir(ino: UInt64) -> Bool:
    """Whether `ino` is the number of a directory above the fs locations."""
    return ino & _TOP_TWO == _PLACED_RANGE


def is_namespace(ino: UInt64) -> Bool:
    """Whether `ino` is of the namespace: the root, `trees/`, another number
    of tree 0, or a directory above the fs locations."""
    return tree_of_ino(ino) == 0 or is_placed_dir(ino)
