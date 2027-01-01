# =============================================================================
# testing.mojo: what the tests of this package share.
#
# - `node_file` writes a cache node's file, with its key files, in a folder of
#   its own under TEST_TMPDIR (the folder the test runner makes for each run: a
#   mode marker of the runner, not configuration; nothing outside the tests
#   and the README examples calls it), and `node_host` is this process as the
#   host of that file.
# - `HeldJob` is a job of the I/O lane that waits on a `Board` until the test
#   lets it go, and records the thread it ran on; `RequestTask` is a request:
#   a task that holds an `Admitted` and runs one `HeldJob` on the lane.
# - `connects` says whether a client's connect to a loopback port is taken.
#
# No helper reads a clock or sleeps: a wait is on a board word, or a read of a
# counter again after a `cpu_pause`, and a lost wake shows as a hang that the
# build's time limit stops.
# =============================================================================

from std.collections import Optional
from std.memory import ArcPointer
from std.os import getenv, makedirs, stat
from std.sys.info import CompilationTarget

from async_rt.ops.waker_sink import NoopSink
from async_rt.runtime.blocking_runtime import BlockingRuntime
from async_rt.runtime.named_thread import _thread_self
from async_rt.runtime.tcp_stream import TcpStream
from async_rt.runtime.wake_primitives import cpu_pause, wait_on_address, wake_all_by_address
from async_rt.work_stealing.blocking_pool import BLOCKING_DONE, BlockingCall, BlockingJob
from async_rt.work_stealing.step_io import StepIo
from async_rt.work_stealing.task_cell import StealableTask, TaskStep
from atomic_alias import AtomicI32
from libc.at_calls import at_cwd, fchmodat
from sync import SpinMutex
from tierstore_config import HostFacts

from .drain import Admitted
from .io_lane import IoLane
from .listeners import _host_text, _ipv4, _ipv6
from .service import ServiceHost

comptime GIB: UInt64 = 1 << 30


def scratch(name: String) raises -> String:
    """A folder for one test under $TEST_TMPDIR."""
    var tmp = getenv("TEST_TMPDIR", "")
    if tmp.byte_length() == 0:
        raise Error("TEST_TMPDIR is unset; run under the test runner")
    var dir = String(tmp, "/", name)
    makedirs(String(dir, "/cache"), exist_ok=True)
    return dir^


def _write(path: String, text: String) raises:
    with open(path, "w") as f:
        f.write(text)


def node_file(
    name: String, server: String = "", addresses: String = '["127.0.0.1:0"]', cache: String = ""
) raises -> String:
    """The file of a cache node in the folder `name`: an S3 front on
    `addresses`, `server` added to `[server]` and `cache` to `[local_cache]`,
    and its key files (mode 0600). Answers the file's path."""
    var dir = scratch(name)
    var keys = List[String]()
    keys.append("access")
    keys.append("upstream")
    for key in keys:
        var path = String(dir, "/", key, ".key")
        _write(path, String("AKIDFIXTURE\nfixture-secret-of-", key, "\n"))
        fchmodat(at_cwd(), path, 0o600)
    var file = String(dir, "/node.toml")
    _write(
        file,
        String(
            '[[interface]]\ntype = "s3"\nparams = { addresses = ', addresses, " }\n\n",
            "[server]\n",
            'proxy_id = "tierstore-node-1"\n',
            'bucket = "build-cas"\n',
            'access_key_file = "', dir, '/access.key"\n',
            server,
            "\n[local_cache]\n",
            'path = "', dir, '/cache"\n',
            'budget = "1GiB"\n',
            cache,
            "\n[cold_store]\n",
            'kind = "s3"\n',
            'bucket = "build-cas"\n',
            'endpoint = "http://127.0.0.1:8333"\n',
            'credentials_file = "', dir, '/upstream.key"\n',
            "\n[[policy]]\n",
            'prefix = ""\n',
            "cache = true\n",
        ),
    )
    return file^


def node_host(file: String, cpus: Int = 2, memory_bytes: UInt64 = 64 * GIB) raises -> ServiceHost:
    """This process as the host of `file`: the owner of the files the test
    wrote, with `cpus` CPUs and `memory_bytes` of memory."""
    return ServiceHost(HostFacts(euid=UInt32(Int(stat(file).st_uid)), memory_bytes=memory_bytes), cpus)


def port_of(address: String) raises -> UInt16:
    """The port of `address`, as `127.0.0.1:41234`."""
    return UInt16(Int(address[byte = address.rfind(":").or_else(-1) + 1 :]))


def connects(port: UInt16) -> Bool:
    """Whether a connect to `127.0.0.1:port` is taken by a listening socket
    (it need not be accepted): false when the kernel refuses it."""
    try:
        var rt = BlockingRuntime[NoopSink].new(NoopSink(_placeholder=UInt8(0)))
        ref reactor = rt.reactor()
        var stream = TcpStream.connect_loopback[NoopSink](reactor, port)
        _ = stream^
        _ = rt^
        return True
    except:
        return False


def skipped_off_linux(test: String) -> Bool:
    """True, with the reason on standard output, where the test `test` is not
    run: it binds 127.0.0.2, which only Linux routes to loopback without
    configuration (macOS has 127.0.0.1 alone until an alias is added)."""
    if CompilationTarget.is_macos():
        print(String(test, ": skipped: it binds 127.0.0.2, which macOS does not route to loopback"))
        return True
    return False


def connects_to(address: String) -> Bool:
    """Whether a connect to `address` (as `Listeners.addresses` writes it) is
    taken by a listening socket; a wildcard is dialed by way of loopback, as
    a client on this host reaches it. False when the kernel refuses it."""
    try:
        var port = port_of(address)
        var host = _host_text(address)
        var rt = BlockingRuntime[NoopSink].new(NoopSink(_placeholder=UInt8(0)))
        ref reactor = rt.reactor()
        var v6 = _ipv6(host)
        if v6:
            var bytes = v6.value()
            var wildcard = True
            for i in range(16):
                if bytes[i] != 0:
                    wildcard = False
            if wildcard:
                bytes[15] = 1
            var stream = TcpStream.connect_v6[NoopSink](reactor, bytes, port)
            _ = stream^
        else:
            var v4 = _ipv4(host)
            if not v4 or host == "0.0.0.0":
                v4 = _ipv4("127.0.0.1")
            var stream = TcpStream.connect[NoopSink](reactor, v4.value(), port)
            _ = stream^
        _ = rt^
        return True
    except:
        return False


struct _BoardCell(Movable):
    var lock: SpinMutex
    var entered: AtomicI32
    var released: AtomicI32
    var ran: AtomicI32
    var threads: List[UInt64]

    def __init__(out self):
        self.lock = SpinMutex()
        self.entered = AtomicI32(Int32(0))
        self.released = AtomicI32(Int32(0))
        self.ran = AtomicI32(Int32(0))
        self.threads = List[UInt64]()


struct Board(Copyable, Movable):
    """What a test and its held jobs share; its copies share it."""

    var _cell: ArcPointer[_BoardCell]

    def __init__(out self):
        self._cell = ArcPointer[_BoardCell](_BoardCell())

    def entered(self) -> Int:
        """The jobs that began to run."""
        return Int(self._cell[].entered.load())

    def ran(self) -> Int:
        """The jobs that ran to their end."""
        return Int(self._cell[].ran.load())

    def threads(self) -> List[UInt64]:
        """Each thread a job ran on, once."""
        self._cell[].lock.lock()
        var out = self._cell[].threads.copy()
        self._cell[].lock.unlock()
        return out^

    def wait_entered(self, count: Int):
        """Waits until `count` jobs have begun to run."""
        while True:
            var seen = self._cell[].entered.load()
            if Int(seen) >= count:
                return
            _ = wait_on_address(self._cell[].entered, expected=seen)

    def release(self):
        """Lets every held job, and every later one, run to its end."""
        self._cell[].released.store(Int32(1))
        _ = wake_all_by_address(self._cell[].released)

    def _enter(self):
        var me = _thread_self()
        self._cell[].lock.lock()
        if me not in self._cell[].threads:
            self._cell[].threads.append(me)
        self._cell[].lock.unlock()
        _ = self._cell[].entered.fetch_add(Int32(1))
        _ = wake_all_by_address(self._cell[].entered)
        while self._cell[].released.load() == Int32(0):
            _ = wait_on_address(self._cell[].released, expected=Int32(0))
        _ = self._cell[].ran.fetch_add(Int32(1))


struct HeldJob(BlockingJob):
    """A job that records its thread and waits until its board lets it go,
    then gives its value."""

    comptime Output = Int

    var board: Board
    var value: Int

    def __init__(out self, board: Board, value: Int):
        self.board = board.copy()
        self.value = value

    def run(mut self) -> Int:
        self.board._enter()
        return self.value


struct RequestTask(StealableTask):
    """A request: it holds its `Admitted` while one `HeldJob` runs on the I/O
    lane, and ends with the job's value; a lane that is busy ends it with an
    error."""

    comptime Output = Int

    var request: Optional[Admitted]
    var lane: IoLane[HeldJob]
    var job: Optional[HeldJob]
    var call: Optional[BlockingCall[HeldJob]]

    def __init__(out self, var request: Admitted, lane: IoLane[HeldJob], var job: HeldJob):
        self.request = request^
        self.lane = lane.clone()
        self.job = job^
        self.call = None

    def step(mut self, mut io: StepIo) -> TaskStep[Int]:
        if not self.call:
            try:
                var submitted = self.lane.submit(io, self.job.take())
                self.call = submitted.take_call()
            except e:
                self.request = None
                return TaskStep[Int].error(String(e))
        var got = self.call.value().poll(io)
        if got.kind() == BLOCKING_DONE:
            self.request = None
            return TaskStep[Int].done(got.take_value())
        # Pending: the result wakes the task. (A step that polls once never
        # spends the budget that would answer yield.)
        return TaskStep[Int].parked()


def await_result(mut call: BlockingCall[HeldJob]) -> Int:
    """Polls `call` from the test's thread until its result is there."""
    while True:
        var io = StepIo()
        var got = call.poll(io)
        if got.kind() == BLOCKING_DONE:
            return got.take_value()
        cpu_pause()
