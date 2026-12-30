# =============================================================================
# service.mojo: the start of a service, and its drain.
#
# `start_service` makes a service from a node file, in this order:
#
# 1. the file is loaded and checked as `--check-config` loads and checks it
#    (tierstore_config's `load_checked`). Its memory pools are added up and
#    refused above `server.memory_limit` or above the memory of the host, so
#    a pool larger than the node's limit is refused here, before anything is
#    mapped, started or bound;
# 2. the sizes of the lanes and the pools (sizes.mojo), written to the log;
# 3. the read pool: one anonymous mapping of its buffers (komira's
#    `byte_buffer`, `BufferPool`);
# 4. the work-stealing runtime (komira's `async_rt`), with its workers and the
#    threads of the I/O lane (io_lane.mojo);
# 5. the listeners of the S3 front (listeners.mojo), last, as the Rust release
#    binds them after it has opened everything else: a client that connects
#    finds the service whole.
#
# It keeps the SHA-256 of the bytes of the node file it read, which the page
# of `/metricz` it makes (`metricz`, metricz.mojo) carries in
# `tierstore_config_info`, with `server.slot` in `tierstore_build_info`.
#
# A step that fails stops the start, and what the steps before it made is
# dropped with it (the runtime's threads end, the mapping is unmapped).
#
# The drain (drain.mojo) is begun with `begin_drain` and moved on with
# `drain_step`, or run to its end by `drain` on a clock: at the settle it
# closes the listeners (a front that borrowed their sockets with
# `lend_sockets` closes them itself, with `close_listeners`, once its threads
# have ended: listeners.mojo), and at its end it shuts the runtime down. The
# shutdown waits for the job each I/O lane thread is running (a read or a
# write in the kernel is not cut), so a drain cut at its deadline answers
# once those jobs have returned; the Rust release, which ends its process
# at the deadline, does not wait for them.
# =============================================================================

from std.collections import Optional

import log as log
from log import ArgStr

from async_rt.work_stealing.metrics import WorkStealingMetrics
from async_rt.work_stealing.blocking_pool import BlockingJob
from async_rt.work_stealing.runtime import (
    WorkStealingConfig,
    WorkStealingJoinHandle,
    WorkStealingRuntime,
)
from async_rt.work_stealing.task_cell import StealableTask
from byte_buffer.buffer_pool import BufferPool, PooledRegion
from byte_buffer.shared_aligned_buffer import SharedAlignedBuffer
from clock import Clock
from tierstore_config import HostFacts, RunFlags, Settings, load_checked

from .drain import DRAIN_ENDED, DRAIN_SETTLE, Admitted, Drained, DrainRun, RequestGate
from .io_lane import IoLane
from .listeners import Listeners
from .metricz import BuildInfo, Metricz, MetriczBlocks, config_sha256
from .sizes import READ_BUFFER_BYTES, LaneSizes, lane_sizes

comptime DRAIN_WAIT_SLICE_NS: Int64 = 10_000_000
"""The longest `drain` waits for a request to end before it reads its clock
again."""


@fieldwise_init
struct ServiceHost(Copyable, Movable):
    """What a start reads of its host: the facts the node file is checked
    against (its memory among them), and the CPUs the process may use, as
    komira's `host_probe` counts them (`service_worker_count`)."""

    var facts: HostFacts
    var cpus: Int


struct Service[T: StealableTask, J: BlockingJob](Movable):
    """A started service: its runtime, its I/O lane, its read pool, its
    listeners and its drain."""

    var _runtime: WorkStealingRuntime[Self.T, Self.J]
    var _settings: Settings
    var _sizes: LaneSizes
    var _notes: List[String]
    var _read_pool: BufferPool
    var _listeners: Listeners
    var _gate: RequestGate
    var _lb_wait_ms: UInt64
    var _deadline_ms: UInt64
    var _config_sha256: String
    var _drain: Optional[DrainRun]
    var _shut_down: Bool
    """Whether the end of the drain has shut the runtime down: it does so
    once, at the first step that answers how the drain ended."""

    def __init__(
        out self,
        var runtime: WorkStealingRuntime[Self.T, Self.J],
        var settings: Settings,
        sizes: LaneSizes,
        var notes: List[String],
        var read_pool: BufferPool,
        var listeners: Listeners,
        lb_wait_ms: UInt64,
        deadline_ms: UInt64,
        var config_digest: String,
    ):
        self._runtime = runtime^
        self._settings = settings^
        self._sizes = sizes.copy()
        self._notes = notes^
        self._read_pool = read_pool^
        self._listeners = listeners^
        self._gate = RequestGate()
        self._lb_wait_ms = lb_wait_ms
        self._deadline_ms = deadline_ms
        self._config_sha256 = config_digest^
        self._drain = None
        self._shut_down = False

    def settings(self) -> Settings:
        """The settings of the node file the service was started from."""
        return self._settings.copy()

    def config_sha256(self) -> String:
        """The SHA-256 of the bytes of the node file the start read, as 64
        lower-case hex digits."""
        return self._config_sha256.copy()

    def metricz(self, build: BuildInfo, blocks: MetriczBlocks) raises -> Metricz:
        """A page of `/metricz` of this service: the blocks `blocks`, the
        build gauge of `build` with `server.slot` when the file gives it, and
        the digest of the node file."""
        var slot = Optional[UInt64]()
        if self._settings.has("server.slot"):
            slot = Optional[UInt64](self._settings.number("server.slot"))
        return Metricz(blocks, build, slot, self._config_sha256)

    def sizes(self) -> LaneSizes:
        """The sizes of the lanes and pools, set at start."""
        return self._sizes.copy()

    def notes(self) -> List[String]:
        """The notes of the load of the node file, for standard error."""
        return self._notes.copy()

    def addresses(self) -> List[String]:
        """The addresses the S3 front listens on, none once the drain has
        settled."""
        return self._listeners.addresses()

    def lend_sockets(mut self) -> List[Int32]:
        """The descriptors of the S3 front's sockets, in the order of
        `addresses`, for the front's threads to accept on. They stay open
        through the settle of a drain until `close_listeners`."""
        return self._listeners.lend()

    def close_listeners(mut self):
        """Closes the sockets of the S3 front: for a front that borrowed
        them, once its threads have ended. A second call does nothing."""
        self._listeners.close()

    def metrics(self) -> WorkStealingMetrics:
        """The runtime's counters: its tasks, and the I/O lane's threads and
        queue."""
        return self._runtime.metrics()

    def io_lane(self) -> IoLane[Self.J]:
        """A handle to the I/O lane."""
        return IoLane[Self.J](self._runtime.blocking_pool(), self._sizes.io_threads, self._sizes.io_queue)

    def lease_read_buffer(self) -> Optional[SharedAlignedBuffer[PooledRegion]]:
        """A buffer of the read pool, or none when each is out: the caller
        waits for one, the pool does not grow. The last share of a buffer
        gives it back."""
        return self._read_pool.lease()

    def spawn(mut self, var task: Self.T) raises -> WorkStealingJoinHandle[Self.T]:
        """Runs `task` on the runtime. Raises past the runtime's tasks."""
        return self._runtime.spawn(task^)

    def gate(self) -> RequestGate:
        """The gate the requests are taken through, for a connection's task."""
        return self._gate.copy()

    def admit(self) -> Optional[Admitted]:
        """A new request, or none once the drain has settled."""
        return self._gate.admit()

    def ready(self) -> Bool:
        """What `/readyz` answers: ready until the drain begins."""
        return self._gate.ready()

    def begin_drain(mut self, now_ns: UInt64):
        """Begins the drain at `now_ns`. A second call does nothing."""
        if not self._drain:
            self._drain = DrainRun(self._gate, self._lb_wait_ms, self._deadline_ms, now_ns)

    def drain_step(mut self, now_ns: UInt64) raises -> Optional[Drained]:
        """Moves the drain to `now_ns`: closes the listeners at the settle,
        and at the end shuts the runtime down (waiting for the jobs the I/O
        lane is running) and answers how the drain ended. Raises when no
        drain has begun."""
        if not self._drain:
            raise Error("tierstore: no drain has begun")
        var moved = self._drain.value().step(now_ns)
        if moved == DRAIN_SETTLE:
            self._listeners.settle()
            moved = self._drain.value().step(now_ns)
        if moved != DRAIN_ENDED:
            return None
        if not self._shut_down:
            self._runtime.signal_shutdown_all()
            self._shut_down = True
        return self._drain.value().drained()

    def drain[C: Clock](mut self, clock: C) raises -> Drained:
        """Begins the drain, if it has not begun, and runs it to its end on
        `clock`, waiting on the requests between its readings."""
        self.begin_drain(clock.now_ns())
        while True:
            var seen = self._gate.in_flight()
            var ended = self.drain_step(clock.now_ns())
            if ended:
                return ended.value()
            var now = clock.now_ns()
            var until = self._drain.value().next_ns()
            var slice = DRAIN_WAIT_SLICE_NS
            if until > now and until - now < UInt64(slice):
                slice = Int64(until - now)
            self._gate.wait_for_an_end(seen, slice)


def start_service[
    T: StealableTask, J: BlockingJob
](path: String, host: ServiceHost, flags: RunFlags) raises -> Service[T, J]:
    """Starts the service of the node file at `path` on `host` (see the
    header). Raises the line of the first step that fails."""
    var loaded = load_checked(path, host.facts, flags)
    var settings = loaded.settings.copy()
    var sizes = lane_sizes(settings, host.cpus)
    log.info["{}", "tierstore_service"](ArgStr(String(sizes)))
    var read_pool = BufferPool(buffer_size=READ_BUFFER_BYTES, count=sizes.read_buffers)
    var runtime = WorkStealingRuntime[T, J](
        WorkStealingConfig(
            blocking_queue=sizes.io_queue,
            blocking_threads=sizes.io_threads,
            max_registrations=sizes.max_registrations,
            max_tasks=sizes.max_tasks,
            worker_threads=Optional[Int](sizes.workers),
        )
    )
    var listeners = Listeners.bind(
        settings.list("interface.s3.addresses"), Int32(Int(settings.number("server.listen_backlog")))
    )
    return Service[T, J](
        runtime^,
        settings^,
        sizes,
        loaded.notes.copy(),
        read_pool^,
        listeners^,
        settings.number("server.drain_lb_wait"),
        settings.number("server.drain_deadline"),
        config_sha256(loaded.text),
    )
