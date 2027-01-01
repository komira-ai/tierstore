# =============================================================================
# test_nfs_frames.mojo: the front's replies to the captured frames (the Rust
# release's crates/tierstore/src/server/treefs/nfs/wire_tests.rs, SHA-256
# 408870690e9ce46070f02b1893a91475535f48d67c427e907f661f0aab065ef0, and
# uid_tests.rs, SHA-256
# e463daecfa957e06c50f7cd3583923e0c012c1385eb0bbf1c10b417949403614, both in
# komira-ai/tierstore).
#
# The frames are the records the Rust wire client writes (wire_client.rs,
# SHA-256 748453ba63b3a4af755e5b5666e51d9fa5d6c547d50b80a2ebca86254ea2ee35),
# as komira-ai/komira captured them in src/nfs3_server/tests/
# test_wire_frames.mojo for its own tree, whose handles are eight bytes. The
# first test holds `WireClient` to them byte for byte; the others send the
# same calls, with this front's sixty-four-byte handles, to the front's file
# system over the sample tree placed at `files`, and read the replies as the
# Rust client does.
# =============================================================================

from std.testing import assert_equal, assert_true

from nfs3_server import FSF3_HOMOGENEOUS, FSF3_SYMLINK, MOUNT_PROGRAM, NFS_PROGRAM
from tierstore_trees.fs_ino import ROOT
from tierstore_trees.fs_testing import OWNER_UID, walk

from tierstore_fs.nfs_handle import handle_of
from tierstore_fs.nfs_testing import (
    ACCESS,
    CREATE,
    EPOCH,
    FSINFO,
    GETATTR,
    LINK,
    LOOKUP,
    ME_GID,
    ME_UID,
    MKDIR,
    MKNOD,
    NULL,
    READ,
    READDIRPLUS,
    READLINK,
    REMOVE,
    RENAME,
    RMDIR,
    SETATTR,
    SYMLINK,
    WRITE,
    Dec,
    NfsRig,
    WireClient,
    be32,
    be64,
    bytes_of_hex,
    fh,
    named,
    opaque,
    short_handle,
)
from tierstore_fs.testing import BIG_LEN, pattern

comptime _MNT_ROOT = (
    "80000048000000650000000000000002000186a5000000030000000100000001"
    + "0000001800000007000000047465737400000000000000000000000000000000"
    + "00000000000000012f000000"
)
comptime _GETATTR_ROOT = (
    "8000004c000000660000000000000002000186a3000000030000000100000001"
    + "00000018000000070000000474657374000004d2000000140000000000000000"
    + "00000000000000080000000000000001"
)
comptime _LOOKUP_TREES = (
    "80000058000000670000000000000002000186a3000000030000000300000001"
    + "00000018000000070000000474657374000004d2000000140000000000000000"
    + "00000000000000080000000000000001000000057472656573000000"
)
comptime _READ_TOOL = (
    "800000580000006c0000000000000002000186a3000000030000000600000001"
    + "00000018000000070000000474657374000004d2000000140000000000000000"
    + "0000000000000008000000000000000a000000000000000000000064"
)
comptime _READ_PAST_END = (
    "800000580000006e0000000000000002000186a3000000030000000600000001"
    + "00000018000000070000000474657374000004d2000000140000000000000000"
    + "0000000000000008000000000000000a000000000000000a00000064"
)
comptime _ACCESS_BIN = (
    "80000050000000700000000000000002000186a3000000030000000400000001"
    + "00000018000000070000000474657374000004d2000000140000000000000000"
    + "000000000000000800000000000000050000003f"
)
comptime _READDIRPLUS_TREE = (
    "80000064000000720000000000000002000186a3000000030000001100000001"
    + "00000018000000070000000474657374000004d2000000140000000000000000"
    + "0000000000000008000000000000000300000000000000000000000000000000"
    + "0000200000010000"
)
comptime _SETATTR_BIG = (
    "80000068000000730000000000000002000186a3000000030000000200000001"
    + "00000018000000070000000474657374000004d2000000140000000000000000"
    + "0000000000000008000000000000000400000000000000000000000000000000"
    + "000000000000000000000000"
)
comptime _LINK_H = (
    "800000600000007b0000000000000002000186a3000000030000000f00000001"
    + "00000018000000070000000474657374000004d2000000140000000000000000"
    + "0000000000000008000000000000000400000008000000000000000300000001"
    + "68000000"
)
comptime _GETATTR_NO_USER = (
    "800000340000007c0000000000000002000186a3000000030000000100000000"
    + "000000000000000000000000000000080000000000000001"
)


def _at(xid: UInt32) -> WireClient:
    """A client whose next call is `xid`."""
    var client = WireClient()
    client.xid = xid - 1
    return client^


def _read_args(handle: List[UInt8], offset: UInt64, count: UInt32) -> List[UInt8]:
    var out = fh(handle)
    be64(out, offset)
    be32(out, count)
    return out^


def _sattr() -> List[UInt8]:
    """A `sattr3` that sets nothing: six words of zero."""
    return List[UInt8](length=24, fill=UInt8(0))


def _text(bytes: List[UInt8]) raises -> String:
    return String(from_utf8=Span(bytes))


def test_the_client_writes_the_captured_frames() raises:
    """With komira's eight-byte handles, `WireClient` writes the captured
    frames of MNT `/`, GETATTR, LOOKUP, READ, ACCESS, READDIRPLUS, SETATTR,
    LINK and a GETATTR of AUTH_NONE byte for byte. Catches: a client whose
    calls are not the Rust client's (its credential, xid, record mark or
    arguments), which would make every test of this file test another
    client."""
    var mount = List[UInt8]()
    opaque(mount, "/".as_bytes())
    var client = _at(101)
    assert_equal(client.frame(MOUNT_PROGRAM, 1, True, 0, 0, mount) == bytes_of_hex(_MNT_ROOT), True, "MNT")
    client = _at(102)
    assert_equal(client.me(GETATTR, fh(short_handle(1))) == bytes_of_hex(_GETATTR_ROOT), True, "GETATTR")
    client = _at(103)
    assert_equal(client.me(LOOKUP, named(short_handle(1), "trees")) == bytes_of_hex(_LOOKUP_TREES), True, "LOOKUP")
    client = _at(108)
    assert_equal(client.me(READ, _read_args(short_handle(10), 0, 100)) == bytes_of_hex(_READ_TOOL), True, "READ")
    client = _at(110)
    var past = client.me(READ, _read_args(short_handle(10), 10, 100))
    assert_equal(past == bytes_of_hex(_READ_PAST_END), True, "READ past the end")
    client = _at(112)
    var access = fh(short_handle(5))
    be32(access, 0x3F)
    assert_equal(client.me(ACCESS, access) == bytes_of_hex(_ACCESS_BIN), True, "ACCESS")
    client = _at(114)
    var listing = fh(short_handle(3))
    be64(listing, 0)
    listing.extend(Span(List[UInt8](length=8, fill=UInt8(0))))
    be32(listing, 8192)
    be32(listing, 65536)
    assert_equal(client.me(READDIRPLUS, listing) == bytes_of_hex(_READDIRPLUS_TREE), True, "READDIRPLUS")
    client = _at(115)
    var setattr = fh(short_handle(4))
    setattr.extend(Span(_sattr()))
    be32(setattr, 0)
    assert_equal(client.me(SETATTR, setattr) == bytes_of_hex(_SETATTR_BIG), True, "SETATTR")
    client = _at(123)
    var link = fh(short_handle(4))
    link.extend(Span(named(short_handle(3), "h")))
    assert_equal(client.me(LINK, link) == bytes_of_hex(_LINK_H), True, "LINK")
    client = _at(124)
    var anonymous = client.frame(NFS_PROGRAM, GETATTR, False, 0, 0, fh(short_handle(1)))
    assert_equal(anonymous == bytes_of_hex(_GETATTR_NO_USER), True, "GETATTR of AUTH_NONE")


def test_mount_then_lookup_then_read_a_file() raises:
    """MNT `/` gives the handle of the mount's root (sixty-four bytes, of the
    epoch); GETATTR of it is a directory of mode 0711, uid 0, the root's
    number and the fixed time 1790000000; LOOKUP walks `files`, `bin`,
    `tool`, each the handle of its inode, and a missing name is NOENT with
    the directory's attributes; READ of `tool` gives its 10 bytes and eof,
    with its attributes; READ of 4096 bytes of `big.bin` at 100000 gives
    them and no eof; READ at the end of `tool` gives no bytes and eof;
    READLINK of `lib` is `bin`; ACCESS of everything gives read and execute
    on `cc`, read on `tool`, read and lookup on `bin`, lookup on the root;
    FSINFO says symlinks and homogeneous, and a read ceiling of 1 MiB.
    Catches: a mount at another handle, the namespace's mode presented as
    a tree's, a READ that misses its eof or sends bytes past the end, a
    link's target lost, or an ACCESS that grants what the mode does not."""
    var rig = NfsRig("nfs-w1")
    var root = rig.mount("/")
    assert_equal(root == handle_of(ROOT, EPOCH), True, "the root's handle")
    var got = rig.nfs(GETATTR, fh(root))
    assert_equal(got.status(), 0)
    var attr = got.body.attr()
    assert_equal(attr.kind.value, 2)
    assert_equal(attr.mode, 0o711)
    assert_equal(attr.uid, 0)
    assert_equal(attr.fileid.value, ROOT)
    assert_equal(attr.mtime.seconds, 1_790_000_000)
    assert_true(got.body.done())
    var files = rig.lookup(root, "files")
    var bin = rig.lookup(files, "bin")
    var tool = rig.lookup(bin, "tool")
    var tool_ino = walk(rig.server.fs.core(), "files/bin/tool").attr.ino
    assert_equal(tool == handle_of(tool_ino, EPOCH), True, "tool's handle")
    var big = rig.lookup(files, "big.bin")
    var lib = rig.lookup(files, "lib")
    var cc = rig.lookup(bin, "cc")
    var nope = rig.nfs(LOOKUP, named(files, "nope"))
    assert_equal(nope.status(), 2)
    assert_true(Bool(nope.body.post_op_attr()), "the directory's attributes")
    assert_true(nope.body.done())
    var read = rig.nfs(READ, _read_args(tool, 0, 100))
    assert_equal(read.status(), 0)
    var after = read.body.post_op_attr()
    assert_equal(after.value().size, 10)
    assert_equal(read.body.u32(), 10)
    assert_equal(read.body.u32(), 1)
    assert_equal(_text(read.body.opaque()), "tool bytes")
    assert_true(read.body.done())
    var middle = rig.nfs(READ, _read_args(big, 100_000, 4096))
    assert_equal(middle.status(), 0)
    _ = middle.body.post_op_attr()
    assert_equal(middle.body.u32(), 4096)
    assert_equal(middle.body.u32(), 0)
    var bytes = middle.body.opaque()
    var expected = pattern(BIG_LEN, 251)
    for i in range(4096):
        assert_equal(bytes[i], expected[100_000 + i])
    var past = rig.nfs(READ, _read_args(tool, 10, 100))
    assert_equal(past.status(), 0)
    _ = past.body.post_op_attr()
    assert_equal(past.body.u32(), 0)
    assert_equal(past.body.u32(), 1)
    assert_equal(len(past.body.opaque()), 0)
    var link = rig.nfs(READLINK, fh(lib))
    assert_equal(link.status(), 0)
    assert_true(Bool(link.body.post_op_attr()))
    assert_equal(_text(link.body.opaque()), "bin")
    var targets = [cc.copy(), tool.copy(), bin.copy(), root.copy()]
    var granted: List[UInt32] = [0x21, 0x01, 0x03, 0x02]
    for i in range(len(targets)):
        var args = fh(targets[i])
        be32(args, 0x3F)
        var reply = rig.nfs(ACCESS, args)
        assert_equal(reply.status(), 0)
        assert_true(Bool(reply.body.post_op_attr()))
        assert_equal(reply.body.u32(), granted[i], String("ACCESS of target ", i))
    var info = rig.nfs(FSINFO, fh(root))
    assert_equal(info.status(), 0)
    assert_true(Bool(info.body.post_op_attr()))
    assert_equal(info.body.u32(), 1 << 20, "rtmax")
    assert_equal(info.body.u32(), 1 << 20, "rtpref")
    info.body.skip(5 * 4 + 8 + 8)
    assert_equal(info.body.u32(), FSF3_SYMLINK | FSF3_HOMOGENEOUS)


def _entries(mut body: Dec) raises -> Tuple[List[String], List[UInt64], Bool]:
    """The names and cookies of a READDIRPLUS reply's entries, each checked:
    the cookie is the file number, the handle is the file's, the attributes
    are the file's and the tree owner's; and whether it is the end."""
    var names = List[String]()
    var cookies = List[UInt64]()
    while body.u32() == 1:
        var fileid = body.u64()
        names.append(_text(body.opaque()))
        var cookie = body.u64()
        assert_equal(cookie, fileid, "the cookie is the file number")
        cookies.append(cookie)
        var attr = body.post_op_attr()
        assert_equal(attr.value().fileid.value, fileid)
        assert_equal(attr.value().uid, OWNER_UID)
        assert_equal(body.u32(), 1, "a handle follows")
        assert_equal(body.opaque() == handle_of(fileid, EPOCH), True, "the entry's handle")
    return (names^, cookies^, body.u32() == 1)


def _listing(handle: List[UInt8], cookie: UInt64, dircount: UInt32, maxcount: UInt32) -> List[UInt8]:
    var out = fh(handle)
    be64(out, cookie)
    out.extend(Span(List[UInt8](length=8, fill=UInt8(0))))
    be32(out, dircount)
    be32(out, maxcount)
    return out^


def _joined(names: List[String]) -> String:
    var out = String()
    for i in range(len(names)):
        if i > 0:
            out += " "
        out += names[i]
    return out^


def test_readdirplus_pages_by_cookie_within_the_counts_of_the_call() raises:
    """READDIRPLUS of `files` from cookie 0 with room lists `big.bin bin
    empty.h include lib` (no `.` or `..`) and the end, each entry with its
    number as cookie, its handle and its attributes (`bin` a directory,
    `big.bin` 300000 bytes); with a maxcount of 512, or a dircount of 40, it
    pages, no page empty or above two entries or the maxcount, and the
    pages resumed at the last cookie list the same names once each.
    Catches: a listing that repeats or skips an entry when the client
    resumes, a reply above the client's counts, or dots the Mac client
    would list twice."""
    var rig = NfsRig("nfs-w2")
    var files = rig.walk("files")
    var reply = rig.nfs(READDIRPLUS, _listing(files, 0, 8192, 65536))
    assert_equal(reply.status(), 0)
    assert_true(Bool(reply.body.post_op_attr()))
    reply.body.skip(8)
    var all = _entries(reply.body)
    assert_equal(_joined(all[0]), "big.bin bin empty.h include lib")
    assert_true(all[2], "the end")
    assert_true(reply.body.done())
    var again = rig.nfs(READDIRPLUS, _listing(files, 0, 8192, 65536))
    _ = again.status()
    _ = again.body.post_op_attr()
    again.body.skip(8)
    assert_equal(again.body.u32(), 1)
    _ = again.body.u64()
    _ = again.body.opaque()
    _ = again.body.u64()
    assert_equal(again.body.post_op_attr().value().size, BIG_LEN)
    var bin = rig.nfs(GETATTR, fh(rig.lookup(files, "bin")))
    _ = bin.status()
    assert_equal(bin.body.attr().kind.value, 2)
    var counts: List[Tuple[UInt32, UInt32]] = [(UInt32(8192), UInt32(512)), (UInt32(40), UInt32(65536))]
    for c in range(len(counts)):
        var dircount = counts[c][0]
        var maxcount = counts[c][1]
        var names = List[String]()
        var cookie = UInt64(0)
        var pages = 0
        while True:
            var page = rig.nfs(READDIRPLUS, _listing(files, cookie, dircount, maxcount))
            assert_true(len(page.body.data) <= Int(maxcount), "the reply is within the maxcount")
            assert_equal(page.status(), 0)
            _ = page.body.post_op_attr()
            page.body.skip(8)
            var got = _entries(page.body)
            pages += 1
            assert_true(len(got[0]) > 0 and len(got[0]) <= 2, String("a page of ", len(got[0])))
            names.extend(got[0].copy())
            cookie = got[1][len(got[1]) - 1]
            if got[2]:
                break
            assert_true(pages < 10, "the listing ends")
        assert_true(pages > 1, "the counts page the listing")
        assert_equal(_joined(names), "big.bin bin empty.h include lib")


def test_every_write_procedure_is_rofs_and_link_and_mknod_are_unavailable() raises:
    """SETATTR, WRITE, CREATE, MKDIR, REMOVE, RMDIR, RENAME and SYMLINK, on
    a file and on `files`, are accepted and answered NFS3ERR_ROFS, as uid
    1234, 4243 and 0; LINK and MKNOD are PROC_UNAVAIL; afterwards `big.bin`
    has the same handle and its first 16 bytes. Catches: a call that
    changes a tree, or a write a client is told succeeded."""
    var rig = NfsRig("nfs-w3")
    var files = rig.walk("files")
    var big = rig.lookup(files, "big.bin")
    var users: List[Tuple[UInt32, UInt32]] = [(ME_UID, ME_GID), (UInt32(4243), UInt32(20)), (UInt32(0), UInt32(0))]
    for u in range(len(users)):
        var uid = users[u][0]
        var gid = users[u][1]
        var setattr = fh(big)
        setattr.extend(Span(_sattr()))
        be32(setattr, 0)
        var write = fh(big)
        be64(write, 0)
        be32(write, 1)
        be32(write, 0)
        opaque(write, "x".as_bytes())
        var create = named(files, "n")
        be32(create, 0)
        create.extend(Span(_sattr()))
        var mkdir = named(files, "n")
        mkdir.extend(Span(_sattr()))
        var rename = named(files, "lib")
        rename.extend(Span(named(files, "lib2")))
        var symlink = named(files, "l")
        symlink.extend(Span(_sattr()))
        opaque(symlink, "t".as_bytes())
        var procs: List[UInt32] = [SETATTR, WRITE, CREATE, MKDIR, REMOVE, RMDIR, RENAME, SYMLINK]
        var args = [setattr^, write^, create^, mkdir^, named(files, "big.bin"), named(files, "bin"), rename^, symlink^]
        for i in range(len(procs)):
            var reply = rig.nfs(procs[i], args[i], uid, gid)
            assert_equal(reply.status(), 30, String("procedure ", procs[i], " as uid ", uid))
        var link = fh(big)
        link.extend(Span(named(files, "h")))
        assert_equal(rig.nfs(LINK, link, uid, gid).accepted, 3)
        assert_equal(rig.nfs(MKNOD, named(files, "m"), uid, gid).accepted, 3)
    assert_equal(rig.lookup(files, "big.bin") == big, True, "the same handle")
    var read = rig.nfs(READ, _read_args(big, 0, 16))
    assert_equal(read.status(), 0)
    _ = read.body.post_op_attr()
    assert_equal(read.body.u32(), 16)
    assert_equal(read.body.u32(), 0)
    var bytes = read.body.opaque()
    for i in range(16):
        assert_equal(bytes[i], UInt8(i % 251))


def test_a_call_of_any_uid_is_served() raises:
    """GETATTR of the root, the walk to `files/bin/tool` and a READ of it
    are answered alike for uids 4242, 4243, 0, 501, 65534 and the largest.
    Catches: a front that serves only the tree's owner, which the jobs that
    read the mount are not."""
    var rig = NfsRig("nfs-uids")
    var users: List[Tuple[UInt32, UInt32]] = [
        (UInt32(4242), UInt32(20)),
        (UInt32(4243), UInt32(20)),
        (UInt32(0), UInt32(0)),
        (UInt32(501), UInt32(20)),
        (UInt32(65534), UInt32(65534)),
        (UInt32.MAX, UInt32(0)),
    ]
    var root = rig.mount("/")
    for u in range(len(users)):
        var uid = users[u][0]
        var gid = users[u][1]
        var got = rig.nfs(GETATTR, fh(root), uid, gid)
        assert_equal(got.status(), 0)
        assert_equal(got.body.attr().fileid.value, ROOT)
        assert_true(got.body.done())
        var at = root.copy()
        for name in [String("files"), String("bin"), String("tool")]:
            var looked = rig.nfs(LOOKUP, named(at, name), uid, gid)
            assert_equal(looked.status(), 0, String("LOOKUP ", name, " as uid ", uid))
            at = looked.body.opaque()
        var read = rig.nfs(READ, _read_args(at, 0, 100), uid, gid)
        assert_equal(read.status(), 0)
        _ = read.body.post_op_attr()
        assert_equal(read.body.u32(), 10)
        assert_equal(read.body.u32(), 1)
        assert_equal(_text(read.body.opaque()), "tool bytes")


def test_a_call_that_names_no_user_is_acces_with_empty_bodies() raises:
    """A call of AUTH_NONE is answered NFS3ERR_ACCES and as many zero words
    as the procedure's failure carries: GETATTR none, LOOKUP and READ one,
    WRITE two, RENAME four, and nothing is read; LINK and MKNOD are
    PROC_UNAVAIL; NULL is answered with no body; MNT `/` still gives the
    root. Catches: a file served to a call that names nobody, or a refusal
    whose body a client cannot parse."""
    var rig = NfsRig("nfs-anonymous")
    var root = rig.mount("/")
    var files = rig.walk("files")
    var big = rig.lookup(files, "big.bin")
    var write = fh(big)
    be64(write, 0)
    be32(write, 1)
    be32(write, 0)
    opaque(write, "x".as_bytes())
    var rename = named(files, "lib")
    rename.extend(Span(named(files, "lib2")))
    var procs: List[UInt32] = [GETATTR, LOOKUP, READ, WRITE, RENAME]
    var args = [fh(root), named(files, "bin"), _read_args(big, 0, 100), write^, rename^]
    var words = [0, 1, 1, 2, 4]
    for i in range(len(procs)):
        var reply = rig.anonymous(procs[i], args[i])
        assert_equal(reply.status(), 13, String("procedure ", procs[i]))
        for _ in range(words[i]):
            assert_equal(reply.body.u32(), 0)
        assert_true(reply.body.done(), String("the body of procedure ", procs[i]))
    assert_equal(rig.anonymous(LINK, fh(big)).accepted, 3)
    assert_equal(rig.anonymous(MKNOD, named(files, "m")).accepted, 3)
    var null = rig.anonymous(NULL, List[UInt8]())
    assert_equal(null.accepted, 0)
    assert_true(null.body.done())
    var mount = List[UInt8]()
    opaque(mount, "/".as_bytes())
    var mnt = rig.answer(rig.client.frame(MOUNT_PROGRAM, 1, False, 0, 0, mount))
    assert_equal(mnt.status(), 0)
    assert_equal(mnt.body.opaque() == root, True, "MNT of AUTH_NONE gives the root")
    assert_equal(rig.server.fs.core().spans().asks, 0, "nothing was read")


def test_access_and_getattr_give_the_presented_modes() raises:
    """As uid 4243 gid 99, neither the tree's owner nor in its group, ACCESS
    of everything gives read and execute on `cc`, read on `big.bin` and
    lookup on the root, and GETATTR of the root is mode 0711. Catches: a
    mode that shuts out the jobs' users, or a namespace that can be
    listed."""
    var rig = NfsRig("nfs-modes")
    var root = rig.mount("/")
    var files = rig.walk("files")
    var cc = rig.walk("files/bin/cc")
    var big = rig.lookup(files, "big.bin")
    var targets = [cc^, big^, root.copy()]
    var granted: List[UInt32] = [0x21, 0x01, 0x02]
    for i in range(len(targets)):
        var args = fh(targets[i])
        be32(args, 0x3F)
        var reply = rig.nfs(ACCESS, args, 4243, 99)
        assert_equal(reply.status(), 0)
        _ = reply.body.post_op_attr()
        assert_equal(reply.body.u32(), granted[i], String("target ", i))
    var got = rig.nfs(GETATTR, fh(root), 4243, 99)
    assert_equal(got.status(), 0)
    assert_equal(got.body.attr().mode, 0o711)


def test_dot_and_dotdot_walk_up_to_the_mount_root() raises:
    """LOOKUP of `.` in `bin` is `bin`; of `..` in `bin` is `files`, in
    `files` the root, in the root the root. Catches: a `..` that leaves the
    mount or that the Mac client resolves to the wrong directory."""
    var rig = NfsRig("nfs-dots")
    var root = rig.mount("/")
    var files = rig.walk("files")
    var bin = rig.lookup(files, "bin")
    assert_equal(rig.lookup(bin, ".") == bin, True, "`.` of bin")
    assert_equal(rig.lookup(bin, "..") == files, True, "`..` of bin")
    assert_equal(rig.lookup(files, "..") == root, True, "`..` of files")
    assert_equal(rig.lookup(root, "..") == root, True, "`..` of the root")


def test_a_handle_of_another_boot_is_stale_and_one_of_the_release_before_is_served() raises:
    """GETATTR of the root's handle of another epoch is NFS3ERR_STALE with
    no attributes; of its first twelve bytes alone it is served; of
    thirteen bytes it is NFS3ERR_BADHANDLE; a handle of a tree number the
    table does not know is NFS3ERR_STALE; a READ of another epoch's handle
    is NFS3ERR_STALE with no attributes. Catches: a handle of a boot that is
    gone that names a file of this one."""
    var rig = NfsRig("nfs-stale")
    var stale = rig.nfs(GETATTR, fh(handle_of(ROOT, EPOCH ^ 1)))
    assert_equal(stale.status(), 70)
    assert_true(stale.body.done())
    var twelve = handle_of(ROOT, EPOCH)
    twelve.resize(12, 0)
    var served = rig.nfs(GETATTR, fh(twelve))
    assert_equal(served.status(), 0)
    assert_equal(served.body.attr().fileid.value, ROOT)
    var thirteen = handle_of(ROOT, EPOCH)
    thirteen.resize(13, 0)
    var refused = rig.nfs(GETATTR, fh(thirteen))
    assert_equal(refused.status(), 10001)
    var gone = rig.nfs(GETATTR, fh(handle_of(UInt64(9) << 24, EPOCH)))
    assert_equal(gone.status(), 70)
    var args = fh(handle_of(ROOT, EPOCH ^ 1))
    be64(args, 0)
    be32(args, 10)
    var stale_read = rig.nfs(READ, args)
    assert_equal(stale_read.status(), 70)
    assert_true(not stale_read.body.post_op_attr(), "a READ refused STALE has no attributes")
    assert_true(stale_read.body.done())


def test_a_reply_read_past_its_end_raises_naming_where_it_ends() raises:
    """A reply of two bytes read as a four-byte number raises `the reply ends
    at 2, before 4 bytes at 0`. Catches: a reader of replies that runs past
    its data and gives bytes that were never sent."""
    var data = List[UInt8]()
    data.append(1)
    data.append(2)
    var dec = Dec(data^)
    var said = String()
    try:
        _ = dec.u32()
    except e:
        said = String(e)
    assert_equal(said, "the reply ends at 2, before 4 bytes at 0")


def main() raises:
    test_the_client_writes_the_captured_frames()
    test_mount_then_lookup_then_read_a_file()
    test_readdirplus_pages_by_cookie_within_the_counts_of_the_call()
    test_every_write_procedure_is_rofs_and_link_and_mknod_are_unavailable()
    test_a_call_of_any_uid_is_served()
    test_a_call_that_names_no_user_is_acces_with_empty_bodies()
    test_access_and_getattr_give_the_presented_modes()
    test_dot_and_dotdot_walk_up_to_the_mount_root()
    test_a_handle_of_another_boot_is_stale_and_one_of_the_release_before_is_served()
    test_a_reply_read_past_its_end_raises_naming_where_it_ends()
