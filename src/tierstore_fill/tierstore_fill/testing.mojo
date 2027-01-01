# =============================================================================
# testing.mojo: what the tests of this package and its README run on.
#
# `Rig` is a fill service over an in-memory store (komira's
# `SharedInMemoryConditionalStore` behind tierstore_upstream's `CutStore`,
# which names a missing key as the store does, and komira's `GateStore`, which
# holds a call of the store until the test lets it go), on a `ManualClock` the
# test moves. The service's upstreams are handles on the one store, so the
# test counts the calls that reached it (`heads`, `gets`, `got`). The cache
# directory is a scratch directory of the test.
#
# `file_bytes` reads a file whole, and `Flag` is a one-way signal between
# test threads.
# =============================================================================

from std.os import makedirs

from clock import ManualClock, MonotonicClock
from containers.slab import Slab
from objectstore import GATE_PRE, GateStore, Path, SharedInMemoryConditionalStore, STORE_OP_GET, StoreGate
from runtime_paths import test_tmpdir
from tierstore_upstream import CutStore, Upstream, UpstreamTuning

from .client import FillClient
from .config import FillConfig
from .service import FillService
from .shared import _Bit, _Signal

comptime Endpoint = GateStore[CutStore[SharedInMemoryConditionalStore]]
"""An endpoint of the tests' upstreams."""
comptime TestUpstream = Upstream[Endpoint, ManualClock]
"""An upstream over the tests' store."""
comptime TestService = FillService[Endpoint, ManualClock]
"""The service the tests start."""
comptime TestClient = FillClient[ManualClock]
"""The client of that service."""


def small_config(fetch_timeout_ms: UInt64) -> FillConfig:
    """A config with a small ceiling (a buffer pool of 40 MiB, not 416) and
    the client's wait of `fetch_timeout_ms`."""
    var config = FillConfig()
    config.ceiling_bytes = UInt64(8) << 20
    config.fetch_timeout_ms = fetch_timeout_ms
    return config^


def upstreams_of(endpoint: Endpoint, count: Int) raises -> Slab[TestUpstream]:
    """`count` upstreams, each over a handle on `endpoint` (sharing its store
    and its gates)."""
    var out = Slab[TestUpstream](capacity=count)
    for i in range(count):
        var endpoints = Slab[Endpoint]()
        endpoints.append(endpoint.clone())
        out.append(TestUpstream(endpoints^, ManualClock(start_ns=0), UpstreamTuning(seed=UInt64(i + 1))))
    return out^


struct Rig(Movable):
    """A fill service over an in-memory store (module header)."""

    var mem: SharedInMemoryConditionalStore
    var endpoint: Endpoint
    var clock: ManualClock
    var dir: String
    var service: Optional[TestService]

    def __init__(out self, name: String, upstreams: Int = 3, fetch_timeout_ms: UInt64 = 60_000) raises:
        """A service of `upstreams` upstreams over a store with no object, the
        client's wait of `fetch_timeout_ms`, and the cache directory `name` of
        the test's scratch directory."""
        self.mem = SharedInMemoryConditionalStore()
        self.endpoint = Endpoint(CutStore[SharedInMemoryConditionalStore](self.mem.clone()))
        self.clock = ManualClock(start_ns=0)
        self.dir = String(test_tmpdir(), "/", name)
        makedirs(self.dir, exist_ok=True)
        self.service = Optional[TestService](
            TestService.start(
                self.dir, upstreams_of(self.endpoint, upstreams), small_config(fetch_timeout_ms), self.clock.copy()
            )
        )

    def client(self) -> TestClient:
        """A client of the service."""
        return self.service.value().client()

    def put(self, key: String, bytes: List[UInt8]) raises:
        """Writes the object `key` into the store."""
        _ = self.mem.put(Path.parse(key), bytes)

    def heads(self) -> Int:
        """The HEADs that reached the store."""
        return Int(self.mem.n_head())

    def gets(self) -> Int:
        """The GETs that reached the store."""
        return Int(self.mem.n_get())

    def got(self) -> Int:
        """The bytes the GETs that reached the store read."""
        return Int(self.mem.b_get())

    def hold_gets(self, prefix: String) raises -> StoreGate:
        """Holds the next GET of a key under `prefix` before it reaches the
        store, until the test releases the gate."""
        return self.endpoint.gate(STORE_OP_GET, prefix, GATE_PRE)

    def stop(mut self) raises:
        """Stops the service."""
        self.service.take().stop()


def file_bytes(path: String) raises -> List[UInt8]:
    """The bytes of the file `path`."""
    with open(path, "r") as file:
        return file.read_bytes()


struct Flag(Movable):
    """A one-way signal between test threads: `raise_` once, `wait` for it.
    The signal is an atomic flag (the package's `_Bit`), with a `_Signal`
    that wakes the waiter."""

    var cv: _Signal
    var up: _Bit

    def __init__(out self):
        self.cv = _Signal()
        self.up = _Bit()

    def raise_(mut self):
        """Gives the signal."""
        self.up.set(True)
        self.cv.notify()

    def is_up(mut self) -> Bool:
        """Whether the signal was given."""
        return self.up.get()

    def wait(mut self):
        """Returns once the signal was given."""
        var clock = MonotonicClock()
        while not self.is_up():
            _ = self.cv.wait_until(clock, clock.now_ns() + UInt64(100_000_000))
