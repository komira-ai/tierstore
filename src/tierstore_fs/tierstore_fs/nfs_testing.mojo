# =============================================================================
# nfs_testing.mojo: what the tests of the NFS front run on.
#
# `WireClient` writes the records of the Rust release's wire client
# (komira-ai/tierstore crates/tierstore/src/server/treefs/nfs/wire_client.rs,
# SHA-256 748453ba63b3a4af755e5b5666e51d9fa5d6c547d50b80a2ebca86254ea2ee35,
# `Client::send`): one last fragment, the xid from 101 up, AUTH_SYS of stamp
# 7, machine `test`, a uid and a gid and no groups (or AUTH_NONE), an
# AUTH_NONE verifier, version 3 for every program. komira's nfs3_server holds
# its answers to these records (its tests/test_wire_frames.mojo); the tests
# of this package hold the client to the same captured frames, then send its
# calls to this front. `Dec` reads a reply as that client's `Dec` does.
#
# `NfsRig` is a server over the sample tree placed at `files` (testing.mojo)
# whose handles carry `EPOCH`; `ask` answers one record of the client, as a
# connection would. `NfsClient` is a TCP client of a front that is served.
# `RefusingListener` is a loopback listener whose accepts fail with the errno
# its `Refusals` give while the test says so, and counts every accept; the
# test may take the connections that wait off its queue (`drop_waiting`).
#
# `FakeRunner` is the runner of the mount's tests: it keeps every command and
# its limit and every pause, answers each program with what the test queued
# for it (success with no output otherwise), refuses to run the programs the
# test names, and, while `umount` runs, can check that the front still
# answers a NULL call.
# =============================================================================

from std.builtin.swap import swap
from std.memory import ArcPointer
from std.sys.info import CompilationTarget
from std.testing import assert_equal

from async_rt.ops.waker_sink import NoopSink
from async_rt.reactor.reactor import BACKEND_EPOLL, BACKEND_KQUEUE, Reactor
from async_rt.reactor.socket_io import TRY_IO_ERROR, TryIoResult, try_io_read
from async_rt.reactor.socket_setup import wait_readable
from async_rt.runtime.tcp_stream import TcpListener, TcpStream
from atomic_alias import AtomicI32
from nfs3_server import FileAttr, FileId, FileType, MOUNT_PROGRAM, NFS_PROGRAM, NfsConfig, NfsServer, NfsTime, RecordReader
from tierstore_trees import VirtualTicks
from tierstore_trees.fs_testing import PackFiles

from .nfs_front import NfsListener
from .nfs_fs import NodeNfs
from .nfs_mount import Ran, Runner, UMOUNT
from .testing import sample_core

comptime EPOCH: UInt32 = 0x5EED_0001
"""The epoch of the handles of the tests (the Rust tests' `EPOCH`)."""
comptime ME_UID: UInt32 = 1234
"""The uid of the client's calls."""
comptime ME_GID: UInt32 = 20
"""The gid of the client's calls."""
comptime ANSWER_WAIT_MS = 30_000
"""The longest `NfsClient` waits for a byte of a reply before it fails."""

comptime ECONNABORTED: Int32 = 53 if CompilationTarget.is_macos() else 103
"""The errno of a connection its client ended before it was accepted."""
comptime EMFILE: Int32 = 24
"""The errno of a process out of descriptors."""

comptime NULL: UInt32 = 0
comptime GETATTR: UInt32 = 1
comptime SETATTR: UInt32 = 2
comptime LOOKUP: UInt32 = 3
comptime ACCESS: UInt32 = 4
comptime READLINK: UInt32 = 5
comptime READ: UInt32 = 6
comptime WRITE: UInt32 = 7
comptime CREATE: UInt32 = 8
comptime MKDIR: UInt32 = 9
comptime SYMLINK: UInt32 = 10
comptime MKNOD: UInt32 = 11
comptime REMOVE: UInt32 = 12
comptime RMDIR: UInt32 = 13
comptime RENAME: UInt32 = 14
comptime LINK: UInt32 = 15
comptime READDIRPLUS: UInt32 = 17
comptime FSINFO: UInt32 = 19

comptime TestNfs = NodeNfs[PackFiles, VirtualTicks]
"""The file system of the tests."""


def _nibble(c: UInt8) -> Int:
    if c >= UInt8(ord("a")):
        return Int(c) - ord("a") + 10
    return Int(c) - ord("0")


def bytes_of_hex(text: String) -> List[UInt8]:
    """The bytes of the hex digits `text`."""
    var chars = text.as_bytes()
    var out = List[UInt8](capacity=len(chars) // 2)
    for i in range(0, len(chars), 2):
        out.append(UInt8(_nibble(chars[i]) * 16 + _nibble(chars[i + 1])))
    return out^


def be32(mut out: List[UInt8], value: UInt32):
    """Appends `value`, big-endian."""
    for i in range(4):
        out.append(UInt8((value >> UInt32(24 - 8 * i)) & 0xFF))


def be64(mut out: List[UInt8], value: UInt64):
    """Appends `value`, big-endian."""
    be32(out, UInt32(value >> 32))
    be32(out, UInt32(value & 0xFFFF_FFFF))


def opaque(mut out: List[UInt8], bytes: Span[UInt8, _]):
    """Appends `bytes` as XDR opaque data: its length, it, and zeros to a
    multiple of 4."""
    be32(out, UInt32(len(bytes)))
    for i in range(len(bytes)):
        out.append(bytes[i])
    while len(out) % 4 != 0:
        out.append(0)


def fh(handle: List[UInt8]) -> List[UInt8]:
    """`handle` as a call's argument."""
    var out = List[UInt8]()
    opaque(out, Span(handle))
    return out^


def named(handle: List[UInt8], name: String) -> List[UInt8]:
    """The arguments of a call on `name` in the directory `handle`."""
    var out = fh(handle)
    opaque(out, name.as_bytes())
    return out^


def short_handle(id: UInt64) -> List[UInt8]:
    """The eight bytes, big-endian, of `id`: the handles of komira's tree the
    captured frames carry."""
    var out = List[UInt8]()
    be64(out, id)
    return out^


struct WireClient(Movable):
    """The records of the Rust wire client (the module header)."""

    var xid: UInt32

    def __init__(out self):
        self.xid = 100

    def frame(
        mut self, program: UInt32, procedure: UInt32, user: Bool, uid: UInt32, gid: UInt32, args: List[UInt8]
    ) -> List[UInt8]:
        """The record `send` writes: AUTH_SYS of `uid` and `gid` when `user`,
        AUTH_NONE otherwise; its record mark first."""
        self.xid += 1
        var body = List[UInt8]()
        var flavor = UInt32(0)
        if user:
            flavor = 1
            be32(body, 7)
            opaque(body, "test".as_bytes())
            be32(body, uid)
            be32(body, gid)
            be32(body, 0)
        var record = List[UInt8]()
        be32(record, self.xid)
        be32(record, 0)
        be32(record, 2)
        be32(record, program)
        be32(record, 3)
        be32(record, procedure)
        be32(record, flavor)
        opaque(record, Span(body))
        be32(record, 0)
        be32(record, 0)
        record.extend(Span(args))
        var out = List[UInt8]()
        be32(out, 0x8000_0000 | UInt32(len(record)))
        out.extend(Span(record))
        return out^

    def me(mut self, procedure: UInt32, args: List[UInt8]) -> List[UInt8]:
        """A call of the NFS program as `ME_UID`."""
        return self.frame(NFS_PROGRAM, procedure, True, ME_UID, ME_GID, args)


struct Dec(Movable):
    """A cursor over a reply's body."""

    var data: List[UInt8]
    var at: Int

    def __init__(out self, var data: List[UInt8], at: Int = 0):
        self.data = data^
        self.at = at

    def _need(self, count: Int) raises:
        """Raises when the reply holds fewer than `count` bytes past the
        cursor."""
        if self.at + count > len(self.data):
            raise Error(String("the reply ends at ", len(self.data), ", before ", count, " bytes at ", self.at))

    def u32(mut self) raises -> UInt32:
        self._need(4)
        var value = UInt32(0)
        for i in range(4):
            value = (value << 8) | UInt32(self.data[self.at + i])
        self.at += 4
        return value

    def u64(mut self) raises -> UInt64:
        var high = UInt64(self.u32())
        return (high << 32) | UInt64(self.u32())

    def opaque(mut self) raises -> List[UInt8]:
        var length = Int(self.u32())
        self._need(length)
        var out = List[UInt8](capacity=length)
        out.extend(Span(self.data)[self.at : self.at + length])
        self.at += (length + 3) // 4 * 4
        return out^

    def skip(mut self, count: Int):
        self.at += count

    def attr(mut self) raises -> FileAttr:
        var kind = self.u32()
        var mode = self.u32()
        var nlink = self.u32()
        var uid = self.u32()
        var gid = self.u32()
        var size = self.u64()
        var used = self.u64()
        var major = self.u32()
        var minor = self.u32()
        var fsid = self.u64()
        var fileid = self.u64()
        var atime = NfsTime(seconds=self.u32(), nseconds=self.u32())
        var mtime = NfsTime(seconds=self.u32(), nseconds=self.u32())
        var ctime = NfsTime(seconds=self.u32(), nseconds=self.u32())
        return FileAttr(
            FileType(kind), mode, nlink, uid, gid, size, used, major, minor, fsid, FileId(fileid), atime, mtime, ctime
        )

    def post_op_attr(mut self) raises -> Optional[FileAttr]:
        if self.u32() == 1:
            return self.attr()
        return None

    def done(self) -> Bool:
        return self.at == len(self.data)


struct Reply(Movable):
    """A reply read: its accept status and the rest of its body."""

    var accepted: UInt32
    var body: Dec

    def __init__(out self, accepted: UInt32, var body: Dec):
        self.accepted = accepted
        self.body = body^

    def status(mut self) raises -> UInt32:
        """The NFS status of an accepted reply, read off the body."""
        assert_equal(self.accepted, 0, "the call was accepted")
        return self.body.u32()


def reply_of(var record: List[UInt8], xid: UInt32) raises -> Reply:
    """The reply `record` (its mark removed), which answers `xid`."""
    var dec = Dec(record^)
    assert_equal(dec.u32(), xid, "the reply names the call")
    assert_equal(dec.u32(), 1, "a reply")
    assert_equal(dec.u32(), 0, "accepted")
    _ = dec.u32()
    _ = dec.opaque()
    var accepted = dec.u32()
    return Reply(accepted, dec^)


def nfs_of(name: String) raises -> TestNfs:
    """The file system of the sample core of `name`, its handles of `EPOCH`,
    keeping 64 files in each of 64 shards."""
    return TestNfs(sample_core(name), EPOCH, 64, 64)


struct NfsRig(Movable):
    """A server over the sample tree, and a client (the module header)."""

    var server: NfsServer[TestNfs]
    var client: WireClient

    def __init__(out self, name: String) raises:
        self.server = NfsServer(nfs_of(name), NfsConfig())
        self.client = WireClient()

    def __init__(out self, var fs: TestNfs):
        self.server = NfsServer(fs^, NfsConfig())
        self.client = WireClient()

    def answer(mut self, frame: List[UInt8]) raises -> Reply:
        """The reply to the record `frame`, the client's last."""
        var reader = RecordReader(1 << 21)
        assert_equal(reader.push(Span(frame)), len(frame))
        var out = List[UInt8]()
        assert_equal(self.server.answer(reader.record(), out), True, "the record is a call")
        return reply_of(out^, self.client.xid)

    def nfs(mut self, procedure: UInt32, args: List[UInt8], uid: UInt32 = ME_UID, gid: UInt32 = ME_GID) raises -> Reply:
        """The reply to a call of `procedure` as `uid` and `gid`."""
        return self.answer(self.client.frame(NFS_PROGRAM, procedure, True, uid, gid, args))

    def anonymous(mut self, procedure: UInt32, args: List[UInt8]) raises -> Reply:
        """The reply to a call of `procedure` of AUTH_NONE."""
        return self.answer(self.client.frame(NFS_PROGRAM, procedure, False, 0, 0, args))

    def mount(mut self, path: String = "/") raises -> List[UInt8]:
        """The handle MNT of `path` gives (as root, as the Rust client
        mounts)."""
        var args = List[UInt8]()
        opaque(args, path.as_bytes())
        var reply = self.answer(self.client.frame(MOUNT_PROGRAM, 1, True, 0, 0, args))
        assert_equal(reply.status(), 0, "MNT succeeds")
        return reply.body.opaque()

    def lookup(mut self, dir: List[UInt8], name: String) raises -> List[UInt8]:
        """The handle of `name` in `dir`; raises unless it is found."""
        var reply = self.nfs(LOOKUP, named(dir, name))
        assert_equal(reply.status(), 0, String("LOOKUP ", name))
        return reply.body.opaque()

    def walk(mut self, path: String) raises -> List[UInt8]:
        """The handle of `path` below the mount's root."""
        var at = self.mount()
        for name in path.split("/"):
            at = self.lookup(at, String(name))
        return at^


def _reactor() raises -> Reactor[NoopSink]:
    comptime if CompilationTarget.is_macos():
        return Reactor[NoopSink](NoopSink(_placeholder=UInt8(0)), BACKEND_KQUEUE)
    else:
        return Reactor[NoopSink](NoopSink(_placeholder=UInt8(0)), BACKEND_EPOLL)


struct NfsClient(Movable):
    """A TCP client of a front that is served."""

    var reactor: Reactor[NoopSink]
    var stream: TcpStream
    var wire: WireClient
    var pending: List[UInt8]
    """Bytes read past the last reply taken."""

    def __init__(out self, port: UInt16) raises:
        self.reactor = _reactor()
        self.stream = TcpStream.connect_loopback[NoopSink](self.reactor, port)
        self.wire = WireClient()
        self.pending = List[UInt8]()

    def __deinit__(deinit self):
        """The stream before the reactor it is registered with."""
        _ = self.stream^
        _ = self.reactor^

    def send(mut self, bytes: Span[UInt8, _]) raises:
        """Sends `bytes`, all of them."""
        var sent = 0
        while sent < len(bytes):
            sent += Int(self.stream.write[NoopSink](self.reactor, bytes[sent:]))

    def _fill(mut self, mut got: List[UInt8], want: Int) raises -> Bool:
        """Reads until `got` holds `want` bytes; False if the connection
        ended first. Raises when no byte comes within `ANSWER_WAIT_MS`."""
        var buf = List[UInt8](length=1 << 16, fill=UInt8(0))
        while len(got) < want:
            var r = try_io_read(self.stream.fd(), Span(buf))
            if r.is_would_block():
                if not wait_readable(self.stream.fd(), Int32(-1), ANSWER_WAIT_MS):
                    raise Error(String("NfsClient: no reply within ", ANSWER_WAIT_MS, " ms"))
                continue
            if r.is_error() or Int(r.value()) <= 0:
                return False
            got.extend(Span(buf)[0 : Int(r.value())])
        return True

    def record(mut self) raises -> List[UInt8]:
        """The next reply record, its mark removed; raises if the connection
        ends first. Bytes read past it are kept for the next."""
        var got = List[UInt8]()
        swap(got, self.pending)
        var length = 0
        if self._fill(got, 4):
            var mark = (UInt32(got[0]) << 24) | (UInt32(got[1]) << 16) | (UInt32(got[2]) << 8) | UInt32(got[3])
            assert_equal(mark >> 31, 1, "one last fragment")
            length = Int(mark & 0x7FFF_FFFF)
        if not self._fill(got, 4 + length) or len(got) < 4:
            raise Error("NfsClient: the connection ended before a whole reply")
        var out = List[UInt8](capacity=length)
        out.extend(Span(got)[4 : 4 + length])
        self.pending.extend(Span(got)[4 + length :])
        return out^

    def call(mut self, frame: List[UInt8]) raises -> Reply:
        """Sends the record `frame`, the client's last, and reads its
        reply."""
        self.send(Span(frame))
        return reply_of(self.record(), self.wire.xid)

    def ended(mut self) raises -> Bool:
        """Whether the server closed the connection (no reply byte comes
        before its end)."""
        var got = List[UInt8]()
        return not self._fill(got, 1)


struct _RefusalWords(Movable):
    var errno: AtomicI32
    var calls: AtomicI32

    def __init__(out self):
        self.errno = AtomicI32(Int32(0))
        self.calls = AtomicI32(Int32(0))


struct Refusals(Copyable, Movable):
    """What a `RefusingListener` does, and the accepts it was asked; its
    copies share them."""

    var _words: ArcPointer[_RefusalWords]

    def __init__(out self):
        self._words = ArcPointer(_RefusalWords())

    def __init__(out self, *, copy: Self):
        self._words = copy._words

    def refuse(self, errno: Int32):
        """Every accept from now on fails with `errno`."""
        self._words[].errno.store(errno)

    def allow(self):
        """Every accept from now on accepts."""
        self._words[].errno.store(Int32(0))

    def calls(self) -> Int:
        """The accepts asked of the listener."""
        return Int(self._words[].calls.load())


struct RefusingListener(NfsListener):
    """A listener on a loopback port the system picks (the module header)."""

    var _listener: TcpListener
    var _refusals: Refusals

    def __init__(out self, refusals: Refusals) raises:
        self._listener = TcpListener.bind_loopback(UInt16(0), Int32(16))
        self._refusals = refusals.copy()

    def fd(self) -> Int32:
        return self._listener.fd()

    def port(self) raises -> UInt16:
        return self._listener.local_port()

    def drop_waiting(mut self) -> Int:
        """Takes the connections that wait off the queue and closes them,
        asking no accept the acceptor counts (as clients that went away);
        how many."""
        var dropped = 0
        while True:
            var got = self._listener.try_accept()
            if not got.is_ready():
                return dropped
            _ = TcpStream(Int32(Int(got.value())))
            dropped += 1

    def try_accept(mut self) -> TryIoResult:
        _ = self._refusals._words[].calls.fetch_add(Int32(1))
        var errno = self._refusals._words[].errno.load()
        if errno != 0:
            return TryIoResult(_state=TRY_IO_ERROR, _value=Int64(errno))
        return self._listener.try_accept()


def answers_null(port: UInt16) raises -> Bool:
    """Whether a front served on `port` answers a NULL call."""
    var client = NfsClient(port)
    var frame = client.wire.frame(NFS_PROGRAM, NULL, True, ME_UID, ME_GID, List[UInt8]())
    var reply = client.call(frame)
    return reply.accepted == 0 and reply.body.done()


struct _Script(Movable):
    var calls: List[List[String]]
    var limits: List[Int]
    var pauses: List[Int]
    var programs: List[String]
    var answers: List[Ran]
    var cannot: List[String]
    var probe_port: UInt16
    var probes: List[Bool]

    def __init__(out self):
        self.calls = List[List[String]]()
        self.limits = List[Int]()
        self.pauses = List[Int]()
        self.programs = List[String]()
        self.answers = List[Ran]()
        self.cannot = List[String]()
        self.probe_port = 0
        self.probes = List[Bool]()


struct FakeRunner(Copyable, Runner):
    """The runner of the mount's tests (the module header); every copy keeps
    the same record."""

    var _script: ArcPointer[_Script]

    def __init__(out self):
        self._script = ArcPointer(_Script())

    def __init__(out self, *, copy: Self):
        self._script = copy._script

    def answer(mut self, program: String, success: Bool, stdout: String = "", stderr: String = "", timed_out: Bool = False):
        """Queues what the next run of `program` gives."""
        self._script[].programs.append(program)
        self._script[].answers.append(Ran(success, stdout, stderr, timed_out))

    def cannot_run(mut self, program: String):
        """Makes every run of `program` fail to start."""
        self._script[].cannot.append(program)

    def probe_while_unmounting(mut self, port: UInt16):
        """Checks, at each `umount`, that the front on `port` answers."""
        self._script[].probe_port = port

    def calls(self) -> List[List[String]]:
        """Every command run, in order."""
        return self._script[].calls.copy()

    def programs(self) -> List[String]:
        """The program of every command run, in order."""
        var out = List[String]()
        for call in self._script[].calls:
            out.append(call[0].copy())
        return out^

    def limits(self) -> List[Int]:
        """The limit of every command run, in order."""
        return self._script[].limits.copy()

    def pauses(self) -> List[Int]:
        """Every pause, in order."""
        return self._script[].pauses.copy()

    def probes(self) -> List[Bool]:
        """Whether the front answered, at each `umount`."""
        return self._script[].probes.copy()

    def run(mut self, argv: List[String], limit_ms: Int) raises -> Ran:
        self._script[].calls.append(argv.copy())
        self._script[].limits.append(limit_ms)
        var program = argv[0].copy()
        for refused in self._script[].cannot:
            if refused == program:
                raise Error("no such program")
        if program == UMOUNT and self._script[].probe_port != 0:
            self._script[].probes.append(answers_null(self._script[].probe_port))
        for i in range(len(self._script[].programs)):
            if self._script[].programs[i] == program:
                _ = self._script[].programs.pop(i)
                return self._script[].answers.pop(i)
        return Ran(True, String(), String(), False)

    def pause(mut self, ms: Int):
        self._script[].pauses.append(ms)


def joined_calls(calls: List[List[String]]) -> List[String]:
    """Each command as a line."""
    var out = List[String]()
    for call in calls:
        var line = String()
        for i in range(len(call)):
            if i > 0:
                line += " "
            line += call[i]
        out.append(line^)
    return out^
