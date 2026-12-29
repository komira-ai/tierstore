# tierstore_service

The service of the Mojo tierstore (`docs/design/mojo-tierstore.md`, section 3 and step T4 of section 6.2): its start
from a node file, the sizes of its lanes and pools, its I/O lane, the listeners of its S3 front, and its drain. It
serves no request of its own yet: the S3 front (step T5) takes requests through it.

- `start_service[T, J](path, host, flags)` starts the service of the node file at `path`. It loads and checks the
  file as `--check-config` does (tierstore_config's `load_checked`), so pools that add up past
  `server.memory_limit` or the host's memory are refused before anything is mapped, started or bound. It then sizes
  the lanes and pools (`LaneSizes`, written to the log), maps the read pool, starts komira's work-stealing runtime
  (`T` its tasks, `J` the jobs of its I/O lane) and binds the S3 front last. `ServiceHost` is what it reads of the
  host: the facts the file is checked against and the CPUs the process may use.
- `lane_sizes(settings, workers)`: the workers are the CPUs; the I/O lane has `server.io_lane_threads` threads (16
  unless the file gives a count) and `IO_QUEUE_PER_THREAD` places of its queue per thread; the tasks are
  `server.max_connections` and `SERVICE_TASKS`; the read pool holds `READ_BUFFERS_PER_READ` buffers of
  `READ_BUFFER_BYTES` for each of `server.max_concurrent_reads`. Nothing grows after the start.
- `Service.io_lane()` is the I/O lane, the runtime's blocking pool: `IoLane.submit` hands it a job and never
  waits. A full queue answers busy (`IoSubmission.busy`), the job is not run, and no thread is added.
- `Service.lease_read_buffer()` lends a buffer of the read pool, or none when each is out.
- `Listeners` are the sockets of the S3 front: the file's addresses in order, and `127.0.0.1` on each of their ports
  (`bind_set`), since a cache node has a local cache. An address that cannot be bound stops the start, named.
- The drain, as the Rust release drains: `Service.begin_drain` makes the service not ready (`/readyz`); it still takes
  requests through `server.drain_lb_wait`; then `drain_step` closes the listeners and the `RequestGate` takes no new
  request; the drain ends when the requests taken (each an `Admitted`) have ended, or at `server.drain_deadline`
  after the settle with those still running counted as cut (`Drained`). `Service.drain(clock)` runs it to its end.
  The end shuts the runtime down, which waits for the jobs the I/O lane is running. The settle closes the listening
  sockets, so a connection the kernel had queued is reset; the Rust release's door, which accepts and serves those
  first, comes with the accept loop of the S3 front (step T5).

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

The sockets of a front on `10.0.0.5:9000` and `[::1]:9001`:

<!-- mojo-hidden from std.testing import assert_equal -->
```mojo
from tierstore_service import bind_set

var configured = List[String]()
configured.append("10.0.0.5:9000")
configured.append("[0:0:0:0:0:0:0:1]:9001")
assert_equal(", ".join(bind_set(configured)), "10.0.0.5:9000, [0:0:0:0:0:0:0:1]:9001, 127.0.0.1:9000, 127.0.0.1:9001")
```
