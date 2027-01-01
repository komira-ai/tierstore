# =============================================================================
# node.mojo: a serving node, from its node file to the end of its drain
# (docs/design/mojo-tierstore.md, step T19a of section 6).
#
# `start_node` starts every part the node file asks for, in this order:
#
#   1. the service (tierstore_service's `start_service`): the node file
#      loaded and checked, the runtime, the I/O lane and the sockets of the
#      S3 front, bound;
#   2. the lock of the cache directory, `<local_cache.path>/.lock` (made with
#      the directory if they are not there; tierstore_cache's `try_take`):
#      held by another process, the start fails, naming the directory;
#   3. the fill (tierstore_fill's `FillService`) over `packs-v2/` of the
#      cache directory and the cold store of `[cold_store]`, with one GET
#      worker for each of `local_cache.max_concurrent_fills` and a bound of
#      `fs.fetch_timeout` (or the provider's) on each wait;
#   4. the S3 front (tierstore_front's `start_front`), one thread for each
#      worker CPU, each with an upstream of its own, the GETs of the keys
#      under the `cache = true` prefixes read through the fill, `/readyz`
#      saying the mode of the cache (`ready read-write`), and `/metricz` with
#      the live gauges (`LiveGauges`);
#   5. with an `fs` interface: the tree store over the cache directory
#      (tierstore_cache's `TreeStore`, owned, its ready trees checked against
#      the fill), shared by the mount and the provider (`SharedTrees`); the
#      mount (tierstore_fs's `FsMount`) of the tree core over that store and
#      the fill, through `Mounting`; and the mount provider (tierstore_trees's
#      `ProviderServer`) on `interface.mount_provider.socket`, reading tree
#      lists from the cold store.
#
# A step that fails stops the steps before it, in the reverse order, and the
# start raises its words. The start line and the word to the service manager
# are the caller's (serve.mojo), once `start_node` has returned.
#
# `Node.update_gauges` copies the figures of the provider and of the I/O lane
# into the handle the front's threads read. `Node.stop` is the end: the
# service's drain (`/readyz` answers 503 `draining` at once; the sockets are
# closed at `server.drain_lb_wait`; the requests taken run to their end, or
# to `server.drain_deadline`), then the front's threads are joined, the
# provider stopped (its socket removed), the mount unmounted and its readers
# joined, the fill stopped, and the lock given back, as the Rust release ends
# (begin the drain, wait for the balancer, close the fronts, unmount).
# =============================================================================

from std.os import makedirs

from aws_core import StaticCredsSource, SystemAwsClock
from clock import MonotonicClock
from containers.slab import Slab
from http_client.scheme_connector import KernelSchemeConnector, kernel_plain_scheme_connector
from http_core.transport.kernel_tcp import KernelTcpConnector
from objectstore_s3 import S3ConditionalStore
from tierstore_cache import CacheLock, SharedTrees, TreeStore, try_take
from tierstore_config import RunFlags, Settings
from tierstore_fill import FillClient, FillConfig, FillService
from tierstore_front import CachedReads, Front, cached_prefixes, front_threads, start_front
from tierstore_fs import FsMount, FsSettings, lets_others_in, mount_options
from tierstore_service import BuildInfo, LiveGauges, Service, ServiceHost, start_service
from tierstore_trees import CoreSettings, MountProvider, ProviderServer, S3TreeStore, SystemTicks, TreeCore
from tierstore_upstream import S3Store, Upstream, UpstreamTuning, s3_upstream

from .mounting import Mounting
from .node_settings import (
    cache_dir_of,
    cold_store_of,
    has_mount,
    mode_of,
    provider_settings_of,
    start_line,
    trees_config_of,
)
from .tasks import NodeJob, NodeTask

comptime NodeStore = S3ConditionalStore[KernelTcpConnector, StaticCredsSource, SystemAwsClock]
"""The S3 client of an upstream of the node."""
comptime NodeUpstream = Upstream[NodeStore, MonotonicClock]
"""An upstream of the node: the cold store's endpoints, in order."""
comptime NodeFill = FillClient[MonotonicClock]
"""What the mount and the front ask for the bytes the cache holds."""
comptime NodeMount = FsMount[NodeFill, SystemTicks]
"""The node's mount."""
comptime NodeProvider = ProviderServer[S3TreeStore[KernelSchemeConnector], SystemTicks]
"""The node's mount provider, served on its socket."""

comptime READY_BODY = "ready read-write"
"""What `/readyz` answers while the node serves: the node holds the lock of
its cache, so its cache is read-write (the Rust release says `ready
read-only` for a cache whose lock another holds, which this release does
not serve)."""

comptime LOCK_NAME = "/.lock"
"""The lock file of a cache directory, under it."""


def _upstreams(store: S3Store, count: Int, seed: UInt64) raises -> Slab[NodeUpstream]:
    """`count` upstreams over `store`, each with a seed of its own."""
    var upstreams = Slab[NodeUpstream](capacity=count)
    for i in range(count):
        upstreams.append(s3_upstream(store, UpstreamTuning(seed=seed + UInt64(i)), SystemAwsClock()))
    return upstreams^


def _fill_config(settings: Settings) raises -> FillConfig:
    """The fill's settings: `local_cache.max_concurrent_fills`, and the
    bound on a wait, the fs interface's `fetch_timeout` when there is one,
    else the provider's."""
    var config = FillConfig()
    config.max_concurrent_fills = Int(settings.number("local_cache.max_concurrent_fills"))
    if settings.has("fs.fetch_timeout"):
        config.fetch_timeout_ms = settings.number("fs.fetch_timeout")
    return config^


def _lock(cache: String) raises -> CacheLock:
    """The lock of the cache directory `cache`, made with it if they are not
    there; refused when another process holds it."""
    makedirs(cache, exist_ok=True)
    var held = try_take(String(cache, LOCK_NAME))
    if not held:
        raise Error(
            String(
                "the cache directory ", cache, " is held by another process (the lock ", cache, LOCK_NAME,
                " is taken): this release does not serve a cache it does not hold"
            )
        )
    return held.take()


struct Node[M: Mounting](Movable):
    """A started node (module header)."""

    var _service: Service[NodeTask, NodeJob]
    var _front: Optional[Front[NodeStore, MonotonicClock, SystemAwsClock]]
    var _gauges: LiveGauges
    var _fill: Optional[FillService[NodeStore, MonotonicClock]]
    var _provider: Optional[NodeProvider]
    var _mount: Optional[NodeMount]
    var _lock: Optional[CacheLock]
    var _mounting: Self.M
    var _line: String
    var _notes: List[String]

    def __init__(out self, var service: Service[NodeTask, NodeJob], var mounting: Self.M):
        self._service = service^
        self._front = None
        self._gauges = LiveGauges()
        self._fill = None
        self._provider = None
        self._mount = None
        self._lock = None
        self._mounting = mounting^
        self._line = String()
        self._notes = List[String]()

    def start_line(self) -> String:
        """The line the start writes to standard output once it serves
        (node_settings.mojo's `start_line`)."""
        return self._line

    def notes(self) -> List[String]:
        """The notes of the start, each a line for standard error: the
        warnings of the node file and the keys the front does not serve
        yet."""
        return self._notes.copy()

    def addresses(self) -> List[String]:
        """The addresses the S3 front listens on."""
        return self._service.addresses()

    def gauges(self) -> LiveGauges:
        """The handle of the live gauges the front's pages show."""
        return self._gauges

    def mounting(ref self) -> ref [self._mounting] Self.M:
        """What the node mounted its file system with."""
        return self._mounting

    def has_provider(self) -> Bool:
        """Whether the node serves a mount provider."""
        return Bool(self._provider)

    def update_gauges(self):
        """Copies the figures of the provider and of the I/O lane into the
        live gauges."""
        if self._provider:
            var provider = self._provider.value().gauges()
            self._gauges.set_preparing(provider.preparing())
            self._gauges.set_sources(provider.held(), provider.budget())
        var sizes = self._service.sizes()
        try:
            var limit = Int(self._service.settings().number("server.max_blocking_threads"))
            self._gauges.set_blocking(min(sizes.io_threads, limit), limit)
        except:
            pass  # the key is always written by the load (tierstore_config)

    def begin_stop(mut self, now_ns: UInt64):
        """Begins the drain at `now_ns`: `/readyz` answers 503 from now on."""
        self._service.begin_drain(now_ns)

    def _stop_part(mut self, part: Int) raises:
        """Stops the part `part` of `stop`'s order (the drain, the front's
        threads, the provider, the mount, the fill); a part not started is
        nothing to stop."""
        if part == 0:
            _ = self._service.drain(MonotonicClock())
        elif part == 1:
            if self._front:
                _ = self._front.take().join(self._service)
            else:
                self._service.close_listeners()
        elif part == 2:
            if self._provider:
                self._provider.take().stop()
        elif part == 3:
            if self._mount:
                self._mounting.unmounting()
                _ = self._mount.take().stop()
        elif self._fill:
            self._fill.take().stop()

    def stop(deinit self) raises:
        """Drains and stops every part (module header). Every part is
        stopped though one fails; after, every failure is raised in one
        error, each with the name of its part, in the order of the stop."""
        var names = List[String]()
        names.append("the drain: ")
        names.append("the S3 front: ")
        names.append("the mount provider: ")
        names.append("the mount: ")
        names.append("the fill: ")
        var failures = List[String]()
        for part in range(len(names)):
            try:
                self._stop_part(part)
            except e:
                failures.append(String(names[part], e))
        _ = self._lock^
        _ = self._mounting^
        _ = self._gauges^
        _ = self._line^
        _ = self._notes^
        if len(failures) > 0:
            raise Error("; ".join(failures))

    def _start_parts(mut self, host: ServiceHost, build: BuildInfo) raises:
        """Steps 2 to 5 of the start (module header); a failure leaves what
        was started for `stop`."""
        var settings = self._service.settings()
        var cache = cache_dir_of(settings)
        self._lock = _lock(cache)
        var store = cold_store_of(settings, host.facts)
        var config = _fill_config(settings)
        self._fill = FillService[NodeStore, MonotonicClock].start(
            cache, _upstreams(store, config.max_concurrent_fills + 1, 1 << 32), config, MonotonicClock()
        )
        var fill = self._fill.value().client()
        var mode = mode_of(settings)
        self._front = start_front(
            self._service,
            _upstreams(store, front_threads(self._service), 1),
            SystemAwsClock(),
            host,
            build,
            String(READY_BODY),
            Optional[LiveGauges](self._gauges),
            Optional[CachedReads](CachedReads(fill, cached_prefixes(settings))),
        )
        for note in self._front.value().notes():
            self._notes.append(note)
        if has_mount(settings):
            var ticks = SystemTicks()
            var trees = SharedTrees(TreeStore.open(cache, trees_config_of(settings), True, ticks.now_ms(), fill))
            var fs = FsSettings.of(settings)
            makedirs(fs.runtime_dir, exist_ok=True)
            var core = TreeCore[NodeFill, SystemTicks](
                CoreSettings(fs.uid, fs.gid, fs.runtime_dir), trees.copy(), fill.copy(), SystemTicks()
            )
            var mounted = self._mounting.mounted(fs.mountpoint, mount_options(lets_others_in(fs.uid, host.facts.euid)))
            self._mount = NodeMount.serve(mounted^, fs.threads, self._mounting.device_path(), core^)
            var reader = S3TreeStore[KernelSchemeConnector](
                store.endpoints[0], store.region, store.bucket, store.key_id, store.secret, kernel_plain_scheme_connector
            )
            var provider = MountProvider[S3TreeStore[KernelSchemeConnector], SystemTicks](
                reader^, trees^, SystemTicks(), provider_settings_of(settings)
            )
            self._provider = NodeProvider.start(settings.text("interface.mount_provider.socket"), provider^)
        self._line = start_line(build.version, build.commit, self._service.addresses(), mode)
        self.update_gauges()


def start_node[
    M: Mounting
](path: String, host: ServiceHost, flags: RunFlags, build: BuildInfo, var mounting: M) raises -> Node[M]:
    """Starts the node of the node file at `path` on `host` (module
    header). Raises the words of the first step that fails, the parts
    started before it stopped."""
    var service = start_service[NodeTask, NodeJob](path, host, flags)
    var notes = service.notes()
    var node = Node[M](service^, mounting^)
    node._notes = notes^
    try:
        node._start_parts(host, build)
    except e:
        node.begin_stop(0)
        try:
            node^.stop()
        except:
            pass  # the failure that matters is the start's
        raise e^
    return node^
