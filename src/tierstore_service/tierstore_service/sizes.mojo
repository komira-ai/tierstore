# =============================================================================
# sizes.mojo: the lanes and the pools a start makes, and their sizes.
#
# Every thread belongs to a lane and every request buffer to a pool, each of
# a size set once at start (docs/design/mojo-tierstore.md, sections 3.2 and
# 3.4). The sizes come from the loaded settings and from the host, and none
# grows after the start:
#
# - workers: the CPUs the process may use, as komira's `host_probe` counts
#   them (`service_worker_count`); the caller gives the count, so a test
#   gives its own. They run the work-stealing runtime's tasks.
# - the I/O lane: `server.max_blocking_threads` threads (64 unless the file
#   gives a count, from 16 to 4096, the Rust release's key, default and
#   bounds for the threads of its blocking calls), the runtime's blocking
#   pool, and a queue of `IO_QUEUE_PER_THREAD` places per thread. A job past
#   a full queue is answered "busy", and no thread is added; the Rust release
#   has a call past its slots wait for one instead.
# - tasks: one per connection (`server.max_connections`), and
#   `SERVICE_TASKS` beside them for the service's own (a listener's accept,
#   the drain).
# - registrations of the shared reactor: one per task and one per job of the
#   I/O lane, queued or running.
# - the read pool: two 1 MiB buffers for each of `server.max_concurrent_reads`
#   (one piece read ahead of the piece sent, section 3.3), in one anonymous
#   mapping.
#
# The memory of the pools was refused at the load when it does not fit the
# node's limit (tierstore_config's memory.mojo), so a start that gets here
# maps them.
# =============================================================================

from tierstore_config import Settings

comptime IO_QUEUE_PER_THREAD: Int = 64
"""The places of the I/O lane's queue for each of its threads."""

comptime SERVICE_TASKS: Int = 16
"""The tasks the service may run beside its connections."""

comptime READ_BUFFER_BYTES: Int = 1 << 20
"""The bytes of one buffer of the read pool."""

comptime READ_BUFFERS_PER_READ: Int = 2
"""The buffers of the read pool one read holds."""


@fieldwise_init
struct LaneSizes(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """The sizes of the lanes and the pools of one start."""

    var workers: Int
    var io_threads: Int
    var io_queue: Int
    var max_tasks: Int
    var max_registrations: Int
    var read_buffers: Int

    def __eq__(self, other: Self) -> Bool:
        return (
            self.workers == other.workers
            and self.io_threads == other.io_threads
            and self.io_queue == other.io_queue
            and self.max_tasks == other.max_tasks
            and self.max_registrations == other.max_registrations
            and self.read_buffers == other.read_buffers
        )

    def __ne__(self, other: Self) -> Bool:
        return not self == other

    def write_to(self, mut writer: Some[Writer]):
        """The line the start writes to the log: each size by its name."""
        writer.write(
            "lanes: workers=",
            self.workers,
            " io_threads=",
            self.io_threads,
            " io_queue=",
            self.io_queue,
            " tasks=",
            self.max_tasks,
            " registrations=",
            self.max_registrations,
            " read_buffers=",
            self.read_buffers,
            " of ",
            READ_BUFFER_BYTES,
            " bytes",
        )


def lane_sizes(settings: Settings, workers: Int) raises -> LaneSizes:
    """The sizes of a start with `settings` on a host whose process may use
    `workers` CPUs (see the header). A count below 1 is refused by the
    runtime, as `host_probe` refuses it."""
    var io_threads = Int(settings.number("server.max_blocking_threads"))
    var io_queue = io_threads * IO_QUEUE_PER_THREAD
    var max_tasks = Int(settings.number("server.max_connections")) + SERVICE_TASKS
    var read_buffers = Int(settings.number("server.max_concurrent_reads")) * READ_BUFFERS_PER_READ
    return LaneSizes(
        workers=workers,
        io_threads=io_threads,
        io_queue=io_queue,
        max_tasks=max_tasks,
        max_registrations=max_tasks + io_queue + io_threads,
        read_buffers=read_buffers,
    )
