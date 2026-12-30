# =============================================================================
# test_readdir.mojo: OPENDIR, READDIR, READDIRPLUS and RELEASEDIR answered on
# a fake channel (the Rust release's crates/tierstore/src/server/treefs/
# node_fs_tests.rs: `plain_listing`, `readdirplus_lists_entries`,
# `a_listing_is_cut_by_a_short_buffer`, `listing_refusals`,
# `a_name_the_kernel_refuses_is_eio`).
# =============================================================================

from std.testing import assert_equal, assert_true

from fuse import FOPEN_CACHE_DIR, Dirent, DirentPlus, OpenIn, OpenOut, Opcode, ReadIn
from tierstore_trees import TREES, TREE_TTL_S
from tierstore_trees.fs_testing import at_paths, empty_core, place
from tstr_codec import NewEntry, TreeDigest, TreeLimits, build_tree

from tierstore_fs.testing import FsAdapter, Rig, RIG_MAX_READ


@fieldwise_init
struct _Listed(Copyable, Movable):
    var ino: UInt64
    var off: UInt64
    var typ: UInt32
    var name: String
    var nodeid: UInt64


def _listed(body: List[UInt8], plus: Bool) raises -> List[_Listed]:
    """The records of a listing's payload, each padded to 8 bytes."""
    var out = List[_Listed]()
    var at = 0
    while at < len(body):
        var nodeid = UInt64(0)
        var start = at
        if plus:
            var record = DirentPlus.decode(Span(body)[at:])
            nodeid = record.entry_out.nodeid
            assert_equal(record.entry_out.entry_valid, TREE_TTL_S)
            start = at + DirentPlus.SIZE - Dirent.SIZE
        var dirent = Dirent.decode(Span(body)[start:])
        var name_at = start + Dirent.SIZE
        var name = String(from_utf8=Span(body)[name_at : name_at + Int(dirent.namelen)])
        out.append(_Listed(dirent.ino, dirent.off, dirent.typ, name, nodeid))
        at = (name_at + Int(dirent.namelen) + 7) & ~7
    return out^


def _list(mut rig: Rig, ino: UInt64, offset: UInt64, size: Int, plus: Bool) raises -> List[_Listed]:
    var opcode = Opcode.READDIRPLUS.code() if plus else Opcode.READDIR.code()
    var reply = rig.ask(opcode, ino, ReadIn(offset=offset, size=UInt32(size)).encode())
    assert_equal(reply.errno, 0)
    return _listed(reply.body, plus)


def test_a_plain_listing_is_dot_dotdot_then_the_names_with_their_types() raises:
    """READDIR of the sample tree's root lists `.`, `..`, then `big.bin`,
    `bin`, `empty.h`, `include`, `lib`, at the positions 1 to 7, typed
    directory 4, file 8, link 10, each with the inode a LOOKUP gives.
    Catches: a link typed as a file, positions that repeat or skip an entry
    when the kernel resumes, or the inode of another entry."""
    var rig = Rig("tsfs-readdir")
    var root = rig.ino("files")
    var got = _list(rig, root, 0, 4096, False)
    var names: List[String] = [".", "..", "big.bin", "bin", "empty.h", "include", "lib"]
    var types: List[UInt32] = [4, 4, 8, 4, 8, 4, 10]
    assert_equal(len(got), len(names))
    for i in range(len(names)):
        assert_equal(got[i].name, names[i])
        assert_equal(got[i].typ, types[i])
        assert_equal(got[i].off, UInt64(i + 1))
    assert_equal(got[0].ino, root)
    for i in range(2, len(names)):
        assert_equal(got[i].ino, rig.ino(String("files/", names[i])))


def test_a_listing_resumes_at_its_offset() raises:
    """READDIR from position 3 starts at `bin`, the entry after the one at
    position 3; from position 7, past the last, it lists nothing. Catches: a
    resumed listing that repeats an entry or loses one."""
    var rig = Rig("tsfs-readdir-resume")
    var root = rig.ino("files")
    var got = _list(rig, root, 3, 4096, False)
    assert_equal(len(got), 4)
    assert_equal(got[0].name, "bin")
    assert_equal(got[0].off, 4)
    assert_equal(len(_list(rig, root, 7, 4096, False)), 0)


def test_readdirplus_lists_each_entry_with_its_lookup() raises:
    """READDIRPLUS of `bin` carries, beside each name, the entry a LOOKUP
    answers: its inode and the core's validity. Catches: an entry whose
    attributes are of another inode, which the kernel keeps in place of a
    LOOKUP."""
    var rig = Rig("tsfs-readdirplus")
    var bin = rig.ino("files/bin")
    var got = _list(rig, bin, 0, 4096, True)
    assert_equal(len(got), 4)
    assert_equal(got[0].name, ".")
    assert_equal(got[0].nodeid, bin)
    assert_equal(got[1].name, "..")
    assert_equal(got[1].nodeid, rig.ino("files"))
    assert_equal(got[2].name, "cc")
    assert_equal(got[2].nodeid, rig.ino("files/bin/cc"))
    assert_equal(got[3].name, "tool")
    assert_equal(got[3].typ, 8)
    assert_equal(got[3].nodeid, rig.ino("files/bin/tool"))


def test_a_listing_is_cut_by_a_short_buffer() raises:
    """A READDIR of 32 bytes holds `.` alone (24 bytes and its name, padded
    to 32); one of 31 holds nothing and is still a success; a READDIRPLUS of
    the size of one record holds one. Catches: a record written past the
    kernel's buffer, or a listing refused when nothing fits."""
    var rig = Rig("tsfs-readdir-short")
    var root = rig.ino("files")
    var one = _list(rig, root, 0, 32, False)
    assert_equal(len(one), 1)
    assert_equal(one[0].name, ".")
    assert_equal(len(_list(rig, root, 0, 31, False)), 0)
    var plus = _list(rig, root, 2, DirentPlus.SIZE + 8, True)
    assert_equal(len(plus), 1)
    assert_equal(plus[0].name, "big.bin")


def test_opendir_caches_the_listing_and_listing_refusals_are_the_core_s() raises:
    """OPENDIR of a directory answers `FOPEN_CACHE_DIR`; of the `trees`
    namespace `EACCES`; of a file `ENOTDIR`, and so does READDIR of a file;
    RELEASEDIR answers success. Catches: the namespace listable by jobs, or
    a file listed as a directory."""
    var rig = Rig("tsfs-opendir")
    var reply = rig.ask(Opcode.OPENDIR.code(), rig.ino("files/include"), OpenIn().encode())
    assert_equal(reply.errno, 0)
    assert_equal(OpenOut.decode(reply.body).open_flags, FOPEN_CACHE_DIR)
    reply = rig.ask(Opcode.OPENDIR.code(), TREES, OpenIn().encode())
    assert_equal(reply.errno, 13)
    var file = rig.ino("files/include/a.h")
    reply = rig.ask(Opcode.OPENDIR.code(), file, OpenIn().encode())
    assert_equal(reply.errno, 20)
    reply = rig.ask(Opcode.READDIR.code(), file, ReadIn(size=4096).encode())
    assert_equal(reply.errno, 20)
    reply = rig.ask(Opcode.RELEASEDIR.code(), rig.ino("files/include"), ReadIn().encode())
    assert_equal(reply.errno, 0)
    assert_equal(len(reply.body), 0)


def test_a_listing_with_a_name_the_kernel_refuses_is_eio() raises:
    """A tree holding a name of 1025 bytes, longer than the kernel takes,
    lists `EIO` (plain and plus). Catches: a listing cut silently at that
    name, which a job would read as a directory without the rest."""
    var core = empty_core("tsfs-readdir-long")
    var long = String()
    for _ in range(1025):
        long += "x"
    var entries = List[NewEntry]()
    entries.append(NewEntry.file(long, TreeDigest.of(Span(List[UInt8]())), 0))
    _ = place(core, build_tree(None, entries, TreeLimits()), at_paths("long"))
    var rig = Rig("tsfs-readdir-long-rig")
    rig.fs = FsAdapter(core^, RIG_MAX_READ)
    var root = rig.ino("long")
    var reply = rig.ask(Opcode.READDIR.code(), root, ReadIn(size=8192).encode())
    assert_equal(reply.errno, 5)
    reply = rig.ask(Opcode.READDIRPLUS.code(), root, ReadIn(size=8192).encode())
    assert_equal(reply.errno, 5)


def main() raises:
    test_a_plain_listing_is_dot_dotdot_then_the_names_with_their_types()
    test_a_listing_resumes_at_its_offset()
    test_readdirplus_lists_each_entry_with_its_lookup()
    test_a_listing_is_cut_by_a_short_buffer()
    test_opendir_caches_the_listing_and_listing_refusals_are_the_core_s()
    test_a_listing_with_a_name_the_kernel_refuses_is_eio()
