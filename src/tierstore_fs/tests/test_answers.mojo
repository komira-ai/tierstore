# =============================================================================
# test_answers.mojo: the core's answers as the kernel is told them, and the
# marks of the pages this process vouches for (the Rust release's
# crates/tierstore/src/server/treefs/node_fs_tests.rs,
# `each_refusal_of_the_core_is_an_errno_of_the_kernel` and
# `attributes_carry_the_kind_the_blocks_and_the_fixed_times`, and pages.rs).
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true

from tierstore_cache import FlatKind
from tierstore_trees import Attr, Entry, FsErrno

from tierstore_fs.answers import FIXED_MTIME, absent_out, entry_kind, entry_out, kernel_attr, kernel_errno
from tierstore_fs.pages import Pages, inval_attrs, inval_inode


def test_each_refusal_of_the_core_is_the_same_errno_of_the_kernel() raises:
    """Every errno the core raises reaches the kernel as its Linux value.
    Catches: a refusal mapped to another errno, which a job would read as
    another failure (an `EACCES` read as `ENOENT` looks like a missing
    input)."""
    assert_equal(kernel_errno(FsErrno.NOENT).value, 2)
    assert_equal(kernel_errno(FsErrno.IO).value, 5)
    assert_equal(kernel_errno(FsErrno.ACCES).value, 13)
    assert_equal(kernel_errno(FsErrno.NOTDIR).value, 20)
    assert_equal(kernel_errno(FsErrno.ISDIR).value, 21)
    assert_equal(kernel_errno(FsErrno.INVAL).value, 22)
    assert_equal(kernel_errno(FsErrno.ROFS).value, 30)


def test_attributes_carry_the_kind_the_blocks_and_the_fixed_times() raises:
    """A file of 1025 bytes takes 3 blocks of 512, one of 512 takes 1 and an
    empty one none; the type bits sit over the permission bits (set-id bits
    kept); every time is `FIXED_MTIME`, the block size 4096, and the inode,
    owner and links are the core's. Catches: a mode without its type bits
    (the kernel would refuse the inode), blocks rounded down, or a time that
    changes and drops the kernel's pages."""
    var file = kernel_attr(Attr(7, FlatKind.FILE, 1025, 0o4755, 1, 1000, 1001))
    assert_equal(file.ino, 7)
    assert_equal(file.size, 1025)
    assert_equal(file.blocks, 3)
    assert_equal(file.mode, 0o104755)
    assert_equal(file.nlink, 1)
    assert_equal(file.uid, 1000)
    assert_equal(file.gid, 1001)
    assert_equal(file.atime, FIXED_MTIME)
    assert_equal(file.mtime, FIXED_MTIME)
    assert_equal(file.ctime, FIXED_MTIME)
    assert_equal(file.atimensec, 0)
    assert_equal(file.mtimensec, 0)
    assert_equal(file.ctimensec, 0)
    assert_equal(file.blksize, 4096)
    assert_equal(file.rdev, 0)
    assert_equal(file.flags, 0)
    assert_equal(FIXED_MTIME, 1_790_000_000)
    assert_equal(kernel_attr(Attr(8, FlatKind.FILE, 512, 0o644, 1, 0, 0)).blocks, 1)
    assert_equal(kernel_attr(Attr(8, FlatKind.FILE, 0, 0o644, 1, 0, 0)).blocks, 0)
    var dir = kernel_attr(Attr(9, FlatKind.DIR, 0, 0o1777, 4, 1000, 1001))
    assert_equal(dir.mode, 0o041777)
    assert_equal(dir.nlink, 4)
    var link = kernel_attr(Attr(10, FlatKind.SYMLINK, 3, 0o777, 1, 1000, 1001))
    assert_equal(link.mode, 0o120777)
    assert_equal(link.size, 3)
    assert_equal(link.blocks, 1)


def test_an_entry_is_valid_for_the_core_s_time_and_an_absent_name_is_inode_0() raises:
    """A found entry is its inode, generation 0, valid (name and attributes)
    for the core's time; an absent name is inode 0 with the attributes of no
    file, valid for the time the core gave. Catches: an absence answered with
    a time of 0, which has the kernel ask again for every missing header a
    compiler probes."""
    var found = entry_out(Entry(Attr(33, FlatKind.FILE, 6, 0o644, 1, 1000, 1001), 32_000_000))
    assert_equal(found.nodeid, 33)
    assert_equal(found.generation, 0)
    assert_equal(found.entry_valid, 32_000_000)
    assert_equal(found.attr_valid, 32_000_000)
    assert_equal(found.entry_valid_nsec, 0)
    assert_equal(found.attr_valid_nsec, 0)
    assert_equal(found.attr.ino, 33)
    assert_equal(found.attr.size, 6)
    var absent = absent_out(32_000_000)
    assert_equal(absent.nodeid, 0)
    assert_equal(absent.generation, 0)
    assert_equal(absent.entry_valid, 32_000_000)
    assert_equal(absent.attr_valid, 32_000_000)
    assert_equal(absent.attr.ino, 0)
    assert_equal(absent.attr.mode, 0o100000)
    assert_equal(absent.attr.size, 0)
    assert_equal(absent.attr.mtime, FIXED_MTIME)


def test_listed_kinds_are_their_dirent_types() raises:
    """A directory lists as `DT_DIR` (4), a file as `DT_REG` (8), a link as
    `DT_LNK` (10). Catches: a link listed as a file, which `ls -F` and a
    walk would follow as one."""
    assert_equal(entry_kind(FlatKind.DIR).dtype(), 4)
    assert_equal(entry_kind(FlatKind.FILE).dtype(), 8)
    assert_equal(entry_kind(FlatKind.SYMLINK).dtype(), 10)


def test_a_file_is_vouched_for_once_its_pages_are_dropped_and_a_doubt_undoes_it() raises:
    """A new process vouches for nothing; a vouched file keeps its pages
    until a doubt, the first doubt since the vouch answering true and a
    second false; vouched again, its next doubt is a first again. Catches:
    pages kept from a process before (wrong bytes a restart cannot drop),
    or pages kept after an `EIO`."""
    var pages = Pages()
    assert_false(pages.keeps(5))
    assert_equal(pages.marked(), 0)
    pages.vouch(5)
    assert_true(pages.keeps(5))
    assert_false(pages.keeps(6))
    assert_true(pages.doubt(5))
    assert_false(pages.keeps(5))
    assert_false(pages.doubt(5))
    pages.vouch(5)
    assert_true(pages.keeps(5))
    assert_true(pages.doubt(5))
    # A file never vouched for: its first doubt is a first too.
    assert_true(pages.doubt(9))
    assert_false(pages.doubt(9))


def test_unvouch_drops_a_vouch_and_keeps_a_doubt() raises:
    """An open whose answer the kernel did not take dropped nothing: the
    vouch it made goes, a doubt is kept, and an inode with no mark stays
    without one. Catches: a file vouched for whose pages were never
    dropped."""
    var pages = Pages()
    pages.vouch(3)
    pages.unvouch(3)
    assert_false(pages.keeps(3))
    assert_equal(pages.marked(), 0)
    _ = pages.doubt(4)
    pages.unvouch(4)
    assert_false(pages.doubt(4))
    assert_equal(pages.marked(), 1)
    pages.unvouch(11)
    assert_equal(pages.marked(), 1)


def test_a_full_shard_is_emptied_before_it_takes_one_more_inode() raises:
    """With room for two inodes a shard, a third inode of the same shard
    (the same number modulo 16) empties it first; marking an inode it holds
    does not, and the other shards keep their marks. Catches: marks that
    grow with every file ever opened."""
    var pages = Pages(2)
    pages.vouch(1)
    pages.vouch(16)
    pages.vouch(32)
    pages.vouch(16)
    assert_true(pages.keeps(16))
    assert_true(pages.keeps(32))
    pages.vouch(48)
    assert_false(pages.keeps(16))
    assert_false(pages.keeps(32))
    assert_true(pages.keeps(48))
    assert_true(pages.keeps(1))
    assert_equal(pages.marked(), 2)


def test_the_drop_of_attributes_is_the_kernel_s_inval_inode_message() raises:
    """The notification is 40 bytes: its length, the code 2 in the error
    field, unique 0, then the inode, the offset -1 (attributes alone) and the
    length 0, each little-endian. Catches: a notification the kernel refuses,
    or one that drops every page (offset 0), which would wait on the pages of
    READs in flight."""
    var expected: List[UInt8] = [
        40, 0, 0, 0,
        2, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0,
        8, 7, 6, 5, 4, 3, 2, 1,
        0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        0, 0, 0, 0, 0, 0, 0, 0,
    ]
    assert_true(inval_attrs(0x0102_0304_0506_0708) == expected)
    var pages_too = inval_inode(9, 0, 4096)
    assert_equal(len(pages_too), 40)
    assert_equal(pages_too[16], 9)
    assert_equal(pages_too[24], 0)
    assert_equal(pages_too[31], 0)
    assert_equal(pages_too[33], 0x10)


def main() raises:
    test_each_refusal_of_the_core_is_the_same_errno_of_the_kernel()
    test_attributes_carry_the_kind_the_blocks_and_the_fixed_times()
    test_an_entry_is_valid_for_the_core_s_time_and_an_absent_name_is_inode_0()
    test_listed_kinds_are_their_dirent_types()
    test_a_file_is_vouched_for_once_its_pages_are_dropped_and_a_doubt_undoes_it()
    test_unvouch_drops_a_vouch_and_keeps_a_doubt()
    test_a_full_shard_is_emptied_before_it_takes_one_more_inode()
    test_the_drop_of_attributes_is_the_kernel_s_inval_inode_message()
