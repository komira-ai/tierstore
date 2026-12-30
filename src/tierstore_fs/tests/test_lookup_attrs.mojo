# =============================================================================
# test_lookup_attrs.mojo: LOOKUP, GETATTR and READLINK answered on a fake
# channel (the Rust release's crates/tierstore/src/server/treefs/
# node_fs_tests.rs: `lookup_answers_found_absent_and_the_namespace`,
# `a_name_that_is_not_utf8_is_not_there`, `getattr_and_readlink`). Every
# answer is checked against the tree core's own answer for the same name, so
# the adapter is seen to pass the core's decisions on unchanged.
# =============================================================================

from std.testing import assert_equal, assert_true

from fuse import AttrOut, EntryOut, GetattrIn, Opcode
from tierstore_trees import NAMESPACE_MODE, ROOT, TREES, TREE_TTL_S
from tierstore_trees.fs_testing import OWNER_GID, OWNER_UID

from tierstore_fs.answers import FIXED_MTIME
from tierstore_fs.testing import CC_LEN, Rig, name_body


def test_a_found_name_is_its_entry_with_the_core_s_attributes_and_time() raises:
    """LOOKUP of `cc` in `bin` answers the inode the core gives, mode 0100755,
    3000 bytes in 6 blocks, the owner of the node file, valid for the core's
    time, on the request's unique. Catches: an entry of the wrong inode (the
    kernel would read another file's bytes under the name), or the attributes
    of a cached entry of another file."""
    var rig = Rig("tsfs-lookup-found")
    var bin = rig.ino("files/bin")
    var cc = rig.ino("files/bin/cc")
    var reply = rig.ask(Opcode.LOOKUP.code(), bin, name_body("cc"))
    assert_equal(reply.errno, 0)
    assert_equal(len(reply.body), EntryOut.SIZE)
    var entry = EntryOut.decode(reply.body)
    assert_equal(entry.nodeid, cc)
    assert_equal(entry.generation, 0)
    assert_equal(entry.entry_valid, TREE_TTL_S)
    assert_equal(entry.attr_valid, TREE_TTL_S)
    assert_equal(entry.attr.ino, cc)
    assert_equal(entry.attr.mode, 0o100755)
    assert_equal(entry.attr.size, UInt64(CC_LEN))
    assert_equal(entry.attr.blocks, 6)
    assert_equal(entry.attr.nlink, 1)
    assert_equal(entry.attr.uid, OWNER_UID)
    assert_equal(entry.attr.gid, OWNER_GID)
    assert_equal(entry.attr.mtime, FIXED_MTIME)


def test_an_absent_name_is_a_negative_entry_valid_for_the_core_s_time() raises:
    """LOOKUP of a name no tree has answers success with inode 0, valid for
    exactly the time the core gives an absence. Catches: an absence answered
    `ENOENT`, which the kernel does not keep, so every probe of a missing
    header reaches the node again."""
    var rig = Rig("tsfs-lookup-absent")
    var root = rig.ino("files")
    var looked = rig.fs.core().lookup(root, "nope.h")
    assert_true(not looked.found)
    var reply = rig.ask(Opcode.LOOKUP.code(), root, name_body("nope.h"))
    assert_equal(reply.errno, 0)
    var entry = EntryOut.decode(reply.body)
    assert_equal(entry.nodeid, 0)
    assert_equal(entry.entry_valid, looked.absent_ttl_s)
    assert_equal(entry.attr_valid, looked.absent_ttl_s)


def test_the_trees_namespace_is_a_directory_of_mode_0711() raises:
    """LOOKUP of `trees` in the mount's root answers the namespace's inode, a
    directory of mode 0711 with the owner the core gives it. Catches: a
    namespace that others could list, or that is not a directory."""
    var rig = Rig("tsfs-lookup-trees")
    var core_says = rig.fs.core().getattr(TREES)
    var reply = rig.ask(Opcode.LOOKUP.code(), ROOT, name_body("trees"))
    assert_equal(reply.errno, 0)
    var entry = EntryOut.decode(reply.body)
    assert_equal(entry.nodeid, TREES)
    assert_equal(entry.attr.mode, UInt32(0o040000) | UInt32(NAMESPACE_MODE))
    assert_equal(entry.attr.uid, core_says.attr.uid)
    assert_equal(entry.attr.gid, core_says.attr.gid)


def test_a_name_that_is_not_utf8_is_not_there() raises:
    """LOOKUP of the bytes 0xFF 0xFE is `ENOENT`, where the core would answer
    an absent name with success. Catches: a name the adapter cannot read
    passed on as another name (lossy decoding finds a file the job did not
    ask for)."""
    var rig = Rig("tsfs-lookup-utf8")
    var body: List[UInt8] = [0xFF, 0xFE, 0]
    var reply = rig.ask(Opcode.LOOKUP.code(), rig.ino("files"), body)
    assert_equal(reply.errno, 2)
    assert_equal(len(reply.body), 0)


def test_a_lookup_the_core_refuses_is_its_errno() raises:
    """LOOKUP in a file is `ENOTDIR`; LOOKUP in an inode no tree has is
    `ENOENT`. Catches: a refusal answered as an absent name, which the
    kernel would keep as a negative entry of a parent that is not a
    directory."""
    var rig = Rig("tsfs-lookup-refused")
    var reply = rig.ask(Opcode.LOOKUP.code(), rig.ino("files/big.bin"), name_body("x"))
    assert_equal(reply.errno, 20)
    var gone = rig.ino("files/lib") + 1000
    reply = rig.ask(Opcode.LOOKUP.code(), gone, name_body("x"))
    assert_equal(reply.errno, 2)


def test_getattr_answers_the_core_s_attributes_and_time() raises:
    """GETATTR of `big.bin` answers 300000 bytes in 586 blocks, mode 0100644,
    valid for the core's time; GETATTR of a directory carries its links; of
    an inode no tree has, `ENOENT`. Catches: attributes of the wrong inode
    or a validity of 0, which has the kernel ask for every stat."""
    var rig = Rig("tsfs-getattr")
    var big = rig.ino("files/big.bin")
    var reply = rig.ask(Opcode.GETATTR.code(), big, GetattrIn().encode())
    assert_equal(reply.errno, 0)
    assert_equal(len(reply.body), AttrOut.SIZE)
    var out = AttrOut.decode(reply.body)
    assert_equal(out.attr_valid, TREE_TTL_S)
    assert_equal(out.attr_valid_nsec, 0)
    assert_equal(out.attr.ino, big)
    assert_equal(out.attr.size, 300_000)
    assert_equal(out.attr.blocks, 586)
    assert_equal(out.attr.mode, 0o100644)
    var bin = rig.ino("files/bin")
    var core_says = rig.fs.core().getattr(bin)
    reply = rig.ask(Opcode.GETATTR.code(), bin, GetattrIn().encode())
    out = AttrOut.decode(reply.body)
    assert_equal(out.attr.mode, UInt32(0o040000) | UInt32(core_says.attr.perm))
    assert_equal(out.attr.nlink, core_says.attr.nlink)
    reply = rig.ask(Opcode.GETATTR.code(), big + 1000, GetattrIn().encode())
    assert_equal(reply.errno, 2)


def test_readlink_answers_the_target_and_refuses_what_is_not_a_link() raises:
    """READLINK of `lib` answers the bytes `bin` and nothing more; of a file,
    `EINVAL`. Catches: a target with a NUL or a length past its bytes, which
    the kernel would take into the path it resolves."""
    var rig = Rig("tsfs-readlink")
    var reply = rig.ask(Opcode.READLINK.code(), rig.ino("files/lib"), List[UInt8]())
    assert_equal(reply.errno, 0)
    var expected: List[UInt8] = [98, 105, 110]
    assert_true(reply.body == expected)
    reply = rig.ask(Opcode.READLINK.code(), rig.ino("files/empty.h"), List[UInt8]())
    assert_equal(reply.errno, 22)


def main() raises:
    test_a_found_name_is_its_entry_with_the_core_s_attributes_and_time()
    test_an_absent_name_is_a_negative_entry_valid_for_the_core_s_time()
    test_the_trees_namespace_is_a_directory_of_mode_0711()
    test_a_name_that_is_not_utf8_is_not_there()
    test_a_lookup_the_core_refuses_is_its_errno()
    test_getattr_answers_the_core_s_attributes_and_time()
    test_readlink_answers_the_target_and_refuses_what_is_not_a_link()
