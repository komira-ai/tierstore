# =============================================================================
# test_nfs_fs.mojo: the file system the NFS front serves, asked directly (the
# Rust release's crates/tierstore/src/server/treefs/nfs/fs_tests.rs and
# fdcache_tests.rs), over the sample tree placed at `files` (testing.mojo),
# whose entries are the tree owner's (uid 1000, gid 1001). Its READs fill a
# file in the READ that opens it, as a test's do, or, deferred as the
# front's, ask for the fill, which the test runs and lands by hand.
# =============================================================================

from std.testing import assert_equal, assert_true

from nfs3_server import ACCESS3_DELETE, ACCESS3_EXECUTE, ACCESS3_EXTEND, ACCESS3_LOOKUP, ACCESS3_MODIFY, ACCESS3_READ
from nfs3_server import AuthSys, DirPage, FileId, NfsError, NfsStatus
from tierstore_cache import FlatKind
from tierstore_trees import Attr, FsErrno
from tierstore_trees.fs_ino import ROOT, TREES, ino_of, tree_of_ino
from tierstore_trees.fs_placed import dir_ino
from tierstore_trees.fs_testing import OWNER_GID, OWNER_UID, at_paths, empty_core, place, walk
from tierstore_trees.testing import write_file
from tstr_codec import BlobSource, NewEntry, TreeDigest, TreeLimits, build_tree

from tierstore_fs.nfs_files import OpenFiles
from tierstore_fs.nfs_fs import MOST_FILLS, class_bits, fattr, fill, granted, handled, presented, status_of
from tierstore_fs.nfs_testing import EPOCH, TestNfs, nfs_of
from tierstore_fs.testing import BIG_LEN, CC_LEN, pattern, sample_core

comptime _ALL: UInt32 = 0x3F


def _auth(uid: UInt32, gid: UInt32) -> AuthSys:
    return AuthSys(7, List[UInt8](), uid, gid, List[UInt32]())


def _auth_in(uid: UInt32, gid: UInt32, gids: List[UInt32]) -> AuthSys:
    return AuthSys(7, List[UInt8](), uid, gid, gids.copy())


def _ino(mut fs: TestNfs, path: String) raises -> UInt64:
    return walk(fs.core(), path).attr.ino


def _status(code: NfsStatus) -> UInt32:
    return code.value


def _lookup_said(mut fs: TestNfs, dir: UInt64, name: List[UInt8]) -> UInt32:
    """The status a LOOKUP is refused with, or 0."""
    try:
        _ = fs.lookup(FileId(dir), name)
    except e:
        return e.status.value
    return 0


def _name(text: String) -> List[UInt8]:
    var out = List[UInt8]()
    out.extend(text.as_bytes())
    return out^


def _getattr_said(mut fs: TestNfs, ino: UInt64) -> UInt32:
    try:
        _ = fs.getattr(FileId(ino))
    except e:
        return e.status.value
    return 0


def _read(mut fs: TestNfs, ino: UInt64, offset: UInt64, count: Int) raises -> List[UInt8]:
    var into = List[UInt8]()
    fs.read(FileId(ino), offset, count, into)
    return into^


def _page(mut fs: TestNfs, dir: UInt64, after: UInt64, most: Int) raises NfsError -> DirPage:
    var page = DirPage()
    fs.readdir(FileId(dir), FileId(after), most, page)
    return page^


def _names(page: DirPage) raises -> String:
    var out = String()
    for i in range(len(page.entries)):
        if i > 0:
            out += " "
        out += String(from_utf8=Span(page.entries[i].name))
    return out^


def test_presented_gives_the_owners_read_and_execute_to_everyone_and_never_write() raises:
    """The stored mode is shown with the owner's read and execute given to
    the group and others, no set-id or sticky bit, and no write the owner
    lacks: 0600 0644, 0700 0755, 0400 0444, 0500 0555, 0200 0200, 0100
    0111, 0640 0644, 0750 0755, 04755 0755, 02755 0755, 01777 0777, 06000
    0, 0 0, 0644, 0755, 0777 as they are. Catches: a file of the tree's
    owner that the jobs' users cannot read, or a setuid bit on the mount."""
    var stored: List[UInt16] = [
        0o600, 0o700, 0o400, 0o500, 0o200, 0o100, 0o640, 0o750, 0o4755, 0o2755, 0o1777, 0o6000, 0, 0o644, 0o755, 0o777
    ]
    var shown: List[UInt32] = [
        0o644, 0o755, 0o444, 0o555, 0o200, 0o111, 0o644, 0o755, 0o755, 0o755, 0o777, 0, 0, 0o644, 0o755, 0o777
    ]
    for i in range(len(stored)):
        assert_equal(presented(stored[i]), shown[i], String("stored ", stored[i]))


def test_a_caller_gets_the_bits_of_the_first_class_it_is_in() raises:
    """For a file of uid 10, gid 20, stored mode 0461, shown 0465 (the
    owner's read given to the group and to others), whose three classes
    differ: the owner gets 4 whatever its groups, a caller of gid 20 or with
    20 among its groups gets the group's 6, any other the others' 5.
    Catches: a caller judged by a later class than the first it is in (the
    owner as a member of the group, a member of the group as another), or
    groups ignored."""
    var attr = Attr(ino_of(1, 9), FlatKind.FILE, 1, 0o461, 1, 10, 20)
    assert_equal(fattr(attr).mode, 0o465)
    assert_equal(class_bits(attr, _auth(10, 99)), 4)
    assert_equal(class_bits(attr, _auth(10, 20)), 4)
    assert_equal(class_bits(attr, _auth(11, 20)), 6)
    assert_equal(class_bits(attr, _auth_in(11, 99, [5, 20])), 6)
    assert_equal(class_bits(attr, _auth_in(11, 99, [5])), 5)
    assert_equal(class_bits(attr, _auth(11, 99)), 5)


def test_owner_only_files_are_readable_to_every_caller_and_never_writable() raises:
    """For stored 0600, 0700, 0400, 0640, 04755 and 0: the shown mode, and
    the bits of the owner, of the group and of others (6 4 4, 7 5 5, 4 4 4,
    6 4 4, 7 5 5, 0 0 0); no caller but the owner has a write bit. Catches:
    a job of another user refused a file its tree's owner can read."""
    var stored: List[UInt16] = [0o600, 0o700, 0o400, 0o640, 0o4755, 0]
    var shown: List[UInt32] = [0o644, 0o755, 0o444, 0o644, 0o755, 0]
    var owner: List[UInt32] = [6, 7, 4, 6, 7, 0]
    var others: List[UInt32] = [4, 5, 4, 4, 5, 0]
    for i in range(len(stored)):
        var attr = Attr(ino_of(1, 9), FlatKind.FILE, 1, stored[i], 1, 10, 20)
        assert_equal(fattr(attr).mode, shown[i])
        assert_equal(class_bits(attr, _auth(10, 20)), owner[i])
        assert_equal(class_bits(attr, _auth(11, 20)), others[i])
        assert_equal(class_bits(attr, _auth(11, 99)), others[i])
        assert_equal(class_bits(attr, _auth(11, 99)) & 2, 0)


def test_the_namespace_keeps_its_mode_where_a_tree_entry_is_presented() raises:
    """The root, `trees/` and a directory above a location, of mode 0711,
    are shown 0711 and give another caller execute alone; a tree's
    directory of 0700 is shown 0755 and gives it 5. Catches: a namespace
    that anyone can list."""
    for ino in [ROOT, TREES, dir_ino("jobs")]:
        var attr = Attr(ino, FlatKind.DIR, 0, 0o711, 2, 0, 0)
        assert_equal(fattr(attr).mode, 0o711)
        assert_equal(class_bits(attr, _auth(11, 99)), 1)
    var tree_dir = Attr(ino_of(1, 2), FlatKind.DIR, 0, 0o700, 2, 0, 0)
    assert_equal(fattr(tree_dir).mode, 0o755)
    assert_equal(class_bits(tree_dir, _auth(11, 99)), 5)


def test_access_grants_execute_only_where_a_mode_bit_has_it() raises:
    """The owner, a caller of the owner's group and another caller each get:
    read and execute on `cc`, read on `big.bin`, read and lookup on `bin`,
    read and execute on `lib`, lookup alone on the root and `trees/`;
    execute asked alone is granted alone, lookup asked of a file is not; a
    call that names no user is NFS3ERR_ACCES (as `authorize` refuses it);
    a stale inode is NFS3ERR_STALE. Catches: execute granted on a file the
    mode does not let run, or read granted on the namespace."""
    var fs = nfs_of("nfs-access")
    var cc = _ino(fs, "files/bin/cc")
    var big = _ino(fs, "files/big.bin")
    var bin = _ino(fs, "files/bin")
    var lib = _ino(fs, "files/lib")
    var callers = [_auth(OWNER_UID, OWNER_GID), _auth(4242, OWNER_GID), _auth(4242, 99)]
    for c in range(len(callers)):
        ref caller = callers[c]
        assert_equal(fs.access(FileId(cc), caller.copy(), _ALL), ACCESS3_READ | ACCESS3_EXECUTE)
        assert_equal(fs.access(FileId(big), caller.copy(), _ALL), ACCESS3_READ)
        assert_equal(fs.access(FileId(bin), caller.copy(), _ALL), ACCESS3_READ | ACCESS3_LOOKUP)
        assert_equal(fs.access(FileId(lib), caller.copy(), _ALL), ACCESS3_READ | ACCESS3_EXECUTE)
        assert_equal(fs.access(FileId(ROOT), caller.copy(), _ALL), ACCESS3_LOOKUP)
        assert_equal(fs.access(FileId(TREES), caller.copy(), _ALL), ACCESS3_LOOKUP)
    assert_equal(fs.access(FileId(cc), _auth(4242, 99), ACCESS3_EXECUTE), ACCESS3_EXECUTE)
    assert_equal(fs.access(FileId(cc), _auth(4242, 99), ACCESS3_LOOKUP), 0)
    var refused = UInt32(0)
    try:
        _ = fs.access(FileId(cc), None, _ALL)
    except e:
        refused = e.status.value
    assert_equal(refused, NfsStatus.ACCES.value)
    refused = 0
    try:
        fs.authorize(None)
    except e:
        refused = e.status.value
    assert_equal(refused, NfsStatus.ACCES.value)
    fs.authorize(_auth(0, 0))
    var stale = UInt32(0)
    try:
        _ = fs.access(FileId(ino_of(9, 0)), _auth(4242, 99), _ALL)
    except e:
        stale = e.status.value
    assert_equal(stale, NfsStatus.STALE.value)


def test_access_never_grants_modify_extend_or_delete() raises:
    """No caller, root included, is granted modify, extend or delete on any
    file, directory, link or the namespace. Catches: a client that tries a
    write it was told it may make."""
    var fs = nfs_of("nfs-access-writes")
    var targets = [
        _ino(fs, "files/big.bin"), _ino(fs, "files/bin/cc"), _ino(fs, "files/bin"), _ino(fs, "files/lib"), ROOT, TREES
    ]
    var callers = [_auth(OWNER_UID, OWNER_GID), _auth(0, 0), _auth(4242, 99)]
    for t in range(len(targets)):
        for c in range(len(callers)):
            var got = fs.access(FileId(targets[t]), callers[c].copy(), _ALL)
            assert_equal(got & (ACCESS3_MODIFY | ACCESS3_EXTEND | ACCESS3_DELETE), 0)


def test_getattr_reports_the_fixed_time_and_the_presented_mode_and_owner() raises:
    """`big.bin` is a file of 300000 bytes, mode 0644, using 300032; `cc`
    3000 bytes, 0755; `bin` a directory of 2 links; `lib` a link of 3 bytes,
    0777; each the tree owner's, its own file number, file system 1, every
    time 1790000000; the root is 0711 and root's; an inode of a tree the
    table does not know, or one past its tree's entries, is NFS3ERR_STALE.
    Catches: a time that moves (the client would drop its cache), a size
    used the client misreads, or a stale handle answered."""
    var fs = nfs_of("nfs-getattr")
    var big = fs.getattr(FileId(_ino(fs, "files/big.bin")))
    assert_equal(big.kind.value, 1)
    assert_equal(big.mode, 0o644)
    assert_equal(big.size, BIG_LEN)
    assert_equal(big.used, 300_032)
    assert_equal(big.uid, OWNER_UID)
    assert_equal(big.gid, OWNER_GID)
    assert_equal(big.fsid, 1)
    assert_equal(big.fileid.value, _ino(fs, "files/big.bin"))
    assert_equal(big.atime.seconds, 1_790_000_000)
    assert_equal(big.mtime.seconds, 1_790_000_000)
    assert_equal(big.ctime.seconds, 1_790_000_000)
    assert_equal(big.mtime.nseconds, 0)
    var cc = fs.getattr(FileId(_ino(fs, "files/bin/cc")))
    assert_equal(cc.mode, 0o755)
    assert_equal(cc.size, CC_LEN)
    var bin = fs.getattr(FileId(_ino(fs, "files/bin")))
    assert_equal(bin.kind.value, 2)
    assert_equal(bin.nlink, 2)
    assert_equal(bin.used, 0)
    var lib = fs.getattr(FileId(_ino(fs, "files/lib")))
    assert_equal(lib.kind.value, 5)
    assert_equal(lib.mode, 0o777)
    assert_equal(lib.size, 3)
    var root = fs.getattr(FileId(ROOT))
    assert_equal(root.mode, 0o711)
    assert_equal(root.uid, 0)
    assert_equal(_getattr_said(fs, ino_of(9, 0)), NfsStatus.STALE.value)
    var number = tree_of_ino(_ino(fs, "files"))
    assert_equal(_getattr_said(fs, ino_of(number, 99)), NfsStatus.STALE.value)


def test_lookup_answers_dots_and_misses_by_where_they_are() raises:
    """`.` is the directory and `..` its parent; a name missing in a tree is
    NFS3ERR_NOENT, as is one missing in the root, in `trees/` and in a
    directory above a location; a name that is not UTF-8 is NOENT; a name
    in a file is NOTDIR; `.` and `..` of an inode the core does not have
    are STALE.
    Catches: a stale handle reported as a missing name (the client would
    keep it), or the reverse."""
    var fs = nfs_of("nfs-lookup")
    var files = _ino(fs, "files")
    var bin = _ino(fs, "files/bin")
    assert_equal(fs.lookup(FileId(bin), _name(".")).value, bin)
    assert_equal(fs.lookup(FileId(bin), _name("..")).value, files)
    assert_equal(fs.lookup(FileId(files), _name("..")).value, ROOT)
    assert_equal(fs.lookup(FileId(ROOT), _name("files")).value, files)
    assert_equal(_lookup_said(fs, files, _name("nothing")), NfsStatus.NOENT.value)
    assert_equal(_lookup_said(fs, ROOT, _name("nothing")), NfsStatus.NOENT.value)
    assert_equal(_lookup_said(fs, TREES, _name("nothing")), NfsStatus.NOENT.value)
    assert_equal(_lookup_said(fs, dir_ino("jobs"), _name("nothing")), NfsStatus.NOENT.value)
    assert_equal(_lookup_said(fs, files, [UInt8(0xFF), UInt8(0xFE)]), NfsStatus.NOENT.value)
    assert_equal(_lookup_said(fs, _ino(fs, "files/big.bin"), _name("x")), NfsStatus.NOTDIR.value)
    assert_equal(_lookup_said(fs, ino_of(9, 0), _name(".")), NfsStatus.STALE.value)
    assert_equal(_lookup_said(fs, ino_of(9, 0), _name("..")), NfsStatus.STALE.value)
    assert_equal(_lookup_said(fs, ino_of(9, 0), _name("x")), NfsStatus.STALE.value)


def test_readdir_pages_by_the_last_file_number_without_repeating_or_skipping() raises:
    """A listing of `files` of room for 100 is `big.bin bin empty.h include
    lib` and its end; for pages of 1 to 6, resuming after the last number
    gives the same names, no page above its room and none empty before the
    end; a page of 2 is `big.bin bin` and not the end, one of 5 the end;
    after `cc` (inside `bin`) it is `empty.h include lib`, after `lib`
    empty and the end; each entry carries the attributes GETATTR gives.
    Catches: a client listing that loops on a page, misses an entry or
    reads entries without their attributes."""
    var fs = nfs_of("nfs-readdir")
    var files = _ino(fs, "files")
    var all = _page(fs, files, 0, 100)
    assert_equal(_names(all), "big.bin bin empty.h include lib")
    assert_true(all.end)
    for i in range(len(all.entries)):
        var attr = fs.getattr(all.entries[i].fileid)
        assert_equal(all.entries[i].attr == attr, True, "the entry's attributes")
    for size in range(1, 7):
        var names = String()
        var after = UInt64(0)
        while True:
            var page = _page(fs, files, after, size)
            assert_true(len(page.entries) <= size)
            if len(page.entries) > 0:
                if names.byte_length() > 0:
                    names += " "
                names += _names(page)
                after = page.entries[len(page.entries) - 1].fileid.value
            if page.end:
                break
            assert_true(len(page.entries) > 0, "a page before the end has entries")
        assert_equal(names, "big.bin bin empty.h include lib", String("pages of ", size))
    var two = _page(fs, files, 0, 2)
    assert_equal(_names(two), "big.bin bin")
    assert_true(not two.end)
    assert_true(_page(fs, files, 0, 5).end)
    assert_equal(_names(_page(fs, files, _ino(fs, "files/bin/cc"), 100)), "empty.h include lib")
    var last = _page(fs, files, _ino(fs, "files/lib"), 100)
    assert_equal(len(last.entries), 0)
    assert_true(last.end)


def test_a_listing_of_the_namespace_a_file_or_a_stale_inode_is_refused() raises:
    """The root and `trees/` are NFS3ERR_ACCES, a file NOTDIR, an inode of a
    tree the table does not know STALE. Catches: a namespace listed to
    every user, or a stale directory listed as empty."""
    var fs = nfs_of("nfs-readdir-refused")
    var inos = [ROOT, TREES, _ino(fs, "files/big.bin"), ino_of(9, 0)]
    var statuses = [NfsStatus.ACCES, NfsStatus.ACCES, NfsStatus.NOTDIR, NfsStatus.STALE]
    for i in range(len(inos)):
        var said = UInt32(0)
        try:
            _ = _page(fs, inos[i], 0, 10)
        except e:
            said = e.status.value
        assert_equal(said, statuses[i].value, String("inode ", inos[i]))


def test_readlink_gives_the_target_and_refuses_what_is_not_a_link() raises:
    """READLINK of `lib` is `bin`; of `big.bin`, of `bin` and of the root it
    is NFS3ERR_INVAL. Catches: a file's bytes or nothing given as a
    target."""
    var fs = nfs_of("nfs-readlink")
    var target = List[UInt8]()
    fs.readlink(FileId(_ino(fs, "files/lib")), target)
    assert_equal(String(from_utf8=Span(target)), "bin")
    for ino in [_ino(fs, "files/big.bin"), _ino(fs, "files/bin"), ROOT]:
        var said = UInt32(0)
        var none = List[UInt8]()
        try:
            fs.readlink(FileId(ino), none)
        except e:
            said = e.status.value
        assert_equal(said, NfsStatus.INVAL.value)


def test_a_read_appends_the_bytes_at_its_offset_and_keeps_the_file_open() raises:
    """Reads of `big.bin` at 0, 1000, 299995 and of 10 bytes at 10, 20, 30
    append its bytes after what the reply holds, from one open of its span
    kept for the reads after it; a read of `tool` opens a second. Catches: a
    span asked of the node at every READ, or bytes written over the
    reply's start."""
    var fs = nfs_of("nfs-read")
    var big = _ino(fs, "files/big.bin")
    var expected = pattern(BIG_LEN, 251)
    var into: List[UInt8] = [UInt8(7), UInt8(8)]
    fs.read(FileId(big), 1000, 5, into)
    assert_equal(len(into), 7)
    assert_equal(into[0], 7)
    assert_equal(into[1], 8)
    for i in range(5):
        assert_equal(into[2 + i], expected[1000 + i])
    var start = _read(fs, big, 0, 100)
    for i in range(100):
        assert_equal(start[i], expected[i])
    var tail = _read(fs, big, 299_995, 5)
    for i in range(5):
        assert_equal(tail[i], expected[299_995 + i])
    for offset in [10, 20, 30]:
        _ = _read(fs, big, UInt64(offset), 10)
    assert_equal(fs.core().spans().asks, 1, "one span for every read of big.bin")
    assert_equal(fs.open_files(), 1)
    assert_equal(String(from_utf8=Span(_read(fs, _ino(fs, "files/bin/tool"), 0, 10))), "tool bytes")
    assert_equal(fs.core().spans().asks, 2)
    assert_equal(fs.open_files(), 2)


def test_a_read_whose_span_fails_is_io_and_keeps_nothing_open() raises:
    """A read of `cc` whose span the cache does not give is NFS3ERR_IO, the
    reply keeps no byte of it, and no file is kept open; once the cache
    gives it, the read gives its bytes and keeps it open; a read of that
    open file whose pack file is cut short is NFS3ERR_IO too, keeps no byte
    and closes it. Catches: a failed open kept and answered from at the
    next READ, a file kept open after its read failed, or half a reply
    sent."""
    var fs = nfs_of("nfs-read-fail")
    var cc = _ino(fs, "files/bin/cc")
    fs.core().spans().fail = "upstream 503"
    var into: List[UInt8] = [UInt8(1)]
    var said = UInt32(0)
    try:
        fs.read(FileId(cc), 0, 10, into)
    except e:
        said = e.status.value
    assert_equal(said, NfsStatus.IO.value)
    assert_equal(len(into), 1)
    assert_equal(fs.open_files(), 0)
    fs.core().spans().fail = ""
    assert_equal(len(_read(fs, cc, 0, 4)), 4)
    assert_equal(fs.open_files(), 1)
    # The pack file cut to its first 10 bytes: a read of the open file fails.
    write_file(fs.core().spans().path_of("pk"), pattern(10, 251), 0o644)
    said = 0
    try:
        fs.read(FileId(cc), 100, 10, into)
    except e:
        said = e.status.value
    assert_equal(said, NfsStatus.IO.value)
    assert_equal(len(into), 1)
    assert_equal(fs.open_files(), 0)


def test_the_open_files_are_kept_within_their_shards() raises:
    """With one shard of two files, reads of `big.bin`, `cc` and `tool` open
    three spans and keep two; `tool` again opens none; `big.bin` again
    opens it anew and gives its bytes. Catches: open files kept without
    bound, or a file closed while it is still kept."""
    var fs = TestNfs(sample_core("nfs-read-evict"), EPOCH, 1, 2)
    var big = _ino(fs, "files/big.bin")
    var cc = _ino(fs, "files/bin/cc")
    var tool = _ino(fs, "files/bin/tool")
    for ino in [big, cc, tool]:
        _ = _read(fs, ino, 0, 10)
    assert_equal(fs.core().spans().asks, 3)
    assert_equal(fs.open_files(), 2)
    assert_equal(fs.core().open_files(), 2)
    assert_equal(String(from_utf8=Span(_read(fs, tool, 0, 10))), "tool bytes")
    assert_equal(fs.core().spans().asks, 3)
    var again = _read(fs, big, 100, 10)
    var expected = pattern(BIG_LEN, 251)
    for i in range(10):
        assert_equal(again[i], expected[100 + i])
    assert_equal(fs.core().spans().asks, 4)
    assert_equal(fs.open_files(), 2)
    assert_equal(fs.core().open_files(), 2)


def test_each_errno_of_the_core_has_its_status() raises:
    """ENOENT is NFS3ERR_NOENT as a status and NFS3ERR_STALE as a handle's;
    EACCES, ENOTDIR, EISDIR, EINVAL, EIO and EROFS are their statuses either
    way. Catches: a missing name and a stale handle confused."""
    var errnos = [FsErrno.NOENT, FsErrno.ACCES, FsErrno.NOTDIR, FsErrno.ISDIR, FsErrno.INVAL, FsErrno.IO, FsErrno.ROFS]
    var statuses: List[UInt32] = [2, 13, 20, 21, 22, 5, 30]
    var handles: List[UInt32] = [70, 13, 20, 21, 22, 5, 30]
    for i in range(len(errnos)):
        assert_equal(status_of(errnos[i]).value, statuses[i])
        assert_equal(handled(errnos[i]).status.value, handles[i])


def test_a_file_kept_is_had_again_and_a_full_shard_gives_back_its_oldest() raises:
    """A handle kept for an inode is had again, another inode's is not; with
    two shards of two, odd inodes 1, 3, 5 give back 1's handle, 2 goes to
    the other shard; 3 kept again gives back its old handle and keeps its
    place, so 7 gives back 3's; a cache of no size keeps one; a file
    removed gives back its handle. Catches: a cache that closes the wrong
    file, or grows past its size."""
    var cache = OpenFiles(4, 2)
    assert_true(not cache.insert(7, 70))
    assert_equal(cache.get(7).value(), 70)
    assert_true(not cache.get(8))
    assert_equal(cache.len(), 1)
    var two = OpenFiles(2, 2)
    assert_true(not two.insert(1, 10))
    assert_true(not two.insert(3, 30))
    assert_equal(two.insert(5, 50).value(), 10)
    assert_true(not two.insert(2, 20))
    assert_true(not two.get(1))
    assert_equal(two.get(3).value(), 30)
    assert_equal(two.get(2).value(), 20)
    assert_equal(two.insert(3, 31).value(), 30)
    assert_equal(two.insert(7, 70).value(), 31)
    assert_true(not two.get(3))
    assert_equal(two.get(5).value(), 50)
    assert_equal(two.len(), 3)
    var none = OpenFiles(0, 0)
    assert_true(not none.insert(1, 10))
    assert_equal(none.insert(2, 20).value(), 10)
    assert_equal(none.len(), 1)
    assert_equal(none.remove(2).value(), 20)
    assert_true(not none.remove(2))
    assert_equal(none.len(), 0)


def _read_said(mut fs: TestNfs, ino: UInt64) -> UInt32:
    """The status a READ of the first 10 bytes of `ino` is refused with, or
    0."""
    var into = List[UInt8]()
    try:
        fs.read(FileId(ino), 0, 10, into)
    except e:
        return e.status.value
    return 0


def test_a_deferred_read_asks_for_its_fill_and_is_jukebox_until_it_lands() raises:
    """With the fills deferred (the front's), a READ of `tool` is
    NFS3ERR_JUKEBOX, names `tool` as the file it waits for (once), asks one
    fill and asks the cache nothing; a READ again is JUKEBOX, waits for the
    same fill and asks no second; once the fill ran and landed a READ gives
    the bytes, waits for nothing and keeps the file open; an empty file
    opens with no fill. Catches: a READ that fills under the front's lock,
    a fill asked twice for one file, or a landed fill not kept open."""
    var fs = nfs_of("nfs-read-deferred")
    fs.defer_fills()
    var tool = _ino(fs, "files/bin/tool")
    assert_equal(_read_said(fs, tool), NfsStatus.JUKEBOX.value)
    assert_equal(fs.take_waiting().value(), tool)
    assert_true(not fs.take_waiting(), "the file waited for is taken once")
    assert_true(fs.filling(tool))
    assert_equal(fs.core().spans().asks, 0, "the READ asks the cache nothing")
    assert_equal(_read_said(fs, tool), NfsStatus.JUKEBOX.value)
    assert_equal(fs.take_waiting().value(), tool, "a READ again waits for the same fill")
    var ask = fs.next_fill()
    assert_equal(ask.value().ino, tool)
    assert_true(not fs.next_fill(), "one fill for two READs")
    var filled = fill(fs.core().spans(), ask.value().span)
    fs.landed(ask.value(), filled)
    assert_true(not fs.filling(tool))
    assert_equal(fs.core().spans().asks, 1)
    assert_equal(String(from_utf8=Span(_read(fs, tool, 0, 10))), "tool bytes")
    assert_true(not fs.take_waiting())
    assert_equal(fs.open_files(), 1)
    assert_equal(len(_read(fs, _ino(fs, "files/empty.h"), 0, 10)), 0)
    assert_true(not fs.next_fill(), "an empty file asks no fill")
    assert_equal(fs.core().spans().asks, 1)


def test_a_deferred_fill_that_failed_is_io_once_and_the_next_read_asks_again() raises:
    """With the fills deferred, a fill of `cc` the cache fails lands as
    failed, with the cache's words: the next READ is NFS3ERR_IO, waits for
    nothing and keeps nothing open; the READ after it asks a fill again,
    which lands, and the READ after that gives the bytes. Catches: a READ
    that waits for a fill that failed until the client gives up, or a
    failure answered to every READ after it."""
    var fs = nfs_of("nfs-read-deferred-fail")
    fs.defer_fills()
    var cc = _ino(fs, "files/bin/cc")
    fs.core().spans().fail = "upstream 503"
    assert_equal(_read_said(fs, cc), NfsStatus.JUKEBOX.value)
    var ask = fs.next_fill()
    var failed = fill(fs.core().spans(), ask.value().span)
    assert_true(not failed.held)
    assert_equal(failed.why, "upstream 503")
    fs.landed(ask.value(), failed)
    assert_true(not fs.filling(cc))
    _ = fs.take_waiting()
    assert_equal(_read_said(fs, cc), NfsStatus.IO.value)
    assert_true(not fs.take_waiting())
    assert_equal(fs.open_files(), 0)
    fs.core().spans().fail = ""
    assert_equal(_read_said(fs, cc), NfsStatus.JUKEBOX.value, "the READ after the failure asks again")
    var again = fs.next_fill()
    var filled = fill(fs.core().spans(), again.value().span)
    fs.landed(again.value(), filled)
    assert_equal(len(_read(fs, cc, 0, 4)), 4)
    assert_equal(fs.open_files(), 1)


def test_a_read_past_the_most_fills_asked_asks_none_and_waits_for_none() raises:
    """With the fills deferred and `MOST_FILLS` files' fills asked, a READ
    of one file more is NFS3ERR_JUKEBOX but asks no fill and waits for none
    (its client asks again); once one fill landed, it asks its own. Catches:
    fills asked without bound by a client that reads many files."""
    var core = empty_core("nfs-read-most-fills")
    var entries = List[NewEntry]()
    for i in range(MOST_FILLS + 1):
        entries.append(NewEntry.file(String("f", i), TreeDigest.of(Span(_name(String(i)))), 1, source=BlobSource("pk", 0)))
    _ = place(core, build_tree(None, entries, TreeLimits()), at_paths("many"))
    var fs = TestNfs(core^, EPOCH, 64, 64)
    fs.defer_fills()
    for i in range(MOST_FILLS):
        assert_equal(_read_said(fs, _ino(fs, String("many/f", i))), NfsStatus.JUKEBOX.value)
        assert_true(fs.take_waiting())
    var last = _ino(fs, String("many/f", MOST_FILLS))
    assert_equal(_read_said(fs, last), NfsStatus.JUKEBOX.value)
    assert_true(not fs.take_waiting(), "past the most, nothing is waited for")
    assert_true(not fs.filling(last))
    var first = fs.next_fill()
    var failed = fill(fs.core().spans(), first.value().span)
    fs.landed(first.value(), failed)
    assert_equal(_read_said(fs, last), NfsStatus.JUKEBOX.value)
    assert_equal(fs.take_waiting().value(), last, "a fill landed: the file asks its own")


def main() raises:
    test_presented_gives_the_owners_read_and_execute_to_everyone_and_never_write()
    test_a_caller_gets_the_bits_of_the_first_class_it_is_in()
    test_owner_only_files_are_readable_to_every_caller_and_never_writable()
    test_the_namespace_keeps_its_mode_where_a_tree_entry_is_presented()
    test_access_grants_execute_only_where_a_mode_bit_has_it()
    test_access_never_grants_modify_extend_or_delete()
    test_getattr_reports_the_fixed_time_and_the_presented_mode_and_owner()
    test_lookup_answers_dots_and_misses_by_where_they_are()
    test_readdir_pages_by_the_last_file_number_without_repeating_or_skipping()
    test_a_listing_of_the_namespace_a_file_or_a_stale_inode_is_refused()
    test_readlink_gives_the_target_and_refuses_what_is_not_a_link()
    test_a_read_appends_the_bytes_at_its_offset_and_keeps_the_file_open()
    test_a_read_whose_span_fails_is_io_and_keeps_nothing_open()
    test_a_deferred_read_asks_for_its_fill_and_is_jukebox_until_it_lands()
    test_a_deferred_fill_that_failed_is_io_once_and_the_next_read_asks_again()
    test_a_read_past_the_most_fills_asked_asks_none_and_waits_for_none()
    test_the_open_files_are_kept_within_their_shards()
    test_each_errno_of_the_core_has_its_status()
    test_a_file_kept_is_had_again_and_a_full_shard_gives_back_its_oldest()
