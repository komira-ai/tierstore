# tierstore_service

The service of the Mojo tierstore (`docs/design/mojo-tierstore.md`, section 3 and steps T4 and T16 of section 6.2): its
start from a node file, the sizes of its lanes and pools, its I/O lane, the listeners of its S3 front, its drain, and
the page of `/metricz`. It
serves no request of its own: the S3 front (tierstore_front, step T5) serves its sockets and counts its requests
through its `RequestGate`. `Service.settings()` gives the settings of the node file it was started from.

- `start_service[T, J](path, host, flags)` starts the service of the node file at `path`. It loads and checks the
  file as `--check-config` does (tierstore_config's `load_checked`), so pools that add up past
  `server.memory_limit` or the host's memory are refused before anything is mapped, started or bound. It then sizes
  the lanes and pools (`LaneSizes`, written to the log), maps the read pool, starts komira's work-stealing runtime
  (`T` its tasks, `J` the jobs of its I/O lane) and binds the S3 front last. `ServiceHost` is what it reads of the
  host: the facts the file is checked against and the CPUs the process may use.
- `lane_sizes(settings, workers)`: the workers are the CPUs; the I/O lane has `server.max_blocking_threads` threads
  (the Rust release's key for the threads of its blocking calls, with its default, 64, and its bounds, 16 to 4096)
  and `IO_QUEUE_PER_THREAD` places of its queue per thread; the tasks are
  `server.max_connections` and `SERVICE_TASKS`; the read pool holds `READ_BUFFERS_PER_READ` buffers of
  `READ_BUFFER_BYTES` for each of `server.max_concurrent_reads`. Nothing grows after the start.
- `Service.io_lane()` is the I/O lane, the runtime's blocking pool: `IoLane.submit` hands it a job and never
  waits. A full queue answers busy (`IoSubmission.busy`), the job is not run, and no thread is added. Here the two
  releases differ: the Rust release has a call that finds every slot of its lane taken wait for one, holding no
  thread, and refuses none.
- `Service.lease_read_buffer()` lends a buffer of the read pool, or none when each is out.
- `Listeners` are the sockets of the S3 front: the file's addresses in order, and `127.0.0.1` on each of their ports
  (`bind_set`), since a cache node has a local cache. An address that cannot be bound stops the start, named.
- The drain, as the Rust release drains: `Service.begin_drain` makes the service not ready (`/readyz`); it still takes
  requests through `server.drain_lb_wait`; then `drain_step` closes the listeners and the `RequestGate` takes no new
  request; the drain ends when the requests taken (each an `Admitted`) have ended, or at `server.drain_deadline`
  after the settle with those still running counted as cut (`Drained`). `Service.drain(clock)` runs it to its end.
  The end shuts the runtime down once, which waits for the jobs the I/O lane is running: a read or a write already in
  the kernel is not cut. So the drain ends at most the longest such call after `server.drain_deadline`; with nothing
  running on the lane, at the deadline. The settle closes the listening sockets, so a connection the kernel had
  queued is reset. A front that serves the sockets from threads of its own (tierstore_front) borrows them with
  `Service.lend_sockets`: the settle then leaves them open, takes their addresses off `addresses()`, and the front
  closes them with `Service.close_listeners` once its threads have ended. The front takes no connection after the
  settle, so a connection queued then is still reset when it closes them: the Rust release's door, which accepts
  and serves those first, is not ported.

- `/metricz`: `Service.metricz(build, blocks)` makes the page of the metric families (`Metricz`), the families of
  crates/tierstore/docs/metrics.md that this release serves, held to that page by `tests/test_metricz.mojo` as the
  Rust release's `server/metrics_page_tests.rs` holds its own. The families come in blocks (`MetriczBlocks`), one
  for each part of the service: the cache, its upstream connections, the mount provider, the mount, the outbox, the
  late requests of a drain, the bounds of the front's bodies, the resources, the hand-off, the blocking calls and
  the heap. A page holds only the blocks it is made with, as the Rust release renders the block of a source only
  when the process has it; the step that ports a part turns its block on and counts into its families
  (`Metricz.inc`, `set`, `observe`; a family the page does not have is refused by name). Every page ends with
  `tierstore_build_info` (the `BuildInfo` given, and `server.slot` when the file gives it) and
  `tierstore_config_info` (`config_sha256` of the bytes of the node file the start read), with the labels the Rust
  release writes and its update hook reads back. The families of the parts this release does not serve (the hot
  and cold tiers of a storage node with the requests of their stores, and the OCI front) are in no block. A page is
  a value its holder counts into and renders from one thread. `LiveGauges` (live_gauges.mojo) is a copyable
  handle on five atomic figures, settable from any thread (`set_preparing`, `set_sources`, `set_blocking`): the
  series `tierstore_provider_preparing`, `tierstore_resource_held` and `tierstore_resource_budget` of the resource
  `sources`, `tierstore_blocking_threads` and `tierstore_blocking_threads_limit`, which the black-box case t3-stall
  reads; `apply` writes them on a page made with `live_blocks()`, as the S3 front does before it renders.
  `/healthz` and `/readyz` are answered by the front (`Service.ready` is what `/readyz` says).

A service started from a node file (the helpers of `tierstore_service.testing` write one with its key files under
`$TEST_TMPDIR`): a job on its I/O lane, a buffer of its read pool, and its drain while a request runs:

<!-- mojo-hidden from std.testing import assert_equal, assert_false, assert_true -->
```mojo
from async_rt.work_stealing.step_io import StepIo
from tierstore_config import RunFlags
from tierstore_service import Drained, start_service
from tierstore_service.testing import Board, HeldJob, RequestTask, await_result, node_file, node_host

comptime MS: UInt64 = 1_000_000
var file = node_file("readme", 'max_concurrent_reads = 1\ndrain_lb_wait = "1s"\ndrain_deadline = "1m"\n')
var service = start_service[RequestTask, HeldJob](file, node_host(file), RunFlags.none())
assert_equal(len(service.addresses()), 1)  # 127.0.0.1 on the port the kernel gave

var board = Board()
board.release()  # the job runs to its end at once
var io = StepIo()
var lane = service.io_lane()
var submitted = lane.submit(io, HeldJob(board, 7))
assert_false(submitted.busy())
var call = submitted.take_call()
assert_equal(await_result(call), 7)

var buffer = service.lease_read_buffer()
assert_true(Bool(buffer))
_ = buffer^

var request = service.admit()
service.begin_drain(0)
assert_false(service.ready())
assert_false(Bool(service.drain_step(999 * MS)))  # still listening and taking requests
assert_false(Bool(service.drain_step(1_000 * MS)))  # settled: listeners closed, the request still runs
assert_equal(len(service.addresses()), 0)
assert_false(Bool(service.admit()))
_ = request^
var ended = service.drain_step(1_000 * MS)
assert_equal(ended.value(), Drained(0))
```

A front's borrowed sockets: lent before the drain, they take connections through the settle until the front
closes them:

<!-- mojo-hidden from std.testing import assert_equal, assert_false, assert_true -->
```mojo
from tierstore_config import RunFlags
from tierstore_service import start_service
from tierstore_service.testing import HeldJob, RequestTask, connects, node_file, node_host, port_of

comptime MS: UInt64 = 1_000_000
var file = node_file("readme-lent", 'drain_lb_wait = "1s"\n')
var service = start_service[RequestTask, HeldJob](file, node_host(file), RunFlags.none())
assert_equal(service.settings().text("server.bucket"), "build-cas")
var port = port_of(service.addresses()[0])
var fds = service.lend_sockets()  # the front's threads serve these
assert_equal(len(fds), 1)
service.begin_drain(0)
_ = service.drain_step(1_000 * MS)  # the settle: the addresses are off, the sockets still open
assert_equal(len(service.addresses()), 0)
assert_true(connects(port))
service.close_listeners()  # once the front's threads have ended
assert_false(connects(port))
```

A drain, step by step on times it is given: the request taken before the settle runs to its end, and none is taken
after it:

<!-- mojo-hidden from std.testing import assert_equal, assert_false, assert_true -->
```mojo
from tierstore_service import DRAIN_ENDED, DRAIN_SETTLE, DRAIN_WAITING, Drained, DrainRun, RequestGate

comptime MS: UInt64 = 1_000_000
var gate = RequestGate()
var running = gate.admit()
var drain = DrainRun(gate, 10_000, 60_000, 0)  # drain_lb_wait 10s, drain_deadline 1m
assert_false(gate.ready())
assert_equal(drain.step(9_999 * MS), DRAIN_WAITING)
assert_true(Bool(gate.admit()))  # still taken while the load balancer moves clients away
assert_equal(drain.step(10_000 * MS), DRAIN_SETTLE)  # the caller closes its listeners now
assert_false(Bool(gate.admit()))
assert_equal(drain.step(20_000 * MS), DRAIN_WAITING)  # the running request goes on
_ = running^
assert_equal(drain.step(20_001 * MS), DRAIN_ENDED)
assert_equal(drain.drained().value(), Drained(0))
```

The sockets of a front on `192.0.2.10:9000` and `[::1]:9001`:

<!-- mojo-hidden from std.testing import assert_equal -->
```mojo
from tierstore_service import bind_set

var configured = List[String]()
configured.append("192.0.2.10:9000")
configured.append("[0:0:0:0:0:0:0:1]:9001")
assert_equal(", ".join(bind_set(configured)), "192.0.2.10:9000, [0:0:0:0:0:0:0:1]:9001, 127.0.0.1:9000, 127.0.0.1:9001")
```

The page of `/metricz` with the cache's block on, a count into it, and the build and config gauges every page ends
with:

<!-- mojo-hidden from std.testing import assert_true -->
```mojo
from tierstore_service import BuildInfo, Metricz, MetriczBlocks, config_sha256

var blocks = MetriczBlocks.none()
blocks.cache = True
var page = Metricz(blocks, BuildInfo("1.2.3", "0123456789ab"), None, config_sha256("[server]\n"))
page.inc("tierstore_cache_hits_total", List[String](), 2)
var text = page.render()
assert_true("# TYPE tierstore_cache_hits_total counter\ntierstore_cache_hits_total 2\n" in text)
assert_true('tierstore_cache_fill_failures_total{reason="aborted"} 0\n' in text)  # a fixed label: every series
assert_true('tierstore_build_info{version="1.2.3",commit="0123456789ab"} 1\n' in text)
assert_true("tierstore_config_info{sha256=\"0280a291e08088521c5132793496c4ebaffabd2237bd0b7eb1cd689525e30d16\"} 1\n" in text)
```
