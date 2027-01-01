# =============================================================================
# testing.mojo: what the tests of this package share.
#
# - `ColdStore` is the cold store of a node under test: komira's FakeS3 (an
#   s3_server over its in-memory store on a loopback port the kernel picks),
#   with the bucket `cas` and the upstream key `node_file` writes, checking
#   each signature at the time it was started (`now_s`), since the node
#   signs at the system's time.
# - `node_file` writes a node file in a scratch folder: an S3 front on
#   `127.0.0.1:0`, the access and upstream key files (mode 0600), a cache
#   under the folder that takes writes, the cold store at the given
#   endpoint, `cas/` cached and every other key not; and, asked for, an `fs`
#   interface (mount point, runtime directory and the provider's socket
#   under the folder, one reader, owned by this process's ids) with its
#   mount provider.
# - `FakeMounting` mounts nothing: its connection is a stream socket pair,
#   on whose kernel side it has already written INIT, so the mount's start
#   answers it; its unmount helper is `true`, found on PATH (where it is not,
#   the stop fails: no test is skipped). It closes the kernel side when the
#   node unmounts, as the kernel ends the reads of a mount that is gone, and
#   reads the answer to INIT for the test (`init_answered`).
#
# Nothing but the tests and the README examples calls it.
# =============================================================================

from std.builtin.swap import swap
from std.os import getenv, makedirs, stat

from async_rt.ops.waker_sink import NoopSink
from async_rt.runtime.blocking_runtime import BlockingRuntime
from fuse import FuseDevice, InHeader, InitFlags, InitIn, Mount, MountMethod, MountOptions, Mounted, Mounter, Opcode
from libc.at_calls import at_cwd, fchmodat
from libc.owned_fd import OwnedFd
from libc.unix_socket import SocketKind, recv_frame, send_frame, unix_socketpair
from s3_server import FakeS3, S3AccessKey, S3ServerConfig
from tierstore_config import HostFacts
from tierstore_fs import init_config
from tierstore_service import ServiceHost
from tierstore_trees import SystemTicks

from .mounting import Mounting

comptime TestS3 = FakeS3[BlockingRuntime[NoopSink]]
"""The cold store of the tests."""

comptime BUCKET = "cas"
"""The bucket of the node and of its cold store."""
comptime ACCESS_ID = "AKIDNODEFIXTURE"
"""The id of the node's access key."""
comptime ACCESS_SECRET = "fixture-secret-of-the-node"
"""The secret of the node's access key."""
comptime UPSTREAM_ID = "AKIDCOLDFIXTURE"
"""The id of the key the node signs its upstream requests with."""
comptime UPSTREAM_SECRET = "fixture-secret-of-the-cold-store"
"""The secret of that key."""


def now_s() -> Int:
    """The system's time, in seconds since 1970."""
    var ticks = SystemTicks()
    return Int(ticks.now_ms() // 1000)


def scratch(name: String) raises -> String:
    """A folder for one test under $TEST_TMPDIR, which the test runner makes
    private to this run."""
    return scratch_under(getenv("TEST_TMPDIR", ""), name)


def scratch_under(tmp: String, name: String) raises -> String:
    """A folder `name` under the test runner's private folder `tmp`; an
    error when `tmp` is empty (the test runs outside the test runner)."""
    if tmp.byte_length() == 0:
        raise Error("TEST_TMPDIR is unset; run under the test runner")
    var dir = String(tmp, "/", name)
    makedirs(dir, exist_ok=True)
    return dir^


def _write(path: String, text: String, mode: Int) raises:
    with open(path, "w") as f:
        f.write(text)
    fchmodat(at_cwd(), path, mode)


struct ColdStore(Movable):
    """The cold store of a node under test (module header)."""

    var fake: TestS3

    def __init__(out self) raises:
        var keys = List[S3AccessKey]()
        keys.append(S3AccessKey(String(UPSTREAM_ID), String(UPSTREAM_SECRET)))
        self.fake = TestS3.start(S3ServerConfig(String("us-east-1"), String(BUCKET), keys^), now_s())

    def endpoint(self) -> String:
        """The endpoint the node's `[cold_store]` names."""
        return self.fake.endpoint()


def node_file(name: String, endpoint: String, fs: Bool = False, server: String = "") raises -> String:
    """The node file of a test in the folder `name` (module header), with
    the cold store at `endpoint` and `server` added to `[server]`; its
    path."""
    var dir = scratch(name)
    _write(String(dir, "/access.key"), String(ACCESS_ID, "\n", ACCESS_SECRET, "\n"), 0o600)
    _write(String(dir, "/upstream.key"), String(UPSTREAM_ID, "\n", UPSTREAM_SECRET, "\n"), 0o600)
    var owner = stat(String(dir, "/access.key"))
    var interfaces = String('[[interface]]\ntype = "s3"\nparams = { addresses = ["127.0.0.1:0"] }\n\n')
    if fs:
        interfaces += String(
            '[[interface]]\ntype = "mount-provider"\nparams = { socket = "', dir, '/p.sock" }\n\n',
            '[[interface]]\ntype = "fs"\n[interface.params]\n',
            'mountpoint = "', dir, '/mnt"\n',
            'runtime_dir = "', dir, '/run"\n',
            'client_group = "', Int(owner.st_gid), '"\n',
            'owner = "', Int(owner.st_uid), ":", Int(owner.st_gid), '"\n',
            "threads = 1\n\n",
        )
    var file = String(dir, "/node.toml")
    _write(
        file,
        String(
            interfaces,
            "[server]\n",
            'proxy_id = "tierstore-node-1"\n',
            'bucket = "', BUCKET, '"\n',
            'access_key_file = "', dir, '/access.key"\n',
            server,
            "\n[local_cache]\n",
            'path = "', dir, '/cache"\n',
            'budget = "1GiB"\n',
            "write_through = true\n",
            "\n[cold_store]\n",
            'kind = "s3"\n',
            'bucket = "', BUCKET, '"\n',
            'endpoint = "', endpoint, '"\n',
            'credentials_file = "', dir, '/upstream.key"\n',
            '\n[[policy]]\nprefix = "cas/"\ncache = true\n',
            '\n[[policy]]\nprefix = ""\ncache = false\n',
        ),
        0o644,
    )
    return file^


def node_host(file: String, cpus: Int = 2) raises -> ServiceHost:
    """This process as the host of `file`: the owner of the files the test
    wrote, with `cpus` CPUs and memory unknown (no check of the sum)."""
    return ServiceHost(HostFacts(euid=UInt32(Int(stat(file).st_uid)), memory_bytes=0), cpus)


struct FakeMounting(Mounting):
    """A mounting on a socket pair (module header)."""

    var _root: String
    var _kernel: OwnedFd

    def __init__(out self, root: String):
        self._root = root
        self._kernel = OwnedFd(Int32(-1))

    def mounted(mut self, mountpoint: String, options: MountOptions) raises -> Mounted:
        var pair = unix_socketpair(SocketKind.STREAM)
        var mine = OwnedFd(Int32(-1))
        swap(mine, pair.first)
        swap(self._kernel, pair.second)
        var offer = init_config().kind.required().union(InitFlags.INIT_EXT)
        var body = InitIn(major=7, minor=45, flags=offer.low(), flags2=offer.high()).encode()
        var frame = InHeader(
            len=UInt32(InHeader.SIZE + len(body)), opcode=Opcode.INIT.code(), unique=1, nodeid=0, pid=1
        ).encode()
        frame.extend(Span(body))
        _ = send_frame(self._kernel.raw(), Span(frame))
        var tools = Mounter(
            device=String(self._root, "/no-fuse"), fusermount="true", connections=String(self._root, "/none")
        )
        return Mounted(FuseDevice.from_fd(mine^), Mount(mountpoint, MountMethod.FUSERMOUNT, tools))

    def device_path(self) -> String:
        return String(self._root, "/no-fuse")

    def unmounting(mut self):
        var gone = OwnedFd(Int32(-1))
        swap(gone, self._kernel)
        _ = gone^

    def init_answered(self) raises -> Bool:
        """Whether the mount answered INIT with no error: the first frame
        it wrote, read from the kernel side. False when it wrote none (its
        end is closed, which a stream socket with an unread frame reports as
        a reset)."""
        var buffer = List[UInt8](length=4096, fill=0)
        var count = 0
        try:
            count = recv_frame(self._kernel.raw(), Span(buffer)).byte_count
        except:
            pass  # a reset or a closed end: no answer was written
        if count < 16:
            return False
        # The error of an answer is the signed 32-bit word at bytes 4 to 8.
        return buffer[4] == 0 and buffer[5] == 0 and buffer[6] == 0 and buffer[7] == 0
