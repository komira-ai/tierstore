# =============================================================================
# test_refusals.mojo: what the adapter refuses, and STATFS, on a fake channel
# (the Rust release's crates/tierstore/src/server/treefs/node_fs_tests.rs:
# `every_write_is_erofs`, `what_the_adapter_does_not_serve_is_enosys`,
# `malformed_requests`, `statfs`).
# =============================================================================

from std.testing import assert_equal

from fuse import FlushIn, FsyncIn, InitIn, Opcode, StatfsOut

from tierstore_fs.testing import Rig, name_body, zeros


def _with_names(var head: List[UInt8], first: String, second: String = String()) -> List[UInt8]:
    head.extend(name_body(first))
    if second.byte_length() > 0:
        head.extend(name_body(second))
    return head^


def test_every_request_that_would_change_a_tree_is_erofs() raises:
    """SETATTR, MKNOD, MKDIR, UNLINK, RMDIR, SYMLINK, RENAME, RENAME2, LINK,
    WRITE, CREATE, SETXATTR and REMOVEXATTR, each with a body of its shape,
    are `EROFS`, and the tree is unchanged. Catches: a write answered
    `ENOSYS`, which tools read as a missing feature and work around, or one
    let through."""
    var rig = Rig("tsfs-erofs")
    var dir = rig.ino("files/include")
    var file = rig.ino("files/include/a.h")
    var cases = List[Tuple[UInt32, UInt64, List[UInt8]]]()
    cases.append((Opcode.SETATTR.code(), file, zeros(88)))
    cases.append((Opcode.MKNOD.code(), dir, _with_names(zeros(16), "n")))
    cases.append((Opcode.MKDIR.code(), dir, _with_names(zeros(8), "d")))
    cases.append((Opcode.UNLINK.code(), dir, name_body("a.h")))
    cases.append((Opcode.RMDIR.code(), rig.ino("files"), name_body("include")))
    cases.append((Opcode.SYMLINK.code(), dir, _with_names(List[UInt8](), "l", "a.h")))
    cases.append((Opcode.RENAME.code(), dir, _with_names(zeros(8), "a.h", "b.h")))
    cases.append((Opcode.RENAME2.code(), dir, _with_names(zeros(16), "a.h", "b.h")))
    cases.append((Opcode.LINK.code(), dir, _with_names(zeros(8), "h")))
    cases.append((Opcode.WRITE.code(), file, zeros(40)))
    cases.append((Opcode.CREATE.code(), dir, _with_names(zeros(16), "c.h")))
    cases.append((Opcode.SETXATTR.code(), file, _with_names(zeros(16), "user.x", "v")))
    cases.append((Opcode.REMOVEXATTR.code(), file, name_body("user.x")))
    for i in range(len(cases)):
        var reply = rig.ask(cases[i][0], cases[i][1], cases[i][2])
        assert_equal(reply.errno, 30, String("opcode ", cases[i][0]))
        assert_equal(len(reply.body), 0)
    assert_equal(rig.ino("files/include/a.h"), file)
    assert_equal(rig.fs.core().open_files(), 0)


def test_what_the_adapter_does_not_serve_is_enosys() raises:
    """FLUSH and FSYNC, the session's own INIT, DESTROY, INTERRUPT, FORGET
    and BATCH_FORGET when they reach the adapter, GETXATTR (22, which komira's
    `fuse` does not decode) and an opcode of 1000 are `ENOSYS`. Catches: an
    opcode answered success with no payload, which the kernel reads as a
    reply of the wrong size, or not answered at all (a hung syscall)."""
    var rig = Rig("tsfs-enosys")
    var file = rig.ino("files/big.bin")
    var cases = List[Tuple[UInt32, List[UInt8]]]()
    cases.append((Opcode.FLUSH.code(), FlushIn().encode()))
    cases.append((Opcode.FSYNC.code(), FsyncIn().encode()))
    cases.append((Opcode.INIT.code(), InitIn(major=7, minor=45).encode()))
    cases.append((Opcode.DESTROY.code(), List[UInt8]()))
    cases.append((Opcode.INTERRUPT.code(), zeros(8)))
    cases.append((Opcode.FORGET.code(), zeros(8)))
    cases.append((Opcode.BATCH_FORGET.code(), zeros(8)))
    cases.append((UInt32(22), _with_names(zeros(8), "user.x")))
    cases.append((UInt32(1000), List[UInt8]()))
    for i in range(len(cases)):
        var reply = rig.ask(cases[i][0], file, cases[i][1])
        assert_equal(reply.errno, 38, String("opcode ", cases[i][0]))


def test_a_request_whose_body_does_not_read_is_eio() raises:
    """A GETATTR of a 3-byte body and a LOOKUP whose name has no NUL are
    `EIO`. Catches: a body read past its end, or a malformed request left
    unanswered."""
    var rig = Rig("tsfs-malformed")
    var reply = rig.ask(Opcode.GETATTR.code(), rig.ino("files"), zeros(3))
    assert_equal(reply.errno, 5)
    var no_nul: List[UInt8] = [98, 105, 110]
    reply = rig.ask(Opcode.LOOKUP.code(), rig.ino("files"), no_nul)
    assert_equal(reply.errno, 5)


def test_statfs_answers_no_blocks_of_512_and_names_of_255() raises:
    """STATFS answers a block size of 512, names of up to 255 bytes and no
    blocks or files. Catches: a size `df` divides by zero on, or a name
    limit that has tools refuse names the trees hold."""
    var rig = Rig("tsfs-statfs")
    var reply = rig.ask(Opcode.STATFS.code(), rig.ino("files"), List[UInt8]())
    assert_equal(reply.errno, 0)
    assert_equal(len(reply.body), StatfsOut.SIZE)
    var st = StatfsOut.decode(reply.body).st
    assert_equal(st.bsize, 512)
    assert_equal(st.namelen, 255)
    assert_equal(st.blocks, 0)
    assert_equal(st.files, 0)


def main() raises:
    test_every_request_that_would_change_a_tree_is_erofs()
    test_what_the_adapter_does_not_serve_is_enosys()
    test_a_request_whose_body_does_not_read_is_eio()
    test_statfs_answers_no_blocks_of_512_and_names_of_255()
