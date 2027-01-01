# =============================================================================
# node_fs.mojo: the FUSE adapter of the node's mount (the Rust release's
# crates/tierstore/src/server/treefs/node_fs.rs). It decodes a request of the
# kernel into a call of the tree core (src/tierstore_trees, `TreeCore`) and
# encodes the answer, on the descriptor that read the request. It decides
# nothing: what a lookup, an open or a listing answers is the core's; every
# request that would change a tree is answered `EROFS`.
#
# The opcodes:
#   - LOOKUP, GETATTR, READLINK, OPENDIR, READDIR, READDIRPLUS: the core's
#     answer, with its validity. A name that is not there is an entry of
#     inode 0 valid for the core's time, which the kernel keeps as a negative
#     entry; a name that is not UTF-8 is not there (`ENOENT`) and the core is
#     not asked. OPENDIR is answered `FOPEN_CACHE_DIR`. A listing whose entry
#     has a name the kernel refuses is answered `EIO`.
#   - OPEN: the core's handle. It keeps the pages the kernel holds of the file
#     (`FOPEN_KEEP_CACHE`) only where this process vouches for them
#     (pages.mojo): the first open of a file in a process, and the first after
#     a read or an open of it was answered `EIO`, has the kernel drop the
#     file's attributes first and is answered without the flag. An open whose
#     answer the kernel does not take is released again, and the vouch that
#     open made, if it made one, is taken back (a vouch made by an earlier
#     open the kernel took stays). OPEN and OPENDIR are never answered
#     `ENOSYS`, so the `NO_OPEN` flags INIT grants change nothing.
#   - READ: the core's bytes, read into a buffer fixed at start, every byte
#     the READ asks for inside the file or `EIO`, never fewer: the kernel
#     would take a short answer as the end of the file and keep it
#     (docs/design/tsfuse-kernel-findings.md, K27). A READ larger than the
#     buffer, which the INIT terms never let the kernel send, is `EIO`.
#   - RELEASE, RELEASEDIR, STATFS (no blocks, blocks of 512, names of 255).
#   - SETATTR, MKNOD, MKDIR, UNLINK, RMDIR, SYMLINK, RENAME, RENAME2, LINK,
#     WRITE, CREATE, SETXATTR, REMOVEXATTR: `EROFS`.
#   - FLUSH, FSYNC and anything else that reaches the adapter: `ENOSYS` (the
#     kernel stops sending FLUSH and FSYNC after the first). A request whose
#     body is too short for its opcode, or whose name has no NUL, is answered
#     with the errno of the refusal (`EIO`); an opcode komira's `fuse` does not
#     decode (GETXATTR, LISTXATTR, ...) is `ENOSYS`.
#
# `handle` answers every request, an OPEN included, in one call, on the thread
# that read it: the tree core answers from memory and from files the cache
# holds, and an OPEN whose file the cache does not hold fills it inside that
# call (`TreeCore.open`), so a caller that holds one lock for `handle` holds
# it for the fill. The session (session.mojo) does not: it answers an OPEN in
# two steps, `open_begin` (the file's span, or the answer when no fill is
# needed: an empty file, a refusal) and, once the fill is done, `open_finish`
# (the handle and the answer), each called under the core's lock and the fill
# between them under no lock but the fills', so a fill that waits on the
# network holds up no other request. Both keep every rule of OPEN above.
# What the Rust adapter parks (the trees read lazily through the read path),
# the counted lookups and forgets, the put directory and the timing of
# requests come with the steps that port them.
# =============================================================================

from std.builtin.swap import swap
from std.memory import ArcPointer

from fuse import (
    FOPEN_CACHE_DIR,
    FOPEN_KEEP_CACHE,
    AttrOut,
    DirentBuf,
    DirentPlusBuf,
    Errno,
    FuseDevice,
    FuseError,
    Kstatfs,
    OpenOut,
    Opcode,
    Operation,
    Replier,
    Request,
    StatfsOut,
    parse_operation,
)
from tierstore_trees import DirItem, DirSink, Entry, FileSpan, FsErrno, HeldSpan, Looked, PackSpans, Ticks, TreeCore

from .answers import absent_out, entry_kind, entry_out, kernel_attr, kernel_errno
from .pages import Pages, inval_attrs

comptime ENOENT = Errno(2)
comptime EROFS = Errno(30)

comptime O_ACCMODE: UInt32 = 0o3
"""The bits of an open's flags that say whether it reads, writes or both."""


struct _Answer(Movable):
    """What a request is answered: an errno, or a payload (in `payload`, or
    the first `buffered` bytes of the adapter's read buffer); and, for an
    OPEN, the handle it gave and whether it vouched for the file, both undone
    if the kernel does not take the answer."""

    var errno: Int32
    var payload: List[UInt8]
    var buffered: Int
    var opened: Optional[UInt64]
    var vouched: Bool

    def __init__(out self, errno: Int32, var payload: List[UInt8], buffered: Int):
        self.errno = errno
        self.payload = payload^
        self.buffered = buffered
        self.opened = None
        self.vouched = False

    @staticmethod
    def ok(var payload: List[UInt8]) -> _Answer:
        return _Answer(0, payload^, -1)

    @staticmethod
    def failed(errno: Errno) -> _Answer:
        return _Answer(errno.value, List[UInt8](), -1)

    @staticmethod
    def read(count: Int) -> _Answer:
        return _Answer(0, List[UInt8](), count)


struct _Records(DirSink):
    """The records of a READDIR (or, with `plus`, READDIRPLUS) reply, within
    the request's size; `unnamed` once an entry had a name the kernel
    refuses."""

    var plus: Bool
    var plain: DirentBuf
    var full: DirentPlusBuf
    var unnamed: Bool

    def __init__(out self, size: Int, plus: Bool):
        self.plus = plus
        self.plain = DirentBuf(0 if plus else size)
        self.full = DirentPlusBuf(size if plus else 0)
        self.unnamed = False

    def add(mut self, next: UInt64, var item: DirItem) -> Bool:
        var attr = item.entry.attr.copy()
        try:
            if self.plus:
                return self.full.push(
                    attr.ino, next, entry_kind(attr.kind), item.name.as_bytes(), entry_out(item.entry)
                )
            return self.plain.push(attr.ino, next, entry_kind(attr.kind), item.name.as_bytes())
        except:
            self.unnamed = True
            return False

    def payload(self) -> List[UInt8]:
        if self.plus:
            return _bytes(self.full.as_bytes())
        return _bytes(self.plain.as_bytes())


def _writes(opcode: Opcode) -> Bool:
    """Whether `opcode` would change a tree."""
    return (
        opcode == Opcode.SETATTR
        or opcode == Opcode.MKNOD
        or opcode == Opcode.MKDIR
        or opcode == Opcode.UNLINK
        or opcode == Opcode.RMDIR
        or opcode == Opcode.SYMLINK
        or opcode == Opcode.RENAME
        or opcode == Opcode.RENAME2
        or opcode == Opcode.LINK
        or opcode == Opcode.WRITE
        or opcode == Opcode.CREATE
        or opcode == Opcode.SETXATTR
        or opcode == Opcode.REMOVEXATTR
    )


struct NodeFs[P: PackSpans, T: Ticks](Movable):
    """The FUSE adapter over a tree core: `handle` answers one request."""

    var _core: TreeCore[Self.P, Self.T]
    var _pages: Pages
    var _read: List[UInt8]

    def __init__(out self, var core: TreeCore[Self.P, Self.T], max_read: Int):
        """The adapter of `core`, whose READs are read into one buffer of
        `max_read` bytes, made now (the most one READ may ask under the INIT
        terms, `session.max_read`)."""
        self._core = core^
        self._pages = Pages()
        self._read = List[UInt8](length=max(max_read, 0), fill=UInt8(0))

    def core(ref self) -> ref [self._core] TreeCore[Self.P, Self.T]:
        """The tree core."""
        return self._core

    def pages(ref self) -> ref [self._pages] Pages:
        """What this process vouches for of the pages the kernel keeps."""
        return self._pages

    def max_read(self) -> Int:
        """The most bytes one READ is answered with."""
        return len(self._read)

    def handle[o: Origin[mut=False]](mut self, request: Request[o], device: ArcPointer[FuseDevice]):
        """Answers `request` on `device`, the descriptor that read it."""
        var answer: _Answer
        try:
            answer = self._answer(request, device)
        except e:
            answer = _Answer.failed(e.errno())
        self._reply(request, answer^, device)

    def open_begin[o: Origin[mut=False]](
        mut self, request: Request[o], device: ArcPointer[FuseDevice]
    ) -> Optional[FileSpan]:
        """The first step of an OPEN `request` answered in two (the module
        header): the span the file is read from, when its bytes must be
        filled (`PackSpans.span`) before the open is answered, by
        `open_finish`. None when the request is answered here, on `device`:
        an empty file (opened), or a refusal (an open for writing `EROFS`, a
        directory, a link, an inode that is not there, a file of bytes with
        no pack, a body too short)."""
        var node = request.header.nodeid
        var writing: Bool
        try:
            writing = (parse_operation(request).open_in().flags & O_ACCMODE) != 0
        except e:
            self._reply(request, _Answer.failed(e.errno()), device)
            return None
        if writing:
            self._reply(request, _Answer.failed(kernel_errno(FsErrno.ROFS)), device)
            return None
        var span: Optional[FileSpan]
        try:
            span = self._core.span_of(node)
        except e:
            if e == FsErrno.IO:
                # What the kernel kept of the file is not vouched for.
                _ = self._pages.doubt(node)
            self._reply(request, _Answer.failed(kernel_errno(e)), device)
            return None
        if not span:
            self._reply(request, self._opened(node, self._core.open_empty(), device), device)
            return None
        return span^

    def open_finish[o: Origin[mut=False]](
        mut self,
        request: Request[o],
        device: ArcPointer[FuseDevice],
        span: FileSpan,
        held: Optional[HeldSpan],
    ):
        """The last step of an OPEN `request` answered in two: the fill of
        `span` (from `open_begin`) gave `held`, where the cache holds it, or
        none when it failed (`EIO`, and the file's pages are no longer
        vouched for). Answers on `device`."""
        var node = request.header.nodeid
        if not held:
            _ = self._pages.doubt(node)
            self._reply(request, _Answer.failed(kernel_errno(FsErrno.IO)), device)
            return
        self._reply(request, self._opened(node, self._core.open_held(span, held.value()), device), device)

    def _reply[o: Origin[mut=False]](mut self, request: Request[o], var answer: _Answer, device: ArcPointer[FuseDevice]):
        """Writes `answer` to `request` on `device`; an open the kernel does
        not take is given back, and its vouch taken back."""
        var node = request.header.nodeid
        var replier = Replier(request.header.unique, device)
        var taken: Bool
        if answer.errno != 0:
            taken = _fail(replier^, Errno(answer.errno))
        elif answer.buffered >= 0:
            var buffer = List[UInt8]()
            swap(buffer, self._read)
            taken = _send(replier^, Span(buffer)[0 : answer.buffered])
            swap(buffer, self._read)
        else:
            taken = _send(replier^, Span(answer.payload))
        if not taken and answer.opened:
            # Made all the same: given back, and a vouch this open made is
            # taken back, since the kernel may not have dropped the pages.
            self._core.release(answer.opened.value())
            if answer.vouched:
                self._pages.unvouch(node)

    def _answer[o: Origin[mut=False]](
        mut self, request: Request[o], device: ArcPointer[FuseDevice]
    ) raises FuseError -> _Answer:
        """The answer to `request`; raises the refusal of its body."""
        var op = parse_operation(request)
        var node = request.header.nodeid
        var code = op.opcode
        if code == Opcode.LOOKUP:
            return self._lookup(node, op.name)
        if code == Opcode.GETATTR:
            var got: Entry
            try:
                got = self._core.getattr(node)
            except e:
                return _Answer.failed(kernel_errno(e))
            return _Answer.ok(AttrOut(attr_valid=got.ttl_s, attr=kernel_attr(got.attr)).encode())
        if code == Opcode.READLINK:
            var target: String
            try:
                target = self._core.readlink(node)
            except e:
                return _Answer.failed(kernel_errno(e))
            return _Answer.ok(_bytes(target.as_bytes()))
        if code == Opcode.OPEN:
            return self._open(node, (op.open_in().flags & O_ACCMODE) != 0, device)
        if code == Opcode.READ:
            var arg = op.read_in()
            return self._read_of(node, arg.fh, arg.offset, Int(arg.size))
        if code == Opcode.RELEASE:
            self._core.release(op.release_in().fh)
            return _Answer.ok(List[UInt8]())
        if code == Opcode.RELEASEDIR:
            return _Answer.ok(List[UInt8]())
        if code == Opcode.OPENDIR:
            try:
                self._core.opendir(node)
            except e:
                return _Answer.failed(kernel_errno(e))
            return _Answer.ok(OpenOut(fh=0, open_flags=FOPEN_CACHE_DIR).encode())
        if code == Opcode.READDIR or code == Opcode.READDIRPLUS:
            var arg = op.read_in()
            return self._readdir(node, arg.offset, Int(arg.size), code == Opcode.READDIRPLUS)
        if code == Opcode.STATFS:
            return _Answer.ok(StatfsOut(st=Kstatfs(bsize=512, namelen=255)).encode())
        if _writes(code):
            return _Answer.failed(EROFS)
        return _Answer.failed(Errno.ENOSYS)

    def _lookup(mut self, parent: UInt64, name: Span[UInt8, _]) -> _Answer:
        """LOOKUP of `name` in `parent`."""
        var text: String
        try:
            text = String(from_utf8=name)
        except:
            return _Answer.failed(ENOENT)
        var looked: Looked
        try:
            looked = self._core.lookup(parent, text)
        except e:
            return _Answer.failed(kernel_errno(e))
        if looked.found:
            return _Answer.ok(entry_out(looked.found.value()).encode())
        return _Answer.ok(absent_out(looked.absent_ttl_s).encode())

    def _open(mut self, node: UInt64, writing: Bool, device: ArcPointer[FuseDevice]) -> _Answer:
        """OPEN of `node`: the core's handle, keeping the file's pages only
        where this process vouches for them."""
        var fh: UInt64
        try:
            fh = self._core.open(node, writing)
        except e:
            if e == FsErrno.IO:
                # What the kernel kept of the file is not vouched for.
                _ = self._pages.doubt(node)
            return _Answer.failed(kernel_errno(e))
        return self._opened(node, fh, device)

    def _opened(mut self, node: UInt64, fh: UInt64, device: ArcPointer[FuseDevice]) -> _Answer:
        """The answer to an OPEN of `node` that gave the handle `fh`."""
        var keep = self._pages.keeps(node)
        if not keep:
            # The attributes first, so that a size the kernel kept is asked
            # again; vouched for before the answer is written, since the
            # opener may open the file again as soon as the kernel has it.
            try:
                device[].write_reply(Span(inval_attrs(node)))
            except:
                pass  # a connection that holds no such inode has nothing to drop
            self._pages.vouch(node)
        var answer = _Answer.ok(OpenOut(fh=fh, open_flags=FOPEN_KEEP_CACHE if keep else UInt32(0)).encode())
        answer.opened = fh
        answer.vouched = not keep
        return answer^

    def _read_of(mut self, node: UInt64, fh: UInt64, offset: UInt64, size: Int) -> _Answer:
        """READ of `size` bytes at `offset` of the open file `fh` of `node`."""
        if size > len(self._read):
            return _Answer.failed(Errno.EIO)
        var buffer = List[UInt8]()
        swap(buffer, self._read)
        var count = 0
        var failure = Optional[FsErrno](None)
        try:
            count = self._core.read(fh, offset, Span(buffer)[0:size])
        except e:
            failure = Optional[FsErrno](e)
        swap(buffer, self._read)
        if failure:
            var error = failure.value()
            if error == FsErrno.IO:
                _ = self._pages.doubt(node)
            return _Answer.failed(kernel_errno(error))
        return _Answer.read(count)

    def _readdir(mut self, node: UInt64, offset: UInt64, size: Int, plus: Bool) -> _Answer:
        """READDIR, or READDIRPLUS with `plus`, of `node` from `offset`."""
        var records = _Records(size, plus)
        try:
            self._core.readdir(node, offset, records)
        except e:
            return _Answer.failed(kernel_errno(e))
        if records.unnamed:
            # No entry the core lists has such a name; the kernel would refuse
            # the listing.
            return _Answer.failed(Errno.EIO)
        return _Answer.ok(records.payload())


def _bytes(span: Span[UInt8, _]) -> List[UInt8]:
    """A copy of `span`."""
    var out = List[UInt8](capacity=len(span))
    out.extend(span)
    return out^


def _send(var replier: Replier, payload: Span[UInt8, _]) -> Bool:
    """Answers with `payload`; whether the kernel took it (not when the
    connection is gone)."""
    try:
        replier^.ok(payload)
        return True
    except:
        return False


def _fail(var replier: Replier, errno: Errno) -> Bool:
    """Answers with `errno`; whether the kernel took it."""
    try:
        replier^.error(errno)
        return True
    except:
        return False
