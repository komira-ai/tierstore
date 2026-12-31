# =============================================================================
# nfs_front.mojo: the NFS front of the node's mount on macOS, served and
# mounted (the Rust release's crates/tierstore/src/server/treefs/nfs/run.rs
# and the serving of nfsserve's TCP listener it starts;
# docs/design/mojo-tierstore.md, sections 3.3 and 6, step T15).
#
# Serving (`NfsFront`). The front listens on `fs.nfs.listen` (a loopback
# address) and serves komira's `nfs3_server` over the file system of
# nfs_fs.mojo, on a work-stealing runtime of its own:
#
#   - A thread of its own accepts (`NfsAcceptor`, turned by the thread until
#     the front stops): it owns the runtime, waits for the listener at most
#     `POLL_MS` at a time (so a stop ends the wait within one), registers
#     each connection with the runtime's reactor and starts it as a task. A
#     connection the runtime has no room for (its tasks, fixed at the start:
#     `NfsLanes`) is closed and counted. An accept that fails is counted
#     (`NfsCounts.accept_failed`). One that took the connection off the
#     queue (ECONNABORTED) or was interrupted (EINTR) is asked again at the
#     next turn. Any other leaves the connection waiting (the process or the
#     system out of descriptors or buffers: EMFILE, ENFILE, ENOBUFS, ENOMEM):
#     it is said on stderr once in a row of such failures, and no accept is
#     asked until a connection ends or `ACCEPT_BACKOFF_MS` pass, so the
#     readable listener does not spin the thread.
#   - A connection is one task (`NfsConnection`), on whichever worker takes
#     it: it reads the socket without blocking, 64 KiB at a time, into a
#     record reader bounded by the largest call (`NfsConfig.max_call_bytes`);
#     each whole call goes to the I/O lane (the runtime's blocking pool) as a
#     job (`NfsJob`), since a READ reads a cache file and may wait for a fill;
#     the reply is written back without blocking. The calls of one
#     connection are answered one at a time, in order, so a connection has
#     at most one call on the lane, and a lane whose queue holds a call of
#     every connection never refuses one (`serve` refuses lanes whose does
#     not). The connection ends when the client closes it, or at a record
#     too large, one that is not a call, or a failed read or write.
#   - The tree core and komira's server answer one call at a time: a job
#     answers under one lock (`NfsShared`), and nothing under it waits for a
#     fill. A READ of a file whose fill goes on (nfs_fs.mojo, "The fills") is
#     answered NFS3ERR_JUKEBOX; the job then waits, holding no lock, until the
#     fill lands, and answers the call again, or until `fs.nfs.jukebox_after`
#     passes on the front's clock since the job began (or the front stops),
#     and sends the JUKEBOX, as the Rust front does. A waiting job holds a
#     thread of the I/O lane, so at most all its threads but one wait (one
#     always answers the other calls): a READ that finds them taken sends its
#     JUKEBOX at once, and its client asks again. The fills run one at a
#     time on a thread of their own (`_Filler`), with no lock held: every
#     other call, of every connection, is answered meanwhile.
#
# Mounting (`NfsServing`, `start_nfs`). A start makes sure the mount user is
# known before anything is bound, serves, and then, where `fs.nfs.mount` is
# on: a mount found at the mount point that was made from this address is
# kept, one made from another address is unmounted; the mount point is made
# if it is not there and the export mounted (nfs_mount.mojo), and its address
# noted in `fs.runtime_dir`. A mount that fails does not fail the start: the
# front serves without it and says why (`NfsServing.problem`). A note that
# cannot be written unmounts what was just mounted and fails the start. A
# stop unmounts while the front still answers (the client's last calls are
# answered, so the unmount does not wait on a mount that cannot reach its
# server), and only then stops serving.
#
# Not here: the watch of the mount, `/readyz`, the hand-over of the listening
# socket to the next image and the drain (steps T19 and T20).
# =============================================================================

from std.builtin.swap import swap
from std.memory import ArcPointer
from std.os import makedirs
from std.sys.info import CompilationTarget
from std.time import sleep

from async_rt.reactor.socket_io import TryIoResult
from async_rt.reactor.socket_setup import wait_readable
from async_rt.runtime.named_thread import NamedThread, ThreadBody
from async_rt.runtime.tcp_stream import TcpListener, TcpStream
from async_rt.runtime.wake_primitives import wait_on_address, wake_all_by_address
from async_rt.work_stealing.blocking_pool import (
    BLOCKING_DONE,
    BLOCKING_PENDING,
    BlockingCall,
    BlockingJob,
    BlockingPool,
)
from async_rt.work_stealing.runtime import WorkStealingConfig, WorkStealingJoinHandle, WorkStealingRuntime
from async_rt.work_stealing.shared_reactor import IO_READY, IO_WOULD_BLOCK, IO_YIELD, IoAttempt, Registration
from async_rt.work_stealing.step_io import StepIo
from async_rt.work_stealing.task_cell import OUTCOME_DONE, StealableTask, TaskStep
from atomic_alias import AtomicI32
from clock import Clock, MonotonicClock
from nfs3_server import ConnectionEnd, NfsConfig, NfsServer, RecordReader
from sync import SpinMutex
from tierstore_trees import PackSpans, Speaker, Ticks

from .nfs_fs import NodeNfs, fill
from .nfs_mount import Mounter, Runner, mounted_from, one_line, record_mount
from .nfs_settings import NfsSettings

comptime READ_PIECE = 64 * 1024
"""The most bytes a connection reads from its socket at a time."""

comptime POLL_MS = 50
"""The longest the accepting thread waits for the listener, and a job or
the filler for a fill or an ask, before it looks whether it is stopped or
its time passed."""

comptime _POLL_NS = Int64(POLL_MS) * 1_000_000

comptime _EINTR: Int64 = 4

comptime _ECONNABORTED: Int64 = 53 if CompilationTarget.is_macos() else 103

comptime ACCEPT_BACKOFF_MS = 1000
"""The longest the acceptor asks no accept after one failed (the process
out of descriptors, or the system's buffers), unless a connection ends
first."""

comptime BACKLOG: Int32 = 128
"""The connections the kernel holds before the front accepts them."""


@fieldwise_init
struct NfsLanes(Copyable, Movable):
    """The sizes the front's runtime starts with: its workers, the threads
    and the queue of its I/O lane, and the most connections served at once.
    The queue holds a call of every connection (`io_queue >= connections`),
    and all the lane's threads but one may wait for a fill."""

    var workers: Int
    var io_threads: Int
    var io_queue: Int
    var connections: Int


struct NfsShared[P: PackSpans, T: Ticks, C: Clock](Movable):
    """What the acceptor, the connections and their jobs share: the server,
    under `lock`; the clock a READ's wait for its fill is read on, and the
    longest it waits; the words a fill asked and a fill landed move, which
    the filler and the jobs wait on; the jobs that wait for a fill, and the
    most that may; and the word a stop sets."""

    var lock: SpinMutex
    var server: NfsServer[NodeNfs[Self.P, Self.T]]
    var clock: Self.C
    var jukebox_after_ns: UInt64
    var asked: AtomicI32
    var landed: AtomicI32
    var waiters: AtomicI32
    var most_waiters: Int32
    var stopping: AtomicI32

    def __init__(
        out self,
        var server: NfsServer[NodeNfs[Self.P, Self.T]],
        var clock: Self.C,
        jukebox_after_ms: Int,
        io_threads: Int,
    ):
        self.lock = SpinMutex()
        self.server = server^
        self.clock = clock^
        self.jukebox_after_ns = UInt64(jukebox_after_ms) * 1_000_000
        self.asked = AtomicI32(Int32(0))
        self.landed = AtomicI32(Int32(0))
        self.waiters = AtomicI32(Int32(0))
        self.most_waiters = Int32(io_threads - 1)
        self.stopping = AtomicI32(Int32(0))


struct Answered(Movable):
    """What a job gives back: whether the record was a call, and its buffers,
    the reply framed (its record mark first)."""

    var is_call: Bool
    var record: List[UInt8]
    var reply: List[UInt8]

    def __init__(out self, is_call: Bool, var record: List[UInt8], var reply: List[UInt8]):
        self.is_call = is_call
        self.record = record^
        self.reply = reply^


struct NfsJob[P: PackSpans, T: Ticks, C: Clock](BlockingJob):
    """One call answered on the I/O lane."""

    comptime Output = Answered

    var shared: ArcPointer[NfsShared[Self.P, Self.T, Self.C]]
    var record: List[UInt8]
    var reply: List[UInt8]

    def __init__(
        out self, shared: ArcPointer[NfsShared[Self.P, Self.T, Self.C]], var record: List[UInt8], var reply: List[UInt8]
    ):
        self.shared = ArcPointer[NfsShared[Self.P, Self.T, Self.C]](copy=shared)
        self.record = record^
        self.reply = reply^

    def _landed(mut self, ino: UInt64, deadline_ns: UInt64) -> Bool:
        """Waits, holding no lock, until the fill of `ino` lands (True: the
        call is answered again), or until `deadline_ns` passes on the
        front's clock or the front stops (False)."""
        while True:
            var seen = self.shared[].landed.load()
            self.shared[].lock.lock()
            var filling = self.shared[].server.fs.filling(ino)
            self.shared[].lock.unlock()
            if not filling:
                return True
            if self.shared[].stopping.load() != 0 or self.shared[].clock.now_ns() >= deadline_ns:
                return False
            _ = wait_on_address(self.shared[].landed, seen, _POLL_NS)

    def run(mut self) -> Answered:
        var now = self.shared[].clock.now_ns()
        var wait = self.shared[].jukebox_after_ns
        var deadline = UInt64.MAX if wait > UInt64.MAX - now else now + wait
        var is_call: Bool
        var holding = False
        while True:
            self.reply.resize(4, 0)
            self.shared[].lock.lock()
            is_call = self.shared[].server.answer(Span(self.record), self.reply)
            var waiting = self.shared[].server.fs.take_waiting()
            self.shared[].lock.unlock()
            if not waiting:
                break
            # The answer asked for a fill, or found one going on: the filler
            # is woken, and the JUKEBOX made stands unless the fill lands in
            # time.
            _ = self.shared[].asked.fetch_add(Int32(1))
            _ = wake_all_by_address(self.shared[].asked)
            if not holding:
                if self.shared[].waiters.fetch_add(Int32(1)) >= self.shared[].most_waiters:
                    _ = self.shared[].waiters.fetch_sub(Int32(1))
                    break
                holding = True
            if not self._landed(waiting.value(), deadline):
                break
        if holding:
            _ = self.shared[].waiters.fetch_sub(Int32(1))
        var length = UInt32(len(self.reply) - 4) | 0x8000_0000
        for i in range(4):
            self.reply[i] = UInt8((length >> UInt32(24 - 8 * i)) & 0xFF)
        var record = List[UInt8]()
        var reply = List[UInt8]()
        swap(record, self.record)
        swap(reply, self.reply)
        return Answered(is_call, record^, reply^)


struct NfsConnection[P: PackSpans, T: Ticks, C: Clock](StealableTask):
    """One connection, served as a task (the module header)."""

    comptime Output = ConnectionEnd

    var _registration: Registration
    var _stream: TcpStream
    var _pool: BlockingPool[NfsJob[Self.P, Self.T, Self.C]]
    var _shared: ArcPointer[NfsShared[Self.P, Self.T, Self.C]]
    var _reader: RecordReader
    var _piece: List[UInt8]
    var _piece_at: Int
    var _piece_len: Int
    var _call: Optional[BlockingCall[NfsJob[Self.P, Self.T, Self.C]]]
    var _record: List[UInt8]
    var _reply: List[UInt8]
    var _sent: Int

    def __init__(
        out self,
        var stream: TcpStream,
        var registration: Registration,
        var pool: BlockingPool[NfsJob[Self.P, Self.T, Self.C]],
        shared: ArcPointer[NfsShared[Self.P, Self.T, Self.C]],
        max_call_bytes: Int,
    ):
        self._registration = registration^
        self._stream = stream^
        self._pool = pool^
        self._shared = ArcPointer[NfsShared[Self.P, Self.T, Self.C]](copy=shared)
        self._reader = RecordReader(max_call_bytes)
        self._piece = List[UInt8](length=READ_PIECE, fill=UInt8(0))
        self._piece_at = 0
        self._piece_len = 0
        self._call = None
        self._record = List[UInt8]()
        self._reply = List[UInt8]()
        self._sent = 0

    def __deinit__(deinit self):
        # The registration is dropped before the socket closes, so the
        # reactor never sees a descriptor number that is reused.
        _ = self._registration^
        _ = self._stream^

    def _not_ready(
        mut self, mut io: StepIo, attempt: IoAttempt, writing: Bool
    ) -> Optional[TaskStep[ConnectionEnd]]:
        """The step for a read or write of the socket that did not go: parked
        until the socket is ready (none when it became ready meanwhile, to
        try again), yielded at the runtime's turn, or failed."""
        var kind = attempt.kind()
        if kind == IO_WOULD_BLOCK:
            var parked = self._registration.park_write(io, attempt) if writing else self._registration.park_read(io, attempt)
            if parked:
                return TaskStep[ConnectionEnd].parked()
            return None
        if kind == IO_YIELD:
            return TaskStep[ConnectionEnd].yielded()
        return TaskStep[ConnectionEnd].error(String("the connection's socket: errno ", attempt.errno()))

    def _write(mut self, mut io: StepIo) -> Optional[TaskStep[ConnectionEnd]]:
        """Writes what is left of the reply; a step to return, or none once
        it is all written."""
        while self._sent < len(self._reply):
            var attempt = self._registration.try_write(io, Span(self._reply)[self._sent :])
            if attempt.kind() == IO_READY:
                self._sent += attempt.bytes()
                continue
            var step = self._not_ready(io, attempt, True)
            if step:
                return step^
        self._reply.resize(0, 0)
        self._sent = 0
        return None

    def step(mut self, mut io: StepIo) -> TaskStep[ConnectionEnd]:
        while True:
            if self._sent < len(self._reply):
                var wrote = self._write(io)
                if wrote:
                    return wrote.take()
                continue
            if self._call:
                var poll = self._call.value().poll(io)
                if poll.kind() == BLOCKING_PENDING:
                    return TaskStep[ConnectionEnd].parked()
                if poll.kind() != BLOCKING_DONE:
                    return TaskStep[ConnectionEnd].yielded()
                var answered = poll.take_value()
                self._call = None
                swap(self._record, answered.record)
                swap(self._reply, answered.reply)
                self._sent = 0
                if not answered.is_call:
                    return TaskStep[ConnectionEnd].done(ConnectionEnd.NOT_A_CALL)
                self._reader.next()
                continue
            if self._reader.ready():
                self._record.resize(0, 0)
                self._record.extend(self._reader.record())
                var record = List[UInt8]()
                var reply = List[UInt8]()
                swap(record, self._record)
                swap(reply, self._reply)
                try:
                    self._call = self._pool.spawn_blocking(io, NfsJob[Self.P, Self.T, Self.C](self._shared, record^, reply^))
                except e:
                    # Not for a full lane: its queue holds a call of every
                    # connection (the module header), and the registrations
                    # one entry for each (`NfsAcceptor`).
                    return TaskStep[ConnectionEnd].error(String("the I/O lane: ", e))
                continue
            if self._piece_at < self._piece_len:
                try:
                    self._piece_at += self._reader.push(Span(self._piece)[self._piece_at : self._piece_len])
                except:
                    return TaskStep[ConnectionEnd].done(ConnectionEnd.RECORD_TOO_LARGE)
                continue
            var attempt = self._registration.try_read(io, Span(self._piece))
            if attempt.kind() != IO_READY:
                var step = self._not_ready(io, attempt, False)
                if step:
                    return step.take()
                continue
            if attempt.bytes() == 0:
                if self._reader.started():
                    return TaskStep[ConnectionEnd].done(ConnectionEnd.CUT_MID_RECORD)
                return TaskStep[ConnectionEnd].done(ConnectionEnd.PEER_CLOSED)
            self._piece_at = 0
            self._piece_len = attempt.bytes()


struct _Filler[P: PackSpans, T: Ticks, C: Clock](ThreadBody):
    """The thread of the fills (the module header): takes the fill asked
    first, runs it with no lock held, and hands back what it gave, until the
    front stops. A fill that runs when the front stops runs to its end."""

    var shared: ArcPointer[NfsShared[Self.P, Self.T, Self.C]]

    def __init__(out self, shared: ArcPointer[NfsShared[Self.P, Self.T, Self.C]]):
        self.shared = ArcPointer[NfsShared[Self.P, Self.T, Self.C]](copy=shared)

    def run(mut self) raises:
        while self.shared[].stopping.load() == 0:
            var seen = self.shared[].asked.load()
            self.shared[].lock.lock()
            var ask = self.shared[].server.fs.next_fill()
            self.shared[].lock.unlock()
            if not ask:
                _ = wait_on_address(self.shared[].asked, seen, _POLL_NS)
                continue
            # The core's cache is asked by this thread alone: `serve_on` made
            # the file system defer its fills, so no READ asks it, and nothing
            # else of the core touches it (nfs_fs.mojo, "The fills"). No lock
            # is held while it fills.
            var filled = fill(self.shared[].server.fs.core().spans(), ask.value().span)
            self.shared[].lock.lock()
            self.shared[].server.fs.landed(ask.value(), filled)
            self.shared[].lock.unlock()
            _ = self.shared[].landed.fetch_add(Int32(1))
            _ = wake_all_by_address(self.shared[].landed)


@fieldwise_init
struct NfsCounts(Copyable, Movable):
    """What a front did: the connections it served, those it had no room
    for, those that ended otherwise than with the client's close, and the
    accepts that failed."""

    var served: Int
    var refused: Int
    var ended_otherwise: Int
    var accept_failed: Int


trait NfsListener(Deinitable, Movable):
    """The listening socket the front accepts its connections from."""

    def fd(self) -> Int32:
        """The socket's descriptor, which is readable while a connection
        waits."""
        ...

    def port(self) raises -> UInt16:
        """The port it listens on."""
        ...

    def try_accept(mut self) -> TryIoResult:
        """Accepts a connection that waits, without blocking: its descriptor,
        none waiting, or the errno of the failure."""
        ...


struct TcpNfsListener(NfsListener):
    """A TCP socket the front bound."""

    var _listener: TcpListener

    def __init__(out self, var listener: TcpListener):
        self._listener = listener^

    def fd(self) -> Int32:
        return self._listener.fd()

    def port(self) raises -> UInt16:
        return self._listener.local_port()

    def try_accept(mut self) -> TryIoResult:
        return self._listener.try_accept()


struct NfsAcceptor[P: PackSpans, T: Ticks, S: Speaker, C: Clock, L: NfsListener](Movable):
    """The accepting side of a front: the runtime, the listener and the
    connections (the module header). The front's thread `turn`s it until the
    front stops; a test turns it by hand."""

    var runtime: WorkStealingRuntime[NfsConnection[Self.P, Self.T, Self.C], NfsJob[Self.P, Self.T, Self.C]]
    var listener: Self.L
    var shared: ArcPointer[NfsShared[Self.P, Self.T, Self.C]]
    var speaker: Self.S
    var max_call_bytes: Int
    var handles: List[WorkStealingJoinHandle[NfsConnection[Self.P, Self.T, Self.C]]]
    var counts: NfsCounts
    var failing: Bool
    """Whether the last accept failed: the failures in a row are said once."""
    var held_until: Optional[UInt64]
    """Until when, on the front's clock, no accept is asked, unless a
    connection ends first."""

    def __init__(
        out self,
        var listener: Self.L,
        var fs: NodeNfs[Self.P, Self.T],
        lanes: NfsLanes,
        jukebox_after_ms: Int,
        var clock: Self.C,
        var speaker: Self.S,
    ) raises:
        """Serves `fs` on `listener` with a runtime of `lanes`; a READ waits
        at most `jukebox_after_ms` on `clock` for its fill. Raises `NfsLanes:
        an I/O queue of <q> holds fewer calls than the <c> connections` for
        lanes whose queue cannot hold a call of every connection, and for
        lanes the runtime refuses."""
        if lanes.io_queue < lanes.connections:
            raise Error(
                String(
                    "NfsLanes: an I/O queue of ",
                    lanes.io_queue,
                    " holds fewer calls than the ",
                    lanes.connections,
                    " connections",
                )
            )
        var config = NfsConfig(port=listener.port())
        self.max_call_bytes = config.max_call_bytes
        self.shared = ArcPointer(
            NfsShared[Self.P, Self.T, Self.C](NfsServer(fs^, config^), clock^, jukebox_after_ms, lanes.io_threads)
        )
        self.runtime = WorkStealingRuntime[NfsConnection[Self.P, Self.T, Self.C], NfsJob[Self.P, Self.T, Self.C]](
            WorkStealingConfig(
                blocking_queue=lanes.io_queue,
                blocking_threads=lanes.io_threads,
                # Each connection holds the registration of its socket and,
                # while its one call is on the I/O lane, the completion entry
                # of that call; the front makes no timer.
                max_registrations=2 * lanes.connections,
                max_tasks=lanes.connections,
                worker_threads=Optional[Int](lanes.workers),
            )
        )
        self.listener = listener^
        self.speaker = speaker^
        self.handles = List[WorkStealingJoinHandle[NfsConnection[Self.P, Self.T, Self.C]]]()
        self.counts = NfsCounts(0, 0, 0, 0)
        self.failing = False
        self.held_until = None

    def port(self) raises -> UInt16:
        """The port the front serves on."""
        return self.listener.port()

    def _ended(mut self, var handle: WorkStealingJoinHandle[NfsConnection[Self.P, Self.T, Self.C]]):
        var outcome = handle^.join()
        self.counts.served += 1
        if outcome.kind() != OUTCOME_DONE or not (outcome.take_value() == ConnectionEnd.PEER_CLOSED):
            self.counts.ended_otherwise += 1

    def _reap(mut self) -> Int:
        """Joins the connections that have ended; how many."""
        var ended = 0
        var i = 0
        while i < len(self.handles):
            if self.handles[i].is_finished():
                self._ended(self.handles.pop(i))
                ended += 1
            else:
                i += 1
        return ended

    def _accept(mut self):
        """Accepts a connection that waits, and starts it as a task; one the
        runtime has no room for is closed and counted, and an accept that
        fails is counted and said (the module header)."""
        var got = self.listener.try_accept()
        if got.is_error():
            self.counts.accept_failed += 1
            var errno = got.value()
            if errno == _EINTR or errno == _ECONNABORTED:
                return
            if not self.failing:
                self.speaker.print_err(
                    String(
                        "tierstore fs: an NFS accept failed (errno ",
                        errno,
                        "): no connection is accepted until one ends or ",
                        ACCEPT_BACKOFF_MS,
                        " ms pass",
                    )
                )
            self.failing = True
            self.held_until = self.shared[].clock.now_ns() + UInt64(ACCEPT_BACKOFF_MS) * 1_000_000
            return
        if got.is_ready():
            self.failing = False
            var stream = TcpStream(Int32(Int(got.value())))
            try:
                var reactor = self.runtime.reactor()
                var registration = reactor.register(stream.fd())
                var task = NfsConnection[Self.P, Self.T, Self.C](
                    stream^, registration^, self.runtime.blocking_pool(), self.shared, self.max_call_bytes
                )
                self.handles.append(self.runtime.spawn(task^))
            except:
                self.counts.refused += 1

    def turn(mut self) raises:
        """One turn: joins the connections that ended, then waits at most
        `POLL_MS` for a connection and accepts it; after a failed accept,
        only waits `POLL_MS` until a connection ends or the backoff passes."""
        var ended = self._reap()
        var lifted = False
        if self.held_until:
            if ended == 0 and self.shared[].clock.now_ns() < self.held_until.value():
                sleep(Float64(POLL_MS) / 1000.0)
                return
            self.held_until = None
            lifted = True
        if wait_readable(self.listener.fd(), Int32(-1), POLL_MS):
            self._accept()
        elif lifted:
            # No connection waits any more: a failure after this is said.
            self.failing = False

    def finish(mut self) -> NfsCounts:
        """Ends every connection and the runtime; what the front did."""
        for i in range(len(self.handles)):
            self.handles[i].cancel()
        while len(self.handles) > 0:
            self._ended(self.handles.pop())
        self.runtime.signal_shutdown_all()
        return self.counts.copy()


struct _AcceptThread[P: PackSpans, T: Ticks, S: Speaker, C: Clock, L: NfsListener](ThreadBody):
    """The accepting thread: turns the acceptor until the front stops."""

    var acceptor: NfsAcceptor[Self.P, Self.T, Self.S, Self.C, Self.L]
    var counts: NfsCounts

    def __init__(out self, var acceptor: NfsAcceptor[Self.P, Self.T, Self.S, Self.C, Self.L]):
        self.acceptor = acceptor^
        self.counts = NfsCounts(0, 0, 0, 0)

    def run(mut self) raises:
        while self.acceptor.shared[].stopping.load() == 0:
            self.acceptor.turn()
        self.counts = self.acceptor.finish()


def _number(text: String, most: Int) -> Optional[Int]:
    """`text` as a number from 0 to `most`, written in decimal digits."""
    var bytes = text.as_bytes()
    if len(bytes) == 0 or len(bytes) > 5:
        return None
    var value = 0
    for b in bytes:
        if b < 48 or b > 57:
            return None
        value = value * 10 + Int(b - 48)
    if value > most:
        return None
    return value


def _listen_address(listen: String) raises -> Tuple[UInt32, UInt16]:
    """The IPv4 address, in network byte order, and the port of `listen`,
    `a.b.c.d:port`. Raises `fs.nfs.listen <listen>: not an IPv4 address and
    a port` for anything else."""
    var refused = Error(String("fs.nfs.listen ", listen, ": not an IPv4 address and a port"))
    var colon = listen.rfind(":").or_else(-1)
    var parts = String(listen[byte = 0 : max(colon, 0)]).split(".")
    var port = _number(String(listen[byte = colon + 1 :]), 65535)
    if colon < 0 or len(parts) != 4 or not port:
        raise refused^
    var be = UInt32(0)
    for i in range(4):
        var octet = _number(String(parts[i]), 255)
        if not octet:
            raise refused^
        be |= UInt32(octet.value()) << UInt32(8 * i)
    return (be, UInt16(port.value()))


struct NfsFront[P: PackSpans, T: Ticks, S: Speaker, C: Clock = MonotonicClock, L: NfsListener = TcpNfsListener](
    Movable
):
    """The NFS front, served (the module header)."""

    var _thread: NamedThread[_AcceptThread[Self.P, Self.T, Self.S, Self.C, Self.L]]
    var _filler: NamedThread[_Filler[Self.P, Self.T, Self.C]]
    var _shared: ArcPointer[NfsShared[Self.P, Self.T, Self.C]]
    var _host: String
    var _port: UInt16

    def __init__(
        out self,
        var thread: NamedThread[_AcceptThread[Self.P, Self.T, Self.S, Self.C, Self.L]],
        var filler: NamedThread[_Filler[Self.P, Self.T, Self.C]],
        shared: ArcPointer[NfsShared[Self.P, Self.T, Self.C]],
        var host: String,
        port: UInt16,
    ):
        self._thread = thread^
        self._filler = filler^
        self._shared = ArcPointer[NfsShared[Self.P, Self.T, Self.C]](copy=shared)
        self._host = host^
        self._port = port

    @staticmethod
    def serve(
        listen: String,
        var fs: NodeNfs[Self.P, Self.T],
        lanes: NfsLanes,
        jukebox_after_ms: Int,
        var clock: Self.C,
        var speaker: Self.S,
    ) raises -> NfsFront[Self.P, Self.T, Self.S, Self.C, TcpNfsListener]:
        """Binds `listen` (port 0 for one the system picks) and serves `fs`
        on it (`serve_on`). Raises `fs.nfs.listen <address>: <why>` for an
        address that cannot be bound."""
        var address = _listen_address(listen)
        var listener: TcpListener
        try:
            listener = TcpListener.bind(address[0], address[1], BACKLOG)
        except e:
            raise Error(String("fs.nfs.listen ", listen, ": ", e))
        var host = String(listen[byte=0 : listen.rfind(":").or_else(-1)])
        return NfsFront[Self.P, Self.T, Self.S, Self.C, TcpNfsListener].serve_on(
            TcpNfsListener(listener^), host^, fs^, lanes, jukebox_after_ms, clock^, speaker^
        )

    @staticmethod
    def serve_on(
        var listener: Self.L,
        var host: String,
        var fs: NodeNfs[Self.P, Self.T],
        lanes: NfsLanes,
        jukebox_after_ms: Int,
        var clock: Self.C,
        var speaker: Self.S,
    ) raises -> NfsFront[Self.P, Self.T, Self.S, Self.C, Self.L]:
        """Serves `fs` on `listener`, the address `host`, with a runtime of
        `lanes`; a READ waits at most `jukebox_after_ms` on `clock` for its
        fill, and `speaker` says what the front cannot do. Raises what
        `NfsAcceptor` raises."""
        fs.defer_fills()
        var acceptor = NfsAcceptor[Self.P, Self.T, Self.S, Self.C, Self.L](
            listener^, fs^, lanes, jukebox_after_ms, clock^, speaker^
        )
        var port = acceptor.port()
        var shared = ArcPointer[NfsShared[Self.P, Self.T, Self.C]](copy=acceptor.shared)
        var filler = NamedThread(String("tsfs-nfs-fill"), _Filler[Self.P, Self.T, Self.C](shared))
        var thread = NamedThread(
            String("tsfs-nfs-accept"), _AcceptThread[Self.P, Self.T, Self.S, Self.C, Self.L](acceptor^)
        )
        return NfsFront[Self.P, Self.T, Self.S, Self.C, Self.L](thread^, filler^, shared, host^, port)

    def host(self) -> String:
        """The address the front serves on."""
        return self._host.copy()

    def port(self) -> UInt16:
        """The port the front serves on."""
        return self._port

    def waiting_reads(self) -> Int:
        """How many READs wait for their fill now."""
        return Int(self._shared[].waiters.load())

    def address(self) -> String:
        """`host:port`."""
        return String(self._host, ":", self._port)

    def stop(deinit self) raises -> NfsCounts:
        """Stops accepting, ends every connection (a call already on the I/O
        lane runs to its end, a READ that waits for its fill stops waiting;
        their replies are not sent), waits for the runtime to end and for the
        fill that runs; what the front did."""
        self._shared[].stopping.store(Int32(1))
        _ = wake_all_by_address(self._shared[].asked)
        var counts = self._thread.join().counts.copy()
        _ = self._filler.join()
        return counts^


struct NfsServing[P: PackSpans, T: Ticks, R: Runner, S: Speaker](Movable):
    """The NFS front, served, and the mount of its export (the module
    header)."""

    var _front: NfsFront[Self.P, Self.T, Self.S]
    var _mounter: Mounter[Self.R, Self.S]
    var _mount: Bool
    var _owns: Bool
    var _problem: Optional[String]

    def __init__(
        out self,
        var front: NfsFront[Self.P, Self.T, Self.S],
        var mounter: Mounter[Self.R, Self.S],
        mount: Bool,
        owns: Bool,
        var problem: Optional[String],
    ):
        self._front = front^
        self._mounter = mounter^
        self._mount = mount
        self._owns = owns
        self._problem = problem^

    def front(ref self) -> ref [self._front] NfsFront[Self.P, Self.T, Self.S]:
        """The front."""
        return self._front

    def problem(self) -> Optional[String]:
        """Why the export is not mounted, where it should be and is not."""
        return self._problem.copy()

    def stop(deinit self) raises -> NfsCounts:
        """Unmounts the mount this front made or kept, while it still
        serves, then stops serving; what the front did."""
        if self._mount and self._owns:
            self._mounter.speaker.print_err(
                String("tierstore fs: unmounting ", self._mounter.mountpoint, " before the serving ends")
            )
            self._mounter.unmount_or_retry()
        return self._front^.stop()


def _mount_at[P: PackSpans, T: Ticks, R: Runner, S: Speaker](
    settings: NfsSettings, front: NfsFront[P, T, S], mut mounter: Mounter[R, S]
) raises -> Bool:
    """Mounts the export of `front` at the mount point; False where a mount
    made from this address was there already and is kept."""
    var address = front.address()
    if mounter.is_mounted():
        var was = mounted_from(settings.runtime_dir)
        if not was or was.value() == address:
            return False
        mounter.speaker.print_err(
            String(
                "tierstore fs: ",
                settings.mountpoint,
                " is mounted from ",
                was.value(),
                ", and this instance serves on ",
                address,
                ": unmounting it",
            )
        )
        mounter.unmount()
    try:
        makedirs(settings.mountpoint, exist_ok=True)
    except e:
        raise Error(String("fs.mountpoint ", settings.mountpoint, ": ", e))
    mounter.mount(front.host(), front.port())
    return True


def start_nfs[P: PackSpans, T: Ticks, R: Runner, S: Speaker](
    settings: NfsSettings, var fs: NodeNfs[P, T], var mounter: Mounter[R, S], lanes: NfsLanes
) raises -> NfsServing[P, T, R, S]:
    """Serves `fs` on `settings.listen` and mounts its export (the module
    header)."""
    if settings.mount:
        _ = mounter.user_id()
    var front = NfsFront[P, T, S].serve(
        settings.listen, fs^, lanes, settings.jukebox_after_ms, MonotonicClock(), mounter.speaker.copy()
    )
    mounter.speaker.print_err(String("tierstore fs: serving NFS on ", front.address()))
    if not settings.mount:
        return NfsServing[P, T, R, S](front^, mounter^, False, False, None)
    var made: Bool
    try:
        made = _mount_at(settings, front, mounter)
    except e:
        var problem = String("not mounted: ", settings.mountpoint, " (", one_line(String(e)), ")")
        mounter.speaker.print_err(
            String("tierstore fs: ", settings.mountpoint, " is not mounted (", one_line(String(e)), "): the node serves without it")
        )
        return NfsServing[P, T, R, S](front^, mounter^, True, False, problem^)
    if made:
        try:
            record_mount(settings.runtime_dir, front.address())
        except e:
            mounter.unmount_or_retry()
            _ = front^.stop()
            raise e^
        mounter.speaker.print_err(String("tierstore fs: mounted at ", settings.mountpoint))
    else:
        mounter.speaker.print_err(
            String("tierstore fs: ", settings.mountpoint, " is mounted already: the clients' mount goes on")
        )
    return NfsServing[P, T, R, S](front^, mounter^, True, True, None)
