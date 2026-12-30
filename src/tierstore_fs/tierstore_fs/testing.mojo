# =============================================================================
# testing.mojo: what the tests of this package run on (the Rust release's
# crates/tierstore/src/server/treefs/fakedev.rs, and the `Wire` and `sample`
# of its node_fs_tests.rs and testing.rs).
#
# `FakeKernel` is the kernel's end of a connection: a datagram socket pair
# stands in for `/dev/fuse` (like the device, it gives one message per read
# and takes one per write). The test writes a request's frame on the
# kernel's end; the adapter reads it from the other end, the `device`, and
# answers there. `messages` reads back everything the adapter wrote since,
# up to a marker it writes on the device itself, so a test sees an answer
# that should not be there without waiting for anything.
#
# `KernelEnd` is how a test ends a connection whose readers did not all
# start: it closes the kernel's end of a stream socket pair, after which every
# read of the device's end answers 0, as every read of `/dev/fuse` ends once
# the mount is gone. (A datagram pair's reads would not end.)
#
# `Rig` is an adapter over a tree core with the sample tree placed at
# `files`, and its fake kernel. `sample_tree` is the Rust tests' sample:
#
#   big.bin    300000 bytes, byte i is i % 251
#   bin/       cc (3000 bytes, i % 241, mode 0755), tool ("tool bytes")
#   empty.h    no bytes
#   include/   a.h ("int a;")
#   lib        a link to `bin`
#
# its files spans of one pack, `pk`, which the rig's cache holds.
# =============================================================================

from std.builtin.swap import swap
from std.memory import ArcPointer
from std.testing import assert_equal

from fuse import FuseDevice, InHeader, OutHeader, parse_request
from libc.owned_fd import OwnedFd
from libc.unix_socket import SocketKind, recv_frame, send_frame, unix_socketpair
from tierstore_trees import VirtualTicks
from tierstore_trees.fs_testing import FsCore, PackFiles, at_paths, bytes_of_text, empty_core, place, walk
from tstr_codec import BlobSource, BuiltTree, NewEntry, TreeDigest, TreeLimits, build_tree

from .node_fs import NodeFs
from .serving import ConnectionEnd, FsMount, Readers
from .session import Shared

comptime MARKER: UInt8 = 0xEE
"""The one byte of the message `messages` ends at."""

comptime BIG_LEN = 300_000
"""The bytes of `big.bin`."""
comptime CC_LEN = 3000
"""The bytes of `bin/cc`."""

comptime RIG_MAX_READ = 1 << 20
"""The most bytes one READ of the rig is answered with: the 256 pages of the
terms of the node's mount."""

comptime FsAdapter = NodeFs[PackFiles, VirtualTicks]
"""The adapter of the tests."""
comptime FsShared = Shared[PackFiles, VirtualTicks]
"""What the readers of the tests share."""
comptime FsReaders = Readers[PackFiles, VirtualTicks]
"""The readers of the tests."""
comptime FsServed = FsMount[PackFiles, VirtualTicks]
"""A mount of the tests, served."""


def own(fd: Int32) raises -> OwnedFd:
    """A descriptor of the open file `fd` that the caller owns alone: `fd`
    passed over a socket pair (SCM_RIGHTS). `fd`'s owner must stay alive
    until this returns."""
    var carrier = unix_socketpair(SocketKind.DATAGRAM)
    var one: List[UInt8] = [0]
    _ = send_frame(carrier.first.raw(), Span(one), fd)
    var buf = List[UInt8](length=1, fill=0)
    var got = recv_frame(carrier.second.raw(), Span(buf))
    _ = carrier^  # open until the descriptor has come through
    return got.descriptor.take()


struct KernelEnd(ConnectionEnd):
    """The kernel's end of a stream socket pair, closed when the connection
    is ended. One of no descriptor (`none`) cannot end its connection: `end`
    raises."""

    var kernel: OwnedFd

    def __init__(out self, var kernel: OwnedFd):
        self.kernel = kernel^

    @staticmethod
    def none() -> KernelEnd:
        """An end of no descriptor: for readers that all start, or a
        connection that cannot be ended."""
        return KernelEnd(OwnedFd(Int32(-1)))

    def end(mut self) raises:
        """Closes the kernel's end; raises when there is none."""
        if self.kernel.raw() < 0:
            raise Error("the fake connection has no kernel's end to close")
        var gone = OwnedFd(Int32(-1))
        swap(gone, self.kernel)
        _ = gone^


@fieldwise_init
struct Reply(Copyable, Movable):
    """One answer, read back: the request it answers, its errno (positive; 0
    for success) and its payload."""

    var unique: UInt64
    var errno: Int32
    var body: List[UInt8]


def reply_of(message: List[UInt8]) raises -> Reply:
    """`message` read as an answer; raises unless its header's length is its
    byte count."""
    var header = OutHeader.decode(Span(message))
    assert_equal(Int(header.len), len(message), "an answer's length is its byte count")
    var body = List[UInt8](capacity=len(message) - OutHeader.SIZE)
    body.extend(Span(message)[OutHeader.SIZE:])
    return Reply(header.unique, -header.error, body^)


struct FakeKernel(Movable):
    """The kernel's end of a connection, and the other end, `device`."""

    var device: ArcPointer[FuseDevice]
    var kernel: OwnedFd
    var _unique: UInt64

    def __init__(out self) raises:
        var pair = unix_socketpair(SocketKind.DATAGRAM)
        var mine = OwnedFd(Int32(-1))
        var theirs = OwnedFd(Int32(-1))
        swap(mine, pair.first)
        swap(theirs, pair.second)
        self.device = ArcPointer(FuseDevice.from_fd(mine^))
        self.kernel = theirs^
        self._unique = 0

    def close_kernel(mut self):
        """Closes the kernel's end: what the device's end writes from now on
        is refused, what was written to it before is still read."""
        var gone = OwnedFd(Int32(-1))
        swap(gone, self.kernel)
        _ = gone^

    def another_device(self) raises -> ArcPointer[FuseDevice]:
        """Another descriptor of the device's end: one more reader of the
        same connection."""
        return ArcPointer(FuseDevice.from_fd(own(self.device[].raw())))

    def frame(mut self, opcode: UInt32, nodeid: UInt64, body: List[UInt8]) -> List[UInt8]:
        """The frame of a request: the next unique, `opcode`, `nodeid` and
        `body`."""
        self._unique += 1
        var frame = InHeader(
            len=UInt32(InHeader.SIZE + len(body)), opcode=opcode, unique=self._unique, nodeid=nodeid, pid=1
        ).encode()
        frame.extend(Span(body))
        return frame^

    def last_unique(self) -> UInt64:
        """The unique of the last request framed."""
        return self._unique

    def write(self, frame: List[UInt8]) raises:
        """Writes `frame` on the kernel's end."""
        _ = send_frame(self.kernel.raw(), Span(frame))

    def send(mut self, opcode: UInt32, nodeid: UInt64, body: List[UInt8]) raises -> UInt64:
        """Writes a request on the kernel's end; its unique."""
        self.write(self.frame(opcode, nodeid, body))
        return self._unique

    def next(self) raises -> List[UInt8]:
        """The next message the device's end wrote (waits for one)."""
        var buf = List[UInt8](length=(1 << 20) + 4096, fill=0)
        var n = recv_frame(self.kernel.raw(), Span(buf)).byte_count
        var out = List[UInt8](capacity=n)
        out.extend(Span(buf)[0:n])
        return out^

    def messages(self) raises -> List[List[UInt8]]:
        """Every message the device's end wrote since, in order: read up to a
        marker this writes on the device now."""
        var marker: List[UInt8] = [MARKER]
        self.device[].write_reply(Span(marker))
        var out = List[List[UInt8]]()
        while True:
            var message = self.next()
            if len(message) == 1 and message[0] == MARKER:
                return out^
            out.append(message^)

    def reply(self) raises -> Reply:
        """The one message the device's end wrote since, as an answer; raises
        if it wrote none or more."""
        var all = self.messages()
        assert_equal(len(all), 1, "the device wrote one message")
        return reply_of(all[0])


def pattern(length: Int, modulo: Int) -> List[UInt8]:
    """`length` bytes, byte i being i % `modulo`."""
    var out = List[UInt8](capacity=length)
    for i in range(length):
        out.append(UInt8(i % modulo))
    return out^


def _sha(bytes: List[UInt8]) -> TreeDigest:
    return TreeDigest.of(Span(bytes))


def sample_tree() raises -> BuiltTree:
    """The sample tree (the module header), its files at their offsets of the
    pack `pk`: `big.bin` at 0, `bin/cc` after it, then `bin/tool` and
    `include/a.h`."""
    var entries = List[NewEntry]()
    entries.append(NewEntry.file("big.bin", _sha(pattern(BIG_LEN, 251)), BIG_LEN, source=BlobSource("pk", 0)))
    entries.append(
        NewEntry.file(
            "bin/cc", _sha(pattern(CC_LEN, 241)), CC_LEN, mode=UInt16(0o755), source=BlobSource("pk", BIG_LEN)
        )
    )
    entries.append(
        NewEntry.file("bin/tool", _sha(bytes_of_text("tool bytes")), 10, source=BlobSource("pk", BIG_LEN + CC_LEN))
    )
    entries.append(NewEntry.file("empty.h", _sha(List[UInt8]()), 0))
    entries.append(
        NewEntry.file("include/a.h", _sha(bytes_of_text("int a;")), 6, source=BlobSource("pk", BIG_LEN + CC_LEN + 10))
    )
    entries.append(NewEntry.symlink("lib", "bin"))
    return build_tree(None, entries, TreeLimits())


def sample_core(name: String) raises -> FsCore:
    """A core over an empty tree store in the scratch directory `name`, with
    the sample tree placed at `files` and its pack in the cache."""
    var core = empty_core(name)
    _ = place(core, sample_tree(), at_paths("files"))
    core.spans().put("pk", 0, pattern(BIG_LEN, 251))
    core.spans().put("pk", BIG_LEN, pattern(CC_LEN, 241))
    core.spans().put("pk", BIG_LEN + CC_LEN, bytes_of_text("tool bytes"))
    core.spans().put("pk", BIG_LEN + CC_LEN + 10, bytes_of_text("int a;"))
    return core^


struct Rig(Movable):
    """An adapter over `sample_core`, and its fake kernel."""

    var fs: FsAdapter
    var wire: FakeKernel

    def __init__(out self, name: String, max_read: Int = RIG_MAX_READ) raises:
        self.fs = FsAdapter(sample_core(name), max_read)
        self.wire = FakeKernel()

    def ino(mut self, path: String) raises -> UInt64:
        """The inode of `path` below the mount's root, looked up a name at a
        time (`files` is the sample tree's root)."""
        return walk(self.fs.core(), path).attr.ino

    def deliver_on(mut self, opcode: UInt32, nodeid: UInt64, body: List[UInt8], answer_on: ArcPointer[FuseDevice]) raises:
        """Writes a request on the kernel's end, reads it from the device and
        has the adapter answer it on `answer_on`."""
        _ = self.wire.send(opcode, nodeid, body)
        var buffer = List[UInt8](length=(1 << 20) + 4096, fill=0)
        var n = self.wire.device[].read_frame(Span(buffer))
        var request = parse_request(Span(buffer)[0:n])
        self.fs.handle(request, answer_on)

    def deliver(mut self, opcode: UInt32, nodeid: UInt64, body: List[UInt8]) raises -> List[List[UInt8]]:
        """Every message the adapter wrote for a request of `opcode` on
        `nodeid` with `body`."""
        var device = ArcPointer[FuseDevice](copy=self.wire.device)
        self.deliver_on(opcode, nodeid, body, device)
        return self.wire.messages()

    def ask(mut self, opcode: UInt32, nodeid: UInt64, body: List[UInt8]) raises -> Reply:
        """The one answer to a request; raises if the adapter wrote none or
        more."""
        var device = ArcPointer[FuseDevice](copy=self.wire.device)
        self.deliver_on(opcode, nodeid, body, device)
        var reply = self.wire.reply()
        assert_equal(reply.unique, self.wire.last_unique(), "the answer names the request")
        return reply^


def name_body(name: String) -> List[UInt8]:
    """A body of one name and its NUL."""
    var out = List[UInt8]()
    out.extend(name.as_bytes())
    out.append(0)
    return out^


def zeros(count: Int) -> List[UInt8]:
    """`count` zero bytes."""
    return List[UInt8](length=count, fill=0)
