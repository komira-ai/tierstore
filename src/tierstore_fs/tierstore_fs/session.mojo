# =============================================================================
# session.mojo: one connection of the node's mount, between the kernel and the
# adapter (the Rust release's crates/tsfuse/src/session.rs and transport.rs,
# as crates/tierstore/src/server/treefs/serving.rs uses them for the node's
# mount).
#
# INIT (`answer_init`). The first request of a connection is the kernel's
# INIT, read with a buffer of `MIN_READ_BUFFER` bytes and answered with the
# terms of komira's `InitConfig.put()`, the terms the Rust node's mount asks
# for (the put directory is below its root). A kernel of a newer major
# version is answered with this one's and asked again; one older than 7.23
# is answered `EPROTO`, a first request that is not INIT, or an INIT too short
# to read, `EIO`, and the connection is not served.
#
# The readers (`serve_reader`). Each reads one request at a time from a
# descriptor of its own, into a buffer of `read_buffer_len` bytes made at
# start, and answers it on that descriptor before it reads the next. The
# session itself answers:
#   - FORGET and BATCH_FORGET: nothing (the kernel takes no answer). The tree
#     core of this step keeps no count of lookups: an inode number is an
#     entry's place in its tree, so a forget changes nothing.
#   - INTERRUPT: nothing. Every request is answered by the adapter, at once,
#     so no answer is replaced by `EINTR`, as the Rust node's mount does
#     (`ignore_interrupts`).
#   - DESTROY: success, and the reader ends.
#   - INIT once serving: `EIO`.
#   - A frame too short for its header, or whose length is not the bytes
#     read: `EIO`, when it holds the request's unique; nothing otherwise.
# Every other request goes to the adapter (node_fs.mojo), under the lock of
# the state the readers share (`Shared`): the tree core answers one request
# at a time, from memory and from files the cache holds. An OPEN is the one
# request that may wait on the network, for the fill of the file's pack, and
# does not hold that lock while it does: under the lock the adapter finds the
# file's span and answers at once when no fill is needed (an empty file, a
# refusal); otherwise the lock is given back, the fill runs holding only the
# fills' lock (`Shared.fills`), and the lock is taken again to open the file
# and answer. The fills of a mount are filled one at a time: the cache's real
# fill is safe for calls at once, but the trait (`PackSpans`) does not say so.
# Every other request is answered meanwhile.
#
# A read of the descriptor that answers 0 is the connection's end (an
# unmount, or the kernel's ENODEV); one interrupted (EINTR), or whose request
# was interrupted while it was read (ENOENT), or that another reader took
# first (EAGAIN), is read again; ECONNABORTED is the connection aborted.
# Any other failure ends the reader with the error.
# =============================================================================

from std.memory import ArcPointer

from fuse import (
    IN_HEADER_LEN,
    MIN_READ_BUFFER,
    Errno,
    FuseDevice,
    InitConfig,
    InitOutcome,
    Negotiated,
    Opcode,
    Replier,
    Request,
    WriteIn,
    parse_operation,
    parse_request,
)
from sync import SpinMutex
from tierstore_trees import PackSpans, Ticks

from .nfs_fs import fill
from .node_fs import NodeFs

comptime PAGE = 4096
"""The bytes of a page, which the kernel's READs are counted in."""

comptime DEFAULT_MAX_PAGES = 32
"""The pages of one READ when INIT granted no `MAX_PAGES`: the kernel's
default."""

comptime _EINTR: Int32 = 4
comptime _ENOENT: Int32 = 2
comptime _EAGAIN: Int32 = 11
comptime _ECONNABORTED: Int32 = 103


@fieldwise_init
struct ReaderEnd(Equatable, ImplicitlyCopyable, Writable):
    """Why a reader stopped."""

    var code: Int

    comptime UNMOUNTED = ReaderEnd(0)
    """The connection ended: the mount was unmounted (a read answered 0)."""
    comptime ABORTED = ReaderEnd(1)
    """The connection was aborted (ECONNABORTED)."""
    comptime DESTROYED = ReaderEnd(2)
    """The kernel sent DESTROY, which was answered."""

    def __eq__(self, other: ReaderEnd) -> Bool:
        return self.code == other.code

    def __ne__(self, other: ReaderEnd) -> Bool:
        return self.code != other.code

    def write_to[W: Writer](self, mut writer: W):
        if self.code == 0:
            writer.write("unmounted")
        elif self.code == 1:
            writer.write("aborted")
        else:
            writer.write("destroyed")


def read_buffer_len(negotiated: Negotiated) -> Int:
    """The bytes of a reader's buffer: the largest request the terms let the
    kernel send (a WRITE of `max_write` bytes behind its header and its
    arguments), and never less than `MIN_READ_BUFFER`, which the kernel
    refuses to read into."""
    return max(MIN_READ_BUFFER, IN_HEADER_LEN + WriteIn.SIZE + Int(negotiated.reply.max_write))


def max_read(negotiated: Negotiated) -> Int:
    """The most bytes one READ may ask for under the terms: `max_pages`
    pages, or the kernel's default of 32 when `MAX_PAGES` was not granted."""
    var pages = Int(negotiated.reply.max_pages)
    return (pages if pages > 0 else DEFAULT_MAX_PAGES) * PAGE


def _unique_of(frame: Span[UInt8, _]) -> Optional[UInt64]:
    """The unique of the request at the start of `frame`, if it holds those
    bytes (8 to 16 of the header)."""
    if len(frame) < 16:
        return None
    var unique = UInt64(0)
    for i in range(8):
        unique |= UInt64(frame[8 + i]) << UInt64(8 * i)
    return unique


def _answer_errno(device: ArcPointer[FuseDevice], unique: UInt64, errno: Errno) -> Bool:
    """Answers request `unique` with `errno`; whether the kernel took it."""
    try:
        var replier = Replier(unique, device)
        replier^.error(errno)
        return True
    except:
        return False


def _answer_empty(device: ArcPointer[FuseDevice], unique: UInt64) -> Bool:
    """Answers request `unique` with success and no payload."""
    var none = List[UInt8]()
    try:
        var replier = Replier(unique, device)
        replier^.ok(Span(none))
        return True
    except:
        return False


def _refuse_frame(device: ArcPointer[FuseDevice], frame: Span[UInt8, _]):
    """Answers a frame that does not read `EIO`, if it holds its unique."""
    var unique = _unique_of(frame)
    if unique:
        _ = _answer_errno(device, unique.value(), Errno.EIO)


# ---- INIT --------------------------------------------------------------------


def _init_step[o: Origin[mut=False]](
    frame: Span[UInt8, o], device: ArcPointer[FuseDevice], config: InitConfig
) raises -> Optional[Negotiated]:
    """Answers the first request of a connection, `frame`: the terms agreed,
    or none when the kernel is asked for INIT again (it offered a newer major
    version). Raises, after the refusal is answered, when the connection
    cannot be served."""
    var request: Request[o]
    try:
        request = parse_request(frame)
    except e:
        _refuse_frame(device, frame)
        raise Error(String("tierstore fs: the kernel's first request does not read: ", e))
    if request.header.opcode != Opcode.INIT.code():
        _ = _answer_errno(device, request.header.unique, Errno.EIO)
        raise Error(String("tierstore fs: the kernel's first request is opcode ", request.header.opcode, ", not INIT"))
    var outcome: InitOutcome
    try:
        outcome = config.negotiate(parse_operation(request).init_in())
    except e:
        _ = _answer_errno(device, request.header.unique, e.errno())
        raise Error(String("tierstore fs: the kernel's INIT is refused: ", e))
    var reply = outcome.reply.encode()
    try:
        var replier = Replier(request.header.unique, device)
        replier^.ok(Span(reply))
    except e:
        raise Error(String("tierstore fs: the answer to INIT is not taken: ", e))
    if outcome.accepted():
        return outcome.terms.value().copy()
    return None


def answer_init(device: ArcPointer[FuseDevice], config: InitConfig) raises -> Negotiated:
    """Reads the kernel's INIT from `device` and answers it with `config`'s
    terms; the terms agreed. Raises when the connection ends first, or cannot
    be served (the module header)."""
    var buffer = List[UInt8](length=MIN_READ_BUFFER, fill=UInt8(0))
    while True:
        var count: Int
        try:
            count = device[].read_frame(Span(buffer))
        except e:
            raise Error(String("tierstore fs: ", e))
        if count == 0:
            raise Error("tierstore fs: the connection ended before the kernel's INIT")
        var agreed = _init_step(Span(buffer)[0:count], device, config)
        if agreed:
            return agreed.value().copy()


# ---- the readers -------------------------------------------------------------


struct Shared[P: PackSpans, T: Ticks](Movable):
    """What the readers of a connection share: the adapter, under `lock`,
    and `fills`, the lock of the fills of its OPENs, which is taken with
    `lock` not held (the module header)."""

    var lock: SpinMutex
    var fills: SpinMutex
    var fs: NodeFs[Self.P, Self.T]

    def __init__(out self, var fs: NodeFs[Self.P, Self.T]):
        self.lock = SpinMutex()
        self.fills = SpinMutex()
        self.fs = fs^


def _open_apart[P: PackSpans, T: Ticks, o: Origin[mut=False]](
    mut shared: ArcPointer[Shared[P, T]], request: Request[o], device: ArcPointer[FuseDevice]
):
    """Answers the OPEN `request` (the module header): the file's span under
    the lock, the fill under the fills' lock alone, the open under the lock
    again."""
    shared[].lock.lock()
    var span = shared[].fs.open_begin(request, device)
    shared[].lock.unlock()
    if not span:
        return
    # Only the cache's pack files are asked, which no other request touches,
    # so the core's lock is not held (nor needed) for the length of the fill.
    shared[].fills.lock()
    var filled = fill(shared[].fs.core().spans(), span.value())
    shared[].fills.unlock()
    shared[].lock.lock()
    shared[].fs.open_finish(request, device, span.value(), filled.held)
    shared[].lock.unlock()


def route[P: PackSpans, T: Ticks, o: Origin[mut=False]](
    mut shared: ArcPointer[Shared[P, T]], frame: Span[UInt8, o], device: ArcPointer[FuseDevice]
) -> Bool:
    """Answers the request `frame`, read from `device`: the session's own
    opcodes here, every other by the adapter. Whether it was DESTROY."""
    var request: Request[o]
    try:
        request = parse_request(frame)
    except:
        _refuse_frame(device, frame)
        return False
    var code = request.header.opcode
    if code == Opcode.FORGET.code() or code == Opcode.BATCH_FORGET.code() or code == Opcode.INTERRUPT.code():
        return False
    if code == Opcode.DESTROY.code():
        _ = _answer_empty(device, request.header.unique)
        return True
    if code == Opcode.INIT.code():
        _ = _answer_errno(device, request.header.unique, Errno.EIO)
        return False
    if code == Opcode.OPEN.code():
        _open_apart(shared, request, device)
        return False
    # The core answers one request at a time. A reader that waits here
    # sleeps after a few tries (komira's `SpinMutex`), so the others do not
    # spin while one reads a cache file; `handle` raises nothing, so the
    # lock is always given back.
    shared[].lock.lock()
    shared[].fs.handle(request, device)
    shared[].lock.unlock()
    return False


def serve_reader[P: PackSpans, T: Ticks](
    mut shared: ArcPointer[Shared[P, T]], device: ArcPointer[FuseDevice], mut buffer: List[UInt8]
) raises -> ReaderEnd:
    """Reads and answers the requests of `device` into `buffer` until the
    connection ends or the kernel sends DESTROY; why it stopped. Raises a read
    that fails otherwise."""
    while True:
        var count = 0
        var again = False
        try:
            count = device[].read_frame(Span(buffer))
        except e:
            if e.errno == _EINTR or e.errno == _ENOENT or e.errno == _EAGAIN:
                again = True
            elif e.errno == _ECONNABORTED:
                return ReaderEnd.ABORTED
            else:
                raise Error(String("tierstore fs: ", e))
        if again:
            continue
        if count == 0:
            return ReaderEnd.UNMOUNTED
        if route(shared, Span(buffer)[0:count], device):
            return ReaderEnd.DESTROYED
