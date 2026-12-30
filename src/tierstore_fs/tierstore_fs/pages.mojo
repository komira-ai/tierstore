# =============================================================================
# pages.mojo: what this process vouches for of the pages the kernel keeps of
# the files of the mount (the Rust release's crates/tierstore/src/server/
# treefs/pages.rs; docs/design/tsfuse-kernel-findings.md, K27).
#
# An open answered with `FOPEN_KEEP_CACHE` keeps the pages the kernel read
# before, and with attributes valid for a year nothing else drops them: a page
# that once held wrong bytes would hold them for every later job. So a process
# vouches only for what it served itself:
#
#   - A file is vouched for once this process answers an open of it without
#     `KEEP_CACHE` (the kernel then drops its pages in the opener), after it
#     had the kernel drop the file's attributes (`inval_attrs`, a
#     `FUSE_NOTIFY_INVAL_INODE` of the attributes alone, which waits on no
#     page and so is written on the thread that answers the open). It is
#     vouched for before the answer is written, and no longer if the kernel
#     does not take the answer (`unvouch`). Every later open keeps the cache.
#     A process starts vouching for none: what the kernel kept from the
#     process before is dropped at the first open of each file.
#   - A file is doubted once a read or an open of it is answered `EIO`
#     (`doubt`): it is no longer vouched for, so its next open drops its
#     pages again.
#
# The marks are a map by inode split in `SHARDS`, each at most
# `MOST_PER_SHARD` inodes; a shard that is full is emptied, which only makes
# the next open of each of its files drop pages that were right.
#
# Not here yet: the Rust release also has a thread of its own tell the kernel
# to drop the pages of a doubted file at once, and holds that while a READ of
# the file is parked; both come with the parked READs of a later step.
# =============================================================================

from std.collections import Dict

comptime SHARDS = 16
"""How many maps the marks are split in."""

comptime MOST_PER_SHARD = 1 << 16
"""The most inodes one map holds."""

comptime NOTIFY_INVAL_INODE: Int32 = 2
"""`FUSE_NOTIFY_INVAL_INODE`, the code a notification carries in the error
field of its header."""

comptime INVAL_INODE_LEN = 40
"""The bytes of a `FUSE_NOTIFY_INVAL_INODE` message: the header and
`fuse_notify_inval_inode_out`."""

comptime _VOUCHED: UInt8 = 1
comptime _DOUBTED: UInt8 = 2


def _put_le(mut out: List[UInt8], value: UInt64, width: Int):
    for i in range(width):
        out.append(UInt8((value >> UInt64(8 * i)) & 0xFF))


def inval_inode(ino: UInt64, offset: Int64, length: Int64) -> List[UInt8]:
    """The notification that has the kernel drop what it keeps of the inode
    `ino` from `offset` for `length` bytes (0: to the end); a negative
    `offset` drops its attributes alone. Unique 0, the code in the error
    field, little-endian as every field of the protocol."""
    var out = List[UInt8](capacity=INVAL_INODE_LEN)
    _put_le(out, UInt64(INVAL_INODE_LEN), 4)
    _put_le(out, UInt64(NOTIFY_INVAL_INODE), 4)
    _put_le(out, 0, 8)
    _put_le(out, ino, 8)
    _put_le(out, UInt64(offset), 8)
    _put_le(out, UInt64(length), 8)
    return out^


def inval_attrs(ino: UInt64) -> List[UInt8]:
    """The notification that has the kernel drop the attributes of `ino`, and
    none of its pages."""
    return inval_inode(ino, -1, 0)


struct Pages(Movable):
    """The marks of the files: vouched for, doubted, or neither."""

    var _shards: List[Dict[UInt64, UInt8]]
    var _most: Int

    def __init__(out self, most_per_shard: Int = MOST_PER_SHARD):
        """No mark: a new process vouches for nothing. `most_per_shard` is the
        bound of one map (a test lowers it)."""
        self._shards = List[Dict[UInt64, UInt8]]()
        for _ in range(SHARDS):
            self._shards.append(Dict[UInt64, UInt8]())
        self._most = most_per_shard

    @staticmethod
    def _at(ino: UInt64) -> Int:
        # The low bits of an inode number are the entry's index in its tree.
        return Int(ino % UInt64(SHARDS))

    def _mark(mut self, ino: UInt64, mark: UInt8) -> UInt8:
        """Marks `ino` with `mark`; the mark it had, or 0."""
        var at = Self._at(ino)
        var had = self._shards[at].get(ino)
        if not had and len(self._shards[at]) >= self._most:
            self._shards[at].clear()
        self._shards[at][ino] = mark
        return had.value() if had else UInt8(0)

    def keeps(self, ino: UInt64) -> Bool:
        """Whether this process vouches for the pages the kernel keeps of
        `ino`: an open of it keeps them (`FOPEN_KEEP_CACHE`)."""
        var had = self._shards[Self._at(ino)].get(ino)
        return Bool(had) and had.value() == _VOUCHED

    def vouch(mut self, ino: UInt64):
        """An answer to an open of `ino` that does not keep its pages is about
        to be written: once the kernel takes it, every page of it is one this
        process served, so later opens keep them."""
        _ = self._mark(ino, _VOUCHED)

    def unvouch(mut self, ino: UInt64):
        """The kernel did not take the answer `vouch` was for: it dropped
        nothing. A doubt since is kept."""
        if self.keeps(ino):
            _ = self._shards[Self._at(ino)].pop(ino, UInt8(0))

    def doubt(mut self, ino: UInt64) -> Bool:
        """A read or an open of `ino` was answered `EIO`: this process vouches
        for its pages no longer. Whether this is the first doubt since it was
        last vouched for."""
        return self._mark(ino, _DOUBTED) != _DOUBTED

    def marked(self) -> Int:
        """How many inodes carry a mark."""
        var count = 0
        for i in range(SHARDS):
            count += len(self._shards[i])
        return count
