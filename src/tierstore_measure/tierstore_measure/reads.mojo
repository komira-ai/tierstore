# =============================================================================
# reads.mojo: one arm of the shared-host measurement (docs/design/
# mojo-tierstore.md, section 3.5): tierstore started on the arm's CPUs, the
# jobs' cores kept busy, and the latency of every read through the mount and
# through the S3 front.
#
# tierstore is the Mojo node of this repository on a build action of the
# farm, so two of its ends are the ones its tests use:
#
#   the mount   the farm gives an action no /dev/fuse, so the kernel's end of
#               the mount's connection is tierstore_fs's fake kernel (a
#               datagram socket pair). The adapter, its `--tree-readers`
#               reader threads and the tree core over a store on disk are
#               the node's; the sample tree of tierstore_fs's tests is placed
#               at `files`, and the client reads 4 KiB pages of `big.bin`,
#               keeping `--clients` READs in flight on the one connection as
#               the kernel does for a job's reads.
#   the front   tierstore_service and tierstore_front, on a loopback port the
#               kernel picks, over an upstream in memory holding 64 objects
#               of 4 KiB. Each of `--clients` clients GETs them in turn, a
#               connection each (the front's tests' client), with the
#               requests signed before the timing starts.
#
# tierstore's threads (the service's workers, the front's threads and the
# mount's readers) are started while the starting thread is confined to the
# arm's tierstore CPUs, and inherit that mask; the service is sized for that
# many CPUs. The spinners (load.mojo) and the clients run on the jobs' CPUs.
# With the spinners running, the mount's reads come first, then the front's,
# so neither path's load is in the other's figures. A read's latency is the
# clock's time from just before its request is sent to just after its whole
# answer is read. Every answer is checked, byte for byte for the mount, and a
# wrong one raises; an answer of the mount that does not come within 30 s
# raises too.
# =============================================================================

from std.collections import Dict
from std.memory import ArcPointer
from std.os import makedirs

from async_rt.reactor.socket_setup import wait_readable
from async_rt.runtime.named_thread import NamedThread, ThreadBody
from aws_core import FixedClock
from clock import Clock
from containers.slab import Slab
from fuse import EntryOut, FuseDevice, InitFlags, InitIn, OpenIn, OpenOut, Opcode, OutHeader, ReadIn
from host_probe.cpu_topology import confine_current_thread_to, reset_current_thread_affinity_to_all
from libc.at_calls import at_cwd, fchmodat
from libc.unix_socket import recv_frame
from objectstore import Path, SharedInMemoryConditionalStore
from tierstore_config import RunFlags
from tierstore_front import front_threads, start_front
from tierstore_front.testing import ANSWER_WAIT_MS, KEY_ID, NOW, SECRET, Client, body_of, fixture_build, memory_endpoint, memory_upstreams, status_of
from tierstore_fs.serving import init_config, serve_connection
from tierstore_fs.testing import BIG_LEN, FakeKernel, KernelEnd, Reply, name_body, pattern, reply_of, sample_tree
from tierstore_service import start_service
from tierstore_service.testing import HeldJob, RequestTask, node_host, port_of
from tierstore_trees import ROOT
from tierstore_trees.fs_testing import FIXTURE_NOW, FsCore, at_paths, core_in, place, store_over

from .flags import MeasureFlags
from .load import Load
from .plan import ArmPlan
from .report import ArmRun, cpu_ranges

comptime READ_BYTES = 4096
"""The bytes of every read: one page of `big.bin`, one whole object."""
comptime OBJECTS = 64
"""The objects the upstream holds."""
comptime _PAGES = 73
"""The pages of `big.bin` the reads start at, from 0 to 72: the last ends at
299008, inside its 300000 bytes."""

comptime _WHO = "shared-host: "


def tree_offset(i: Int) -> Int:
    """Where the `i`th read of `big.bin` starts: a page, stepping through the
    `_PAGES` pages out of order."""
    return ((i * 7919) % _PAGES) * READ_BYTES


def object_key(i: Int) -> String:
    """The key of the `i`th object (0 to `OBJECTS` - 1)."""
    return String("t26/object-", i)


def object_bytes(i: Int) -> List[UInt8]:
    """The bytes of the `i`th object: `READ_BYTES` letters, byte j being
    `a` + (i + j) % 26."""
    var out = List[UInt8](capacity=READ_BYTES)
    for j in range(READ_BYTES):
        out.append(UInt8(97 + (i + j) % 26))
    return out^


def require(done: Bool, what: String) raises:
    """Raises `what` unless `done`."""
    if not done:
        raise Error(String(_WHO, what))


def confine(cpus: List[Int], who: String) raises:
    """Confines the calling thread to `cpus`; raises, naming `who`, when the
    kernel does not."""
    require(confine_current_thread_to(cpus), String(who, " could not be confined to the CPUs ", cpu_ranges(cpus)))


def _write(path: String, text: String) raises:
    with open(path, "w") as f:
        f.write(text)


def write_node_file(dir: String) raises -> String:
    """The file of a cache node in `dir`: an S3 front on 127.0.0.1 at a port
    the kernel picks, writing through, with its key files (mode 0600), the
    access key the front's tests' client signs with. Answers its path."""
    makedirs(String(dir, "/cache"), exist_ok=True)
    var access = String(dir, "/access.key")
    _write(access, String(KEY_ID, "\n", SECRET, "\n"))
    fchmodat(at_cwd(), access, 0o600)
    var upstream = String(dir, "/upstream.key")
    _write(upstream, String(KEY_ID, "\nfixture-secret-of-upstream\n"))
    fchmodat(at_cwd(), upstream, 0o600)
    var file = String(dir, "/node.toml")
    _write(
        file,
        String(
            '[[interface]]\ntype = "s3"\nparams = { addresses = ["127.0.0.1:0"] }\n\n',
            "[server]\n",
            'proxy_id = "tierstore-node-1"\n',
            'bucket = "build-cas"\n',
            'access_key_file = "',
            access,
            '"\n',
            "\n[local_cache]\n",
            'path = "',
            dir,
            '/cache"\n',
            'budget = "1GiB"\n',
            "write_through = true\n",
            "\n[cold_store]\n",
            'kind = "s3"\n',
            'bucket = "build-cas"\n',
            'endpoint = "http://127.0.0.1:8333"\n',
            'credentials_file = "',
            upstream,
            '"\n',
            "\n[[policy]]\n",
            'prefix = ""\n',
            "cache = true\n",
        ),
    )
    return file^


def tree_core(dir: String) raises -> FsCore:
    """A tree core over a store in `dir`, with the sample tree placed at
    `files` and the bytes of `big.bin` in its pack cache."""
    var trees = String(dir, "/trees")
    makedirs(trees, exist_ok=True)
    var core = core_in(dir, store_over(trees, FIXTURE_NOW), FIXTURE_NOW)
    _ = place(core, sample_tree(), at_paths("files"))
    core.spans().put("pk", 0, pattern(BIG_LEN, 251))
    return core^


def init_body() -> List[UInt8]:
    """The body of the INIT a kernel of 7.45 sends, offering what the mount
    requires."""
    var offer = init_config().kind.required().union(InitFlags.INIT_EXT)
    return InitIn(major=7, minor=45, flags=offer.low(), flags2=offer.high()).encode()


def await_answer(fd: Int32, what: String) raises:
    """Waits until the kernel's end `fd` has an answer to read; raises,
    naming `what`, when none comes within `ANSWER_WAIT_MS`, as the front's
    client does, so a lost answer ends the run instead of the build's time."""
    require(wait_readable(fd, Int32(-1), ANSWER_WAIT_MS), String("no answer of the mount within ", ANSWER_WAIT_MS, " ms to ", what))


def ask(mut wire: FakeKernel, opcode: UInt32, nodeid: UInt64, body: List[UInt8]) raises -> Reply:
    """The answer to one request, passing over the messages before it (the
    INIT's answer, a notice); raises when it is a refusal."""
    var unique = wire.send(opcode, nodeid, body)
    while True:
        await_answer(wire.kernel.raw(), String("request ", opcode, " on ", nodeid))
        var message = wire.next()
        if OutHeader.decode(Span(message)).unique != unique:
            continue
        var reply = reply_of(message)
        if reply.errno != 0:
            raise Error(String(_WHO, "the mount refused request ", opcode, " on ", nodeid, " with errno ", reply.errno))
        return reply^


@fieldwise_init
struct _Opened(ImplicitlyCopyable, Movable):
    var ino: UInt64
    var fh: UInt64


def _open_big(mut wire: FakeKernel) raises -> _Opened:
    var files = EntryOut.decode(ask(wire, Opcode.LOOKUP.code(), ROOT, name_body("files")).body).nodeid
    var big = EntryOut.decode(ask(wire, Opcode.LOOKUP.code(), files, name_body("big.bin")).body).nodeid
    var fh = OpenOut.decode(ask(wire, Opcode.OPEN.code(), big, OpenIn(flags=0).encode()).body).fh
    return _Opened(big, fh)


def check_page(errno: Int, body: Span[UInt8, _], offset: Int) raises:
    """Raises unless an answer of `errno` and `body` is the page of `big.bin`
    at `offset`: no errno, `READ_BYTES` bytes, byte j being (offset + j) %
    251."""
    if errno != 0:
        raise Error(String(_WHO, "a read of big.bin at ", offset, " was refused with errno ", errno))
    if len(body) != READ_BYTES:
        raise Error(String(_WHO, "a read of big.bin at ", offset, " answered ", len(body), " bytes"))
    for j in range(READ_BYTES):
        if Int(body[j]) != (offset + j) % 251:
            raise Error(String(_WHO, "a read of big.bin at ", offset, " answered a wrong byte at ", offset + j))


def check_object(answer: String, i: Int) raises:
    """Raises unless `answer` is a 200 with the bytes of the `i`th object."""
    var status = status_of(answer)
    if status != "200 OK":
        raise Error(String(_WHO, "a GET of ", object_key(i), " answered ", status))
    var want = object_bytes(i)
    if body_of(answer) != String(unsafe_from_utf8=Span(want)):
        raise Error(String(_WHO, "a GET of ", object_key(i), " answered other bytes"))


struct _TreeClient[C: Clock & Copyable](ThreadBody):
    """The kernel's end of the mount's connection, reading `big.bin` with
    `window` READs in flight, and the latency of each counted."""

    var wire: FakeKernel
    var opened: _Opened
    var cpus: List[Int]
    var warmup: Int
    var reads: Int
    var window: Int
    var clock: Self.C
    var samples: List[UInt64]

    def __init__(
        out self, var wire: FakeKernel, opened: _Opened, cpus: List[Int], flags: MeasureFlags, clock: Self.C
    ):
        self.wire = wire^
        self.opened = opened
        self.cpus = cpus.copy()
        self.warmup = flags.warmup
        self.reads = flags.reads
        self.window = flags.clients
        self.clock = clock.copy()
        self.samples = List[UInt64](capacity=flags.reads)

    def run(mut self) raises:
        confine(self.cpus, "the mount's client")
        var total = self.warmup + self.reads
        var started = Dict[UInt64, UInt64]()
        var offsets = Dict[UInt64, Int]()
        # One buffer for every answer, made before the first read: the fake
        # kernel's `next` makes a new one of 1 MiB for each message, which
        # would be timed with the read.
        var buffer = List[UInt8](length=OutHeader.SIZE + READ_BYTES + 4096, fill=0)
        var issued = 0
        var answered = 0
        while issued < total and issued < self.window:
            self._issue(issued, started, offsets)
            issued += 1
        while answered < total:
            await_answer(self.wire.kernel.raw(), "a read of big.bin")
            var n = recv_frame(self.wire.kernel.raw(), Span(buffer)).byte_count
            var now = self.clock.now_ns()
            var frame = Span(buffer)[0:n]
            var header = OutHeader.decode(frame)
            var start = started.pop(header.unique)
            check_page(-Int(header.error), frame[OutHeader.SIZE :], offsets.pop(header.unique))
            if answered >= self.warmup:
                self.samples.append(now - start)
            answered += 1
            if issued < total:
                self._issue(issued, started, offsets)
                issued += 1

    def _issue(mut self, i: Int, mut started: Dict[UInt64, UInt64], mut offsets: Dict[UInt64, Int]) raises:
        var offset = tree_offset(i)
        var frame = self.wire.frame(
            Opcode.READ.code(),
            self.opened.ino,
            ReadIn(fh=self.opened.fh, offset=UInt64(offset), size=UInt32(READ_BYTES)).encode(),
        )
        var unique = self.wire.last_unique()
        started[unique] = self.clock.now_ns()
        offsets[unique] = offset
        self.wire.write(frame)


struct _ObjectClient[C: Clock & Copyable](ThreadBody):
    """One S3 client GETting the objects in turn, from `first` on, and the
    latency of each GET counted."""

    var port: UInt16
    var requests: List[List[UInt8]]
    var first: Int
    var cpus: List[Int]
    var warmup: Int
    var reads: Int
    var clock: Self.C
    var samples: List[UInt64]

    def __init__(
        out self,
        port: UInt16,
        requests: List[List[UInt8]],
        first: Int,
        cpus: List[Int],
        flags: MeasureFlags,
        clock: Self.C,
    ):
        self.port = port
        self.requests = requests.copy()
        self.first = first
        self.cpus = cpus.copy()
        self.warmup = flags.warmup
        self.reads = flags.reads
        self.clock = clock.copy()
        self.samples = List[UInt64](capacity=flags.reads)

    def run(mut self) raises:
        confine(self.cpus, "an S3 client")
        var client = Client(self.port)
        for n in range(self.warmup + self.reads):
            var i = (self.first + n) % OBJECTS
            var start = self.clock.now_ns()
            var answer = client.exchange(self.requests[i], False)
            var end = self.clock.now_ns()
            check_object(answer, i)
            if n >= self.warmup:
                self.samples.append(end - start)


def measure_arm[C: Clock & Copyable](plan: ArmPlan, flags: MeasureFlags, dir: String, clock: C) raises -> ArmRun:
    """Runs the arm `plan` in the fresh directory `dir` (the module header)
    and answers what it measured on `clock`."""
    makedirs(dir, exist_ok=True)
    confine(plan.tierstore_cpus, "tierstore")
    var file = write_node_file(dir)
    var host = node_host(file, cpus=len(plan.tierstore_cpus))
    var service = start_service[RequestTask, HeldJob](file, host, RunFlags.none())
    var port = port_of(service.addresses()[0])
    var mem = SharedInMemoryConditionalStore()
    for i in range(OBJECTS):
        _ = mem.put(Path.parse(object_key(i)), object_bytes(i))
    var front = start_front(
        service, memory_upstreams(memory_endpoint(mem), front_threads(service)), FixedClock(NOW), host, fixture_build()
    )
    var wire = FakeKernel()
    _ = wire.send(Opcode.INIT.code(), 0, init_body())
    var more = List[ArcPointer[FuseDevice]]()
    for _ in range(flags.tree_readers - 1):
        more.append(wire.another_device())
    var readers = serve_connection(tree_core(dir), wire.device, more, KernelEnd.none())
    require(reset_current_thread_affinity_to_all(), "the measuring thread could not be let back onto every CPU")
    var opened = _open_big(wire)
    var signer = Client(port)
    var requests = List[List[UInt8]]()
    for i in range(OBJECTS):
        requests.append(signer.wire("GET", String("/build-cas/", object_key(i))))

    var load = Load.start(plan)
    var tree = NamedThread[_TreeClient[C]](
        String("t26-tree"), _TreeClient[C](wire^, opened, plan.job_cpus, flags, clock)
    )
    var done = tree.join()
    var objects = Slab[NamedThread[_ObjectClient[C]]].with_capacity(flags.clients)
    for c in range(flags.clients):
        objects.append(
            NamedThread[_ObjectClient[C]](
                String("t26-object-", c),
                _ObjectClient[C](port, requests, c * OBJECTS // flags.clients, plan.job_cpus, flags, clock),
            )
        )
    var object_ns = List[UInt64](capacity=flags.clients * flags.reads)
    while True:
        var next = objects.pop()
        if not next:
            break
        var thread = next.take()
        object_ns.extend(Span(thread.join().samples))
    var spinners = load^.stop()

    for _ in range(readers.count()):
        _ = done.wire.send(Opcode.DESTROY.code(), 0, List[UInt8]())
    _ = readers.join()
    _ = front^.stop(service)
    _ = service^
    _ = mem^
    return ArmRun(
        plan.arm, plan.tierstore_cpus.copy(), plan.job_cpus.copy(), spinners, plan.spinner_nice, done.samples.copy(), object_ns^
    )
