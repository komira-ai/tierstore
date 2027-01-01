# =============================================================================
# front.mojo: the S3 front's threads, from the start to the end of a drain.
#
# `start_front` serves the sockets of a started service (tierstore_service's
# `Service.lend_sockets`) from threads of its own, one for each upstream it
# is given. A thread serves one socket (thread i serves socket i modulo the
# sockets), with an http_server `HttpServer` and an epoll reactor of its own
# over the socket it shares: the kernel hands each new connection to one of
# the threads that wait on it. Each thread holds its own `FrontHandler` and
# upstream, so the health of the endpoints is kept per thread and no lock
# is taken on the way of a request. A thread serves the requests of its
# connections one at a time, in turn.
#
# What the front reads of the node file:
#   server.bucket, server.region     the bucket served and the signing region
#   server.access_key_file           the key a request is signed with
#   server.domains                   the virtual-host domains
#   server.body_idle_timeout         the longest wait for a byte of a body
#   server.header_timeout            the longest wait for a request's head
#   server.max_connections           the connections open at once, in all:
#                                    each thread takes its share, rounded up
#   server.drain_deadline            how long a thread's open connections
#                                    get to end, from the settle
#   server.accept_pause              how long a thread waits after a poll
#                                    that failed
#
# Each thread holds its own page of `/metricz` (tierstore_service's
# `Service.metricz`): the build the front is started with and the digest of
# the node file, with none of the blocks of families on, since the front
# counts none of them yet, unless it is given `LiveGauges`: then the page
# has the blocks `provider`, `resources` and `blocking` (`live_blocks`), and
# each thread sets the five live series from the handle just before it
# renders the page. Every family of those blocks is rendered, as the Rust
# release renders the block of a source it has; those the front does not
# count stay at zero (a family of fixed labels) or have no series yet (the
# resources other than `sources`). The thread also answers `/healthz` and
# `/readyz` (handler.mojo): the ready body, `ready`, `ready read-write` or
# `ready read-only`, is given at the start (`ready_body`).
#
# A node file the front cannot serve as the Rust release would is refused
# at the start, by name (`start_front`): `local_cache.write_through = false`,
# given or left out (its default): a read cache, whose refusal of writes
# (the Rust release's 501) comes with the cache. The keys the
# front does not serve yet (server.read_only_key_files,
# server.scoped_key_files, server.presign_key_files, server.gc_key_files)
# are named in its `notes`.
#
# A poll that fails (http_server's reactor: the poll itself, or the
# registration of an accepted connection) is logged as a warning and
# counted (`FrontCounts.failed_polls`), and the thread waits
# server.accept_pause before its next poll, as the Rust release's accept
# loop waits after an accept that failed (`pause_after` in
# crates/tierstore/src/server/mod.rs): a reactor that fails on every poll
# costs a poll and a log line per pause, not a core. The wait is taken in
# slices of at most `POLL_US`, so a settle or a stop ends it within one
# (`_serve_polls`).
#
# The sockets: the service owns them (tierstore_service's `Listeners`) and
# lends their descriptors (`Service.lend_sockets`); each thread's
# `HttpServer.from_listening_fd` wraps a descriptor in a listener that does
# not own it (`owns_fd=False`): dropping the server, or a construction that
# raised, deregisters it from that thread's reactor and never closes it.
# The service's `close_listeners` closes each socket, once, after every
# thread has ended (`Front.join`), or after a start that failed
# (`start_front` raises once its threads are joined).
#
# The drain: a thread polls its reactor at most `POLL_US` at a time, and
# once the service has settled (its `RequestGate`) it stops accepting and
# closes its idle connections (`begin_drain`); it ends when its connections
# have (a busy one closes after its answer, and one still open at
# server.drain_deadline is cut). `Front.join` waits for every thread, then
# closes the sockets the front borrowed. `Front.stop` ends the threads at
# their next poll, for a front whose service is not drained.
# =============================================================================

from std.memory import ArcPointer
from std.time import sleep

import log as log
from log import ArgStr

from async_rt.ops.waker_sink import NoopSink
from async_rt.runtime.blocking_runtime import BlockingRuntime
from async_rt.runtime.named_thread import NamedThread, ThreadBody
from async_rt.work_stealing.blocking_pool import BlockingJob
from async_rt.work_stealing.task_cell import StealableTask
from atomic_alias import AtomicI64
from aws_core import AwsClock
from clock import Clock
from containers.slab import Slab
from http_core.transport.grpc_emit import NoopGrpcDispatch
from http_server.conn_limits import ConnectionLimits
from http_server.dispatch_streamed import serve_one_iteration_streamed
from http_server.routing import Router
from http_server.server import HttpServer
from http_server.server_config import HttpServerConfig
from objectstore import RefinedStore
from s3_server import S3AccessKey, S3ServerConfig
from tierstore_config import Settings
from tierstore_config.keys import read_access_key
from tierstore_service import BuildInfo, LiveGauges, MetriczBlocks, RequestGate, SETTLED, Service, ServiceHost, live_blocks
from tierstore_upstream import Upstream

from .cached import CachedReads
from .handler import FrontHandler
from .store import FrontStore

comptime POLL_US: Int32 = 20_000
"""The longest a thread waits in one poll of its reactor, so it sees a
settle or a stop within it."""
comptime _NS_PER_MS: UInt64 = 1_000_000
comptime _POLL_MS = Int(POLL_US) // 1_000
"""`POLL_US` in milliseconds: the longest slice of a pause after a failed
poll."""

comptime _NOT_SERVED = "server.read_only_key_files server.scoped_key_files server.presign_key_files server.gc_key_files"


@fieldwise_init
struct FrontCounts(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """What the threads of a front did, in all: the requests s3_server
    answered, and the polls whose reactor failed (each logged, and followed
    by a pause of server.accept_pause before the thread's next poll)."""

    var answered: Int
    var failed_polls: Int

    def __eq__(self, other: Self) -> Bool:
        return self.answered == other.answered and self.failed_polls == other.failed_polls

    def __ne__(self, other: Self) -> Bool:
        return not self == other

    def write_to(self, mut writer: Some[Writer]):
        writer.write("answered ", self.answered, ", failed polls ", self.failed_polls)


struct _Stop(Movable):
    var word: AtomicI64

    def __init__(out self):
        self.word = AtomicI64(Int64(0))


trait _Polls(Movable):
    """What a thread of the front drives, a poll at a time (`_serve_polls`):
    its HTTP server and handler (`_Served`) in the front, a fake in a test."""

    def poll(mut self) raises:
        """One poll of the reactor, with the events it reported served;
        raises when the reactor fails."""
        ...

    def begin_drain(mut self):
        """Stops taking connections and closes the idle ones."""
        ...

    def is_drained(self) -> Bool:
        """Whether every connection has ended, after `begin_drain`."""
        ...

    def pause(mut self, ms: Int):
        """Waits `ms` milliseconds, a slice of the pause after a failed
        poll."""
        ...


def _serve_polls[P: _Polls](mut polls: P, gate: RequestGate, stop: ArcPointer[_Stop], pause_ms: Int) -> Int:
    """Polls `polls` until `stop` is set, or, once `gate` has settled and
    `polls` has begun its drain, until it is drained (module header). After
    a poll that failed, logs it and waits `pause_ms` before the next, in
    slices of at most `_POLL_MS`, and gives up the rest of the wait at a
    settle or a stop. Returns the polls that failed."""
    var draining = False
    var failed = 0
    var owed_ms = 0
    while stop[].word.load() == Int64(0):
        if not draining and gate.phase() == SETTLED:
            polls.begin_drain()
            draining = True
            owed_ms = 0
        if draining and polls.is_drained():
            return failed
        if owed_ms > 0:
            var slice = min(owed_ms, _POLL_MS)
            polls.pause(slice)
            owed_ms -= slice
            continue
        try:
            polls.poll()
        except e:
            # http_server serves the rest of the poll's events on the next
            # call; the pause keeps a reactor that fails on every call from
            # taking the core.
            failed += 1
            log.warn["tierstore: s3 front: poll: {}", "tierstore_front"](ArgStr(String(e)))
            owed_ms = pause_ms
    return failed


struct _Served[S: RefinedStore, C: Clock, K: AwsClock & Movable & Deinitable](_Polls):
    """The HTTP server and the handler of a thread of the front."""

    var server: HttpServer[NoopGrpcDispatch]
    var handler: FrontHandler[Self.S, Self.C, Self.K]
    var body_idle_ms: Int

    def __init__(
        out self,
        var server: HttpServer[NoopGrpcDispatch],
        var handler: FrontHandler[Self.S, Self.C, Self.K],
        body_idle_ms: Int,
    ):
        self.server = server^
        self.handler = handler^
        self.body_idle_ms = body_idle_ms

    def poll(mut self) raises:
        var failure = Optional[String]()
        try:
            _ = serve_one_iteration_streamed[FrontHandler[Self.S, Self.C, Self.K], BlockingRuntime[NoopSink]](
                self.server, self.handler, POLL_US, self.body_idle_ms
            )
        except e:
            failure = Optional[String](String(e))
        # The store's pending work runs after every poll, one that failed too.
        _ = self.handler.s3.store.run_pending()
        if failure:
            raise Error(failure.value())

    def begin_drain(mut self):
        self.server.begin_drain()

    def is_drained(self) -> Bool:
        return self.server.is_drained()

    def pause(mut self, ms: Int):
        sleep(Float64(ms) / 1000.0)


struct _FrontLoop[S: RefinedStore, C: Clock, K: AwsClock & Movable & Deinitable](ThreadBody):
    """A thread of the front (module header)."""

    var served: _Served[Self.S, Self.C, Self.K]
    var gate: RequestGate
    var stop: ArcPointer[_Stop]
    var pause_ms: Int
    var failed_polls: Int

    def __init__(
        out self,
        var served: _Served[Self.S, Self.C, Self.K],
        gate: RequestGate,
        stop: ArcPointer[_Stop],
        pause_ms: Int,
    ):
        self.served = served^
        self.gate = gate.copy()
        self.stop = stop.copy()
        self.pause_ms = pause_ms
        self.failed_polls = 0

    def run(mut self) raises:
        self.failed_polls = _serve_polls(self.served, self.gate, self.stop, self.pause_ms)


def _join_bodies[B: ThreadBody](mut threads: Slab[NamedThread[B]], mut bodies: Slab[B]) -> Optional[String]:
    """Joins every thread of `threads`, the last first, whatever any of them
    raised, and moves the bodies of those that ended well to `bodies`.
    Returns the first failure, as the text of its error."""
    var failure = Optional[String]()
    while len(threads) > 0:
        var thread = threads.take_at(len(threads) - 1)
        try:
            bodies.append(thread.join())
        except e:
            if not failure:
                failure = Optional[String](String(e))
    return failure^


def _raise_failure(failure: Optional[String]) raises:
    """Raises `failure` as an error, when there is one."""
    if failure:
        raise Error(failure.value())


def _stopped_start[B: ThreadBody](stop: ArcPointer[_Stop], mut threads: Slab[NamedThread[B]], var error: Error) -> Error:
    """Undoes a start that failed after threads began: they are told to stop
    at their next poll and joined (what they raise is not reported), so none
    polls a socket after the start's error, which is handed back to be
    raised."""
    _ = stop[].word.fetch_add(Int64(1))
    var bodies = Slab[B](capacity=len(threads))
    _ = _join_bodies(threads, bodies)
    return error^


struct Front[S: RefinedStore, C: Clock, K: AwsClock & Movable & Deinitable](Movable):
    """The running threads of an S3 front (module header)."""

    var _threads: Slab[NamedThread[_FrontLoop[Self.S, Self.C, Self.K]]]
    var _stop: ArcPointer[_Stop]
    var _notes: List[String]

    def __init__(
        out self,
        var threads: Slab[NamedThread[_FrontLoop[Self.S, Self.C, Self.K]]],
        stop: ArcPointer[_Stop],
        var notes: List[String],
    ):
        self._threads = threads^
        self._stop = stop.copy()
        self._notes = notes^

    def threads(self) -> Int:
        """The threads serving."""
        return len(self._threads)

    def notes(self) -> List[String]:
        """The notes the start kept (`front_notes`): the keys of the node
        file the front does not serve yet, as `front_notes` words them;
        nothing in this package writes them out."""
        return self._notes.copy()

    def join[T: StealableTask, J: BlockingJob](var self, mut service: Service[T, J]) raises -> FrontCounts:
        """Waits for every thread to end (after the service's settle, once
        its connections have: module header), then closes the sockets the
        front borrowed from `service`. A thread whose run raised is joined
        with the others; the first such error is raised once the sockets
        are closed."""
        var counts = FrontCounts(0, 0)
        var loops = Slab[_FrontLoop[Self.S, Self.C, Self.K]](capacity=len(self._threads))
        # Every thread is still joined and the sockets closed; the first
        # failure is raised after.
        var failure = _join_bodies(self._threads, loops)
        while len(loops) > 0:
            var loop = loops.take_at(len(loops) - 1)
            counts.answered += loop.served.handler.s3.requests
            counts.failed_polls += loop.failed_polls
        service.close_listeners()
        _raise_failure(failure)
        return counts

    def stop[T: StealableTask, J: BlockingJob](var self, mut service: Service[T, J]) raises -> FrontCounts:
        """Ends every thread at its next poll, whatever the service's phase,
        and joins them as `join` does."""
        _ = self._stop[].word.fetch_add(Int64(1))
        return self^.join(service)


def _limits(settings: Settings, threads: Int) raises -> ConnectionLimits:
    var limits = ConnectionLimits.none()
    var most = Int(settings.number("server.max_connections"))
    limits.max_connections = (most + threads - 1) // threads
    limits.header_timeout_ns = settings.number("server.header_timeout") * _NS_PER_MS
    limits.drain_timeout_ns = settings.number("server.drain_deadline") * _NS_PER_MS
    return limits


def front_config(settings: Settings, host: ServiceHost) raises -> S3ServerConfig:
    """The s3_server configuration the front serves: the bucket, the region,
    the access key and the virtual-host domains of the node file. Refuses a
    node file the front cannot serve (module header)."""
    if not settings.flag("local_cache.write_through"):
        raise Error(
            "local_cache.write_through = false: this release's S3 front passes every write through,"
            " and a read cache's refusal of writes comes with the cache"
        )
    var key = read_access_key(
        String("server.access_key_file"), settings.text("server.access_key_file"), host.facts
    )
    var keys = List[S3AccessKey]()
    keys.append(S3AccessKey(key.id, key.secret))
    return S3ServerConfig(
        settings.text("server.region"),
        settings.text("server.bucket"),
        keys^,
        virtual_host_domains=settings.list("server.domains"),
    )


def front_notes(settings: Settings) raises -> List[String]:
    """A line for each key file of the node file the front does not serve."""
    var notes = List[String]()
    for name in String(_NOT_SERVED).split(" "):
        var key = String(name)
        if len(settings.list(key)) > 0:
            notes.append(String("tierstore: ", key, " is not served by this release's S3 front; its keys are refused"))
    return notes^


def front_threads[T: StealableTask, J: BlockingJob](service: Service[T, J]) -> Int:
    """The threads a front of `service` runs: one for each worker CPU, and
    at least one for each socket."""
    return max(service.sizes().workers, len(service.addresses()))


def start_front[
    T: StealableTask, J: BlockingJob, S: RefinedStore, C: Clock, K: AwsClock & Copyable & Movable & Deinitable
](
    mut service: Service[T, J],
    var upstreams: Slab[Upstream[S, C]],
    clock: K,
    host: ServiceHost,
    build: BuildInfo,
    ready_body: String = String("ready"),
    gauges: Optional[LiveGauges] = None,
    cached: Optional[CachedReads] = None,
) raises -> Front[S, C, K]:
    """Serves the sockets of `service` from a thread for each of `upstreams`,
    signed requests checked against `clock`, `/metricz` with the build
    `build` and, when given, the live gauges `gauges`, and `/readyz` with the
    body `ready_body` until the drain begins, and when `cached` is given, the
    GETs of the keys it caches from the cache (module header). Refuses fewer upstreams than sockets, and a
    node file the front cannot serve."""
    var settings = service.settings()
    var config = front_config(settings, host)
    var notes = front_notes(settings)
    var count = len(upstreams)
    var sockets = len(service.addresses())
    if sockets == 0 or count < sockets:
        raise Error(String("start_front: ", count, " upstreams for ", sockets, " sockets; one thread serves each socket"))
    var fds = service.lend_sockets()
    var server_config = HttpServerConfig.default_ephemeral()
    server_config.limits = _limits(settings, count)
    var body_idle_ms = Int(settings.number("server.body_idle_timeout"))
    var pause_ms = Int(settings.number("server.accept_pause"))
    var gate = service.gate()
    var blocks = live_blocks() if gauges else MetriczBlocks.none()
    var stop = ArcPointer[_Stop](_Stop())
    var threads = Slab[NamedThread[_FrontLoop[S, C, K]]](capacity=count)
    var index = 0
    try:
        while len(upstreams) > 0:
            var upstream = upstreams.take_at(len(upstreams) - 1)
            # The descriptor stays the service's: the server's listener does
            # not own it, and closes it neither when the server drops nor when
            # this raises (module header); `close_listeners` closes it once.
            var server = HttpServer.from_listening_fd(
                config=server_config, router=Router(), listen_fd=fds[index % len(fds)]
            )
            var page = service.metricz(build, blocks)
            var handler = FrontHandler[S, C, K](
                config.copy(), FrontStore[S, C](upstream^, cached.copy()), clock.copy(), gate, page^, ready_body.copy(), gauges
            )
            var served = _Served[S, C, K](server^, handler^, body_idle_ms)
            var body = _FrontLoop[S, C, K](served^, gate, stop, pause_ms)
            threads.append(NamedThread[_FrontLoop[S, C, K]](String("s3-front-", index), body^))
            index += 1
    except e:
        raise _stopped_start(stop, threads, e^)
    return Front[S, C, K](threads^, stop, notes^)
