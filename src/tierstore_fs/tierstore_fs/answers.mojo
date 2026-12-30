# =============================================================================
# answers.mojo: the core's answers as the kernel is told them (the Rust
# release's crates/tierstore/src/server/treefs/node_fs.rs, `errno`, `attr`,
# `entry` and `kind`).
#
# An attribute carries the type bits of `st_mode` over the core's permission
# bits, the blocks of 512 bytes its size takes, one fixed time for its access,
# change and modification (`FIXED_MTIME`, the time the Rust core reports and
# a job's materialisation uses), and a block size of 4096. An entry is valid,
# and its attributes are, for the time the core gave it; a name that is not
# there is an entry of inode 0, which the kernel keeps as a negative entry
# for that time.
# =============================================================================

from fuse import Attr as KernelAttr, EntryKind, EntryOut, Errno
from tierstore_cache import FlatKind
from tierstore_trees import Attr, Entry, FsErrno

comptime FIXED_MTIME: UInt64 = 1_790_000_000
"""The access, change and modification time of every inode, in seconds: the
Rust core's (`core.rs`, `FIXED_MTIME`)."""

comptime BLKSIZE: UInt32 = 4096
"""The block size the attributes report."""

comptime S_IFDIR: UInt32 = 0o040_000
"""The type bits of a directory in `st_mode`."""
comptime S_IFREG: UInt32 = 0o100_000
"""The type bits of a regular file in `st_mode`."""
comptime S_IFLNK: UInt32 = 0o120_000
"""The type bits of a symbolic link in `st_mode`."""


def kernel_errno(error: FsErrno) -> Errno:
    """The errno the kernel is told for the core's: the same Linux value."""
    return Errno(error.code)


def type_bits(kind: FlatKind) -> UInt32:
    """The type bits of `st_mode` for an inode of `kind`."""
    if kind == FlatKind.DIR:
        return S_IFDIR
    if kind == FlatKind.FILE:
        return S_IFREG
    return S_IFLNK


def kernel_attr(attr: Attr) -> KernelAttr:
    """The attributes the kernel is sent for `attr`: its type over its
    permission bits, its blocks of 512 bytes, and every time the fixed one."""
    return KernelAttr(
        ino=attr.ino,
        size=attr.size,
        blocks=(attr.size + 511) // 512,
        atime=FIXED_MTIME,
        mtime=FIXED_MTIME,
        ctime=FIXED_MTIME,
        mode=type_bits(attr.kind) | UInt32(attr.perm),
        nlink=attr.nlink,
        uid=attr.uid,
        gid=attr.gid,
        blksize=BLKSIZE,
    )


def entry_out(entry: Entry) -> EntryOut:
    """The reply of a lookup that found `entry`: its inode, generation 0, and
    the entry and its attributes valid for the core's time."""
    return EntryOut(
        nodeid=entry.attr.ino,
        generation=0,
        entry_valid=entry.ttl_s,
        attr_valid=entry.ttl_s,
        attr=kernel_attr(entry.attr),
    )


def absent_out(ttl_s: UInt64) -> EntryOut:
    """The reply of a lookup of a name that is not there: inode 0, kept by
    the kernel as a negative entry for `ttl_s` seconds."""
    var none = Attr(0, FlatKind.FILE, 0, 0, 0, 0, 0)
    return EntryOut(nodeid=0, generation=0, entry_valid=ttl_s, attr_valid=ttl_s, attr=kernel_attr(none))


def entry_kind(kind: FlatKind) -> EntryKind:
    """The type of a listed entry of `kind`."""
    if kind == FlatKind.DIR:
        return EntryKind.DIRECTORY
    if kind == FlatKind.FILE:
        return EntryKind.FILE
    return EntryKind.SYMLINK
