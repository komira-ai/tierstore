# =============================================================================
# mount_grpc_testing.mojo: what the test of the mount verb's gRPC client
# (tests/test_mount_grpc.mojo) runs on: the real mount provider's front
# (`ProviderFront`) behind a komira `HttpServer` on a loopback socket (127.0.0.1,
# a port the kernel picks), serving HTTP/2 with prior knowledge on the
# cleartext port, stepped on one thread while a `Leg` (the client's calls) runs
# on another (komira's `fork_join`).
#
#   - `Stored` is the provider over a store with one tree (the same tree as
#     `mount_testing.Served`'s), in a scratch folder; `serve` takes the
#     provider into the server and runs a leg against it once.
#   - `Leg` is what the client does: `run` is given the server's port and keeps
#     its answers in its own fields; a fault is the leg's to record, not to
#     raise.
#
# The server stops when the leg returns, so no test waits on a clock.
# =============================================================================

from std.collections import Optional
from std.memory import Pointer

from atomic_alias import AtomicI64
from fork_join import ForkJoinBody, fork_join
from http_server.routing import Router
from http_server.server import HttpServer, HttpServerConfig
from clock import MonotonicClock
from tierstore_cache import TreeStore as NodeTrees, TreesConfig
from tierstore_cache.tree_store_testing import AllHeld

from .folder_tree import tree_from_folder
from .memory_store import MemoryStore
from .provider import MountProvider, ProviderSettings
from .provider_front import ProviderFront
from .provider_testing import START_MS, make_folder
from .seams import VirtualTicks
from .testing import scratch

comptime _POLL_US = Int32(5_000)

comptime Front = ProviderFront[MemoryStore, VirtualTicks]


trait Leg(Movable):
    """The client's side of a test: its calls, against the server at `port`."""

    def run(mut self, port: UInt16) raises:
        ...


struct Stored(Movable):
    """The real provider over a store with one tree of a scratch folder: the
    tree's `key` in the store and `id`, and the folder `root`."""

    var root: String
    var key: String
    var id: String
    var _front: Optional[Front]

    def __init__(out self, name: String) raises:
        self.root = scratch(name)
        var folder = String(self.root, "/folder")
        make_folder(folder)
        var tree = tree_from_folder(folder, "cas/")
        self.id = tree.id.hex()
        self.key = String("cas/l/", self.id)
        var store = MemoryStore()
        store.plant(self.key, tree.list.copy())
        store.plant(String("cas/l2/", self.id), tree.manifest.copy())
        var trees = NodeTrees.open(String(self.root, "/cache"), TreesConfig(), True, START_MS, AllHeld())
        var provider = MountProvider[MemoryStore, VirtualTicks](
            store^, trees^, VirtualTicks(START_MS), ProviderSettings.defaults()
        )
        self._front = Optional[Front](Front(provider^))

    def serve[L: Leg](mut self, mut leg: L) raises:
        """Serves the provider's front on a new loopback port while `leg` runs
        against it; the server is gone when this returns, so serve once."""
        if not self._front:
            raise Error("the provider was already served")
        var config = HttpServerConfig.default_ephemeral()
        config.h2_prior_knowledge = True
        var server = HttpServer[Front](
            config, Router(), grpc=self._front.take(), clock=MonotonicClock()
        )
        var stop = _Stop()
        var port = server.local_port()
        var duet = _Duet(port, Pointer(to=server), Pointer(to=leg), Pointer(to=stop))
        fork_join(duet, 2)
        _ = duet^
        _ = stop^
        _ = server^


struct _Stop(Movable):
    """Set once the leg is over."""

    var flag: AtomicI64

    def __init__(out self):
        self.flag = AtomicI64(Int64(0))


struct _Duet[L: Leg, so: MutOrigin, lo: MutOrigin, fo: MutOrigin](ForkJoinBody):
    """The two threads: thread 0 steps the server until the leg is over,
    thread 1 runs the leg. Each touches only its own: the server is thread
    0's, the leg thread 1's, and the stop flag is atomic."""

    var port: UInt16
    var server: Pointer[HttpServer[Front], Self.so]
    var leg: Pointer[Self.L, Self.lo]
    var stop: Pointer[_Stop, Self.fo]

    def __init__(
        out self,
        port: UInt16,
        server: Pointer[HttpServer[Front], Self.so],
        leg: Pointer[Self.L, Self.lo],
        stop: Pointer[_Stop, Self.fo],
    ):
        self.port = port
        self.server = server
        self.leg = leg
        self.stop = stop

    def run(self, tid: Int) raises:
        if tid == 0:
            while self.stop[].flag.load() == Int64(0):
                _ = self.server[].serve_one_iteration(_POLL_US)
            return
        try:
            self.leg[].run(self.port)
        finally:
            _ = self.stop[].flag.fetch_add(Int64(1))
