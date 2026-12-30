# =============================================================================
# nfs_fs.mojo: the file system the NFS front serves, komira's `nfs3_server`
# `NfsFileSystem` over the tree core (the Rust release's crates/tierstore/src/
# server/treefs/nfs/fs.rs).
#
# komira's server decodes the calls and answers what needs no file system:
# NULL, the write procedures (NFS3ERR_ROFS), MKNOD and LINK (PROC_UNAVAIL),
# FSINFO, FSSTAT and PATHCONF from its configuration, the clamp of a READ to
# the file's size and to `rtmax`, the paging of a listing to the client's
# counts, MOUNT and portmap. This file answers the rest from the core:
#
#   - Handles (nfs_handle.mojo): the inode number, the epoch of the boot and
#     the spread of the sum of the bytes.
#   - The uid fence (`authorize`): a call of AUTH_SYS, of any uid, is served;
#     a call that names no user is NFS3ERR_ACCES. Nothing a caller is lets it
#     change a tree: the server refuses every write.
#   - Attributes (`fattr`): a tree's entry is shown with the owner's read and
#     execute bits given to the group and to others, and never a write bit
#     the owner lacks or a set-id or sticky bit (`presented`): the jobs that
#     read a tree run as other users than the tree's owner. The namespace
#     keeps its mode, 0711. Every time is `FIXED_MTIME`; a file uses its
#     size rounded up to 512 bytes; the file system id is 1.
#   - ACCESS: read where the caller's class (owner, group, other) has the read
#     bit, but never in the namespace; lookup for a directory, execute for a
#     file, where it has the execute bit; never modify, extend or delete.
#   - LOOKUP: `.` is the directory, `..` its parent (the core's `parent`); a
#     name that is not UTF-8 is NFS3ERR_NOENT.
#   - READ: the file is opened at its first READ and kept open
#     (nfs_files.mojo); the bytes are read into the reply. Its open asks the
#     node's cache for the file's span, which the cache fills first if it does
#     not hold it (the fills, below).
#   - READDIRPLUS: the children above the cookie, the last inode the client
#     saw (the core's `readdir_after`), with no `.` and `..`.
#
# An inode the core no longer has is NFS3ERR_STALE (a handle of a tree that is
# gone), but a name missing below the namespace is NFS3ERR_NOENT; every other
# errno of the core is its NFS status.
#
# The fills. A file system made for a test fills a file in the READ that
# opens it. The front's (`defer_fills`) never does: a READ of a file that is
# not open asks for its fill (`next_fill`, at most `MOST_FILLS` asked at
# once) and is answered NFS3ERR_JUKEBOX, naming the file it waits for
# (`take_waiting`); the front runs the fill with no lock held, while every
# other call is answered, then hands back what it gave (`landed`): the file
# opened, or why not. The front waits for the fill up to
# `fs.nfs.jukebox_after` and answers the READ again once it lands, as the
# Rust release does (its client asks again after a JUKEBOX). A fill that
# failed is NFS3ERR_IO to the next READ of its file; a READ after that asks
# again. The core's cache (`TreeCore.spans`) is then asked by the front's
# filler alone, so nothing here touches it.
# =============================================================================

from nfs3_server import (
    ACCESS3_EXECUTE,
    ACCESS3_LOOKUP,
    ACCESS3_READ,
    AuthSys,
    DirEntry,
    DirPage,
    FileAttr,
    FileId,
    FileType,
    NfsError,
    NfsFileSystem,
    NfsStatus,
    NfsTime,
)
from std.collections import Dict

from tierstore_cache import FlatKind
from tierstore_trees import ROOT, Attr, DirItem, DirSink, FileSpan, FsErrno, HeldSpan, PackSpans, Ticks, TreeCore
from tierstore_trees.fs_ino import is_namespace

from .answers import FIXED_MTIME
from .nfs_files import OpenFiles
from .nfs_handle import handle_of, ino_of


comptime MOST_FILLS = 1024
"""The most files whose fill is asked and has not landed; a READ of another
file that is not open is answered NFS3ERR_JUKEBOX and asks nothing (its
client asks again)."""

comptime MOST_FAILED = 1024
"""The most failed fills kept for the next READ of their file; at the bound
they are dropped, and those files filled again at their next READ."""


@fieldwise_init
struct FillAsk(Copyable, Movable):
    """A fill asked: the file, and the span it is read from."""

    var ino: UInt64
    var span: FileSpan


struct Filled(Movable):
    """What a fill gave: where the cache holds the span, or why it does
    not."""

    var held: Optional[HeldSpan]
    var why: String

    def __init__(out self, var held: Optional[HeldSpan], var why: String):
        self.held = held^
        self.why = why^


def fill[P: PackSpans](mut spans: P, span: FileSpan) -> Filled:
    """Asks `spans` for `span`, which the cache fills first if it does not
    hold it."""
    try:
        return Filled(spans.span(span.sha256, span.size, span.pack, span.offset), String())
    except e:
        return Filled(None, String(e))


def presented(perm: UInt16) -> UInt32:
    """The mode a tree's entry of the stored mode `perm` is shown with: its
    permission bits, with the owner's read and execute given to the group
    and to others; no set-id or sticky bit."""
    var bits = UInt32(perm)
    var owner_rx = (bits >> 6) & 0o5
    return (bits & 0o777) | (owner_rx << 3) | owner_rx


def shown(attr: Attr) -> UInt32:
    """The mode `attr` is shown with: the namespace's as it is, a tree's
    entry `presented`."""
    if is_namespace(attr.ino):
        return UInt32(attr.perm)
    return presented(attr.perm)


def fattr(attr: Attr) -> FileAttr:
    """`attr` as NFS's attributes (the module header)."""
    var kind = FileType.REG
    var used = UInt64(0)
    if attr.kind == FlatKind.DIR:
        kind = FileType.DIR
    elif attr.kind == FlatKind.SYMLINK:
        kind = FileType.LNK
    else:
        used = (attr.size + 511) // 512 * 512
    var time = NfsTime(seconds=UInt32(FIXED_MTIME), nseconds=0)
    return FileAttr(
        kind=kind,
        mode=shown(attr),
        nlink=attr.nlink,
        uid=attr.uid,
        gid=attr.gid,
        size=attr.size,
        used=used,
        rdev_major=0,
        rdev_minor=0,
        fsid=1,
        fileid=FileId(attr.ino),
        atime=time,
        mtime=time,
        ctime=time,
    )


def class_bits(attr: Attr, auth: AuthSys) -> UInt32:
    """The bits of the shown mode of `attr` for the first class `auth` is in:
    the owner's, the group's (its group, or one of its groups), or the
    others'."""
    var mode = shown(attr)
    if auth.uid == attr.uid:
        return (mode >> 6) & 7
    var in_group = auth.gid == attr.gid
    for gid in auth.gids:
        if gid == attr.gid:
            in_group = True
    if in_group:
        return (mode >> 3) & 7
    return mode & 7


def granted(attr: Attr, auth: AuthSys, requested: UInt32) -> UInt32:
    """The ACCESS bits of `requested` that `auth` has on `attr` (the module
    header)."""
    var bits = class_bits(attr, auth)
    var out = UInt32(0)
    if bits & 4 != 0 and not is_namespace(attr.ino):
        out |= ACCESS3_READ
    if bits & 1 != 0:
        out |= ACCESS3_LOOKUP if attr.kind == FlatKind.DIR else ACCESS3_EXECUTE
    return out & requested


def status_of(errno: FsErrno) -> NfsStatus:
    """The NFS status of an errno of the core."""
    if errno == FsErrno.NOENT:
        return NfsStatus.NOENT
    if errno == FsErrno.ACCES:
        return NfsStatus.ACCES
    if errno == FsErrno.NOTDIR:
        return NfsStatus.NOTDIR
    if errno == FsErrno.ISDIR:
        return NfsStatus.ISDIR
    if errno == FsErrno.INVAL:
        return NfsStatus.INVAL
    if errno == FsErrno.ROFS:
        return NfsStatus.ROFS
    return NfsStatus.IO


def handled(errno: FsErrno) -> NfsError:
    """The error of a call on an inode the core refused with `errno`: an
    inode it does not have is a stale handle."""
    if errno == FsErrno.NOENT:
        return NfsError(NfsStatus.STALE, "an inode the core does not have")
    return NfsError(status_of(errno), String("the core said ", errno))


struct _PageSink(DirSink):
    """The entries of one page of a listing, and whether there were more."""

    var entries: List[DirEntry]
    var most: Int
    var more: Bool

    def __init__(out self, most: Int):
        self.entries = List[DirEntry]()
        self.most = most
        self.more = False

    def add(mut self, next: UInt64, var item: DirItem) -> Bool:
        if len(self.entries) >= self.most:
            self.more = True
            return False
        var name = List[UInt8]()
        name.extend(item.name.as_bytes())
        self.entries.append(DirEntry(FileId(next), name^, fattr(item.entry.attr)))
        return True


struct NodeNfs[P: PackSpans, T: Ticks](NfsFileSystem):
    """The file system the NFS front serves (the module header)."""

    var _core: TreeCore[Self.P, Self.T]
    var _epoch: UInt32
    var _files: OpenFiles
    var _defer: Bool
    var _asked: List[FillAsk]
    var _filling: Dict[UInt64, Bool]
    var _failed: Dict[UInt64, String]
    var _waiting: Optional[UInt64]

    def __init__(out self, var core: TreeCore[Self.P, Self.T], epoch: UInt32, shards: Int, per_shard: Int):
        """The file system of `core`, its handles of `epoch`, keeping open
        files in `shards` shards of `per_shard` each; it fills a file in
        the READ that opens it."""
        self._core = core^
        self._epoch = epoch
        self._files = OpenFiles(shards, per_shard)
        self._defer = False
        self._asked = List[FillAsk]()
        self._filling = Dict[UInt64, Bool]()
        self._failed = Dict[UInt64, String]()
        self._waiting = None

    def defer_fills(mut self):
        """From now on a READ of a file that is not open asks for its fill
        and is answered NFS3ERR_JUKEBOX (the module header)."""
        self._defer = True

    def take_waiting(mut self) -> Optional[UInt64]:
        """The file whose fill the last answer waits for, if it waits for
        one; the next answer is asked afresh."""
        var waiting = self._waiting.copy()
        self._waiting = None
        return waiting

    def filling(self, ino: UInt64) -> Bool:
        """Whether the fill of `ino` is asked and has not landed."""
        return ino in self._filling

    def next_fill(mut self) -> Optional[FillAsk]:
        """The fill asked first that is not taken yet, taken."""
        if len(self._asked) == 0:
            return None
        return self._asked.pop(0)

    def landed(mut self, ask: FillAsk, filled: Filled):
        """The fill `ask` ended: its file is opened and kept from where the
        cache holds it, or why it failed is kept for the next READ of it."""
        _ = self._filling.pop(ask.ino, False)
        if not filled.held:
            if len(self._failed) >= MOST_FAILED:
                self._failed = Dict[UInt64, String]()
            self._failed[ask.ino] = filled.why.copy()
            return
        _ = self._keep(ask.ino, self._core.open_held(ask.span, filled.held.value()))

    def core(ref self) -> ref [self._core] TreeCore[Self.P, Self.T]:
        """The tree core."""
        return self._core

    def open_files(self) -> Int:
        """How many files are kept open."""
        return self._files.len()

    def root(self) -> FileId:
        return FileId(ROOT)

    def handle_of(self, id: FileId) -> List[UInt8]:
        return handle_of(id.value, self._epoch)

    def id_of(self, handle: List[UInt8]) raises NfsError -> FileId:
        return FileId(ino_of(handle, self._epoch))

    def authorize(self, auth: Optional[AuthSys]) raises NfsError:
        if not auth:
            raise NfsError(NfsStatus.ACCES, "a call that names no user")

    def _attr(mut self, ino: UInt64) raises NfsError -> Attr:
        try:
            return self._core.getattr(ino).attr.copy()
        except e:
            raise handled(e)

    def getattr(mut self, id: FileId) raises NfsError -> FileAttr:
        return fattr(self._attr(id.value))

    def lookup(mut self, dir: FileId, name: List[UInt8]) raises NfsError -> FileId:
        var text: String
        try:
            text = String(from_utf8=Span(name))
        except:
            raise NfsError(NfsStatus.NOENT, "a name that is not UTF-8")
        if text == ".":
            return FileId(self._attr(dir.value).ino)
        if text == "..":
            try:
                return FileId(self._core.parent(dir.value))
            except e:
                raise handled(e)
        var found = Optional[UInt64](None)
        try:
            var looked = self._core.lookup(dir.value, text)
            if looked.found:
                found = looked.found.value().attr.ino
        except e:
            if e == FsErrno.NOENT and is_namespace(dir.value):
                raise NfsError(NfsStatus.NOENT, "no such name")
            raise handled(e)
        if not found:
            raise NfsError(NfsStatus.NOENT, "no such name")
        return FileId(found.value())

    def access(mut self, id: FileId, auth: Optional[AuthSys], requested: UInt32) raises NfsError -> UInt32:
        if not auth:
            raise NfsError(NfsStatus.ACCES, "a call that names no user")
        return granted(self._attr(id.value), auth.value(), requested)

    def readlink(mut self, id: FileId, mut target: List[UInt8]) raises NfsError:
        var link: String
        try:
            link = self._core.readlink(id.value)
        except e:
            raise handled(e)
        target.extend(link.as_bytes())

    def _keep(mut self, ino: UInt64, fh: UInt64) -> UInt64:
        """Keeps `fh` open as the file of `ino`, closing the one it puts
        out; `fh`."""
        var closed = self._files.insert(ino, fh)
        if closed:
            self._core.release(closed.value())
        return fh

    def _open(mut self, ino: UInt64) raises NfsError -> UInt64:
        """The open file of `ino`: the one kept, or one opened now and kept
        (the module header). NFS3ERR_JUKEBOX while its fill goes on,
        NFS3ERR_IO once for a fill that failed."""
        var kept = self._files.get(ino)
        if kept:
            return kept.value()
        if ino in self._failed:
            var why = self._failed.pop(ino, String())
            raise NfsError(NfsStatus.IO, String("the file's fill failed: ", why))
        if ino in self._filling:
            self._waiting = ino
            raise NfsError(NfsStatus.JUKEBOX, "the file's fill goes on")
        var span: Optional[FileSpan]
        try:
            span = self._core.span_of(ino)
        except e:
            raise handled(e)
        if not span:
            return self._keep(ino, self._core.open_empty())
        if not self._defer:
            var filled = fill(self._core.spans(), span.value())
            if not filled.held:
                raise handled(FsErrno.IO)
            return self._keep(ino, self._core.open_held(span.value(), filled.held.value()))
        if len(self._filling) >= MOST_FILLS:
            raise NfsError(NfsStatus.JUKEBOX, "every fill is taken")
        self._filling[ino] = True
        self._asked.append(FillAsk(ino, span.value().copy()))
        self._waiting = ino
        raise NfsError(NfsStatus.JUKEBOX, "the file's fill goes on")

    def read(mut self, id: FileId, offset: UInt64, count: Int, mut into: List[UInt8]) raises NfsError:
        var ino = id.value
        var fh = self._open(ino)
        var start = len(into)
        into.resize(start + count, 0)
        var got = 0
        var failed = Optional[FsErrno](None)
        try:
            got = self._core.read(fh, offset, Span(into)[start:])
        except e:
            failed = e
        if failed:
            into.resize(start, 0)
            var dropped = self._files.remove(ino)
            if dropped:
                self._core.release(dropped.value())
            raise handled(failed.value())
        into.resize(start + got, 0)

    def readdir(mut self, dir: FileId, after: FileId, max_entries: Int, mut page: DirPage) raises NfsError:
        var sink = _PageSink(max_entries)
        try:
            self._core.readdir_after(dir.value, after.value, sink)
        except e:
            raise handled(e)
        for i in range(len(sink.entries)):
            page.push(sink.entries[i].copy())
        page.end = not sink.more
