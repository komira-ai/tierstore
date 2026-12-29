# =============================================================================
# io_lane.mojo: the I/O lane: blocking file work off the workers.
#
# The lane is the work-stealing runtime's blocking pool (komira's `async_rt`,
# `work_stealing/blocking_pool.mojo`; docs/design/mojo-tierstore.md, section
# 3.2 and open question 13): a fixed number of threads and a queue of a fixed
# number of places, both set at start (sizes.mojo). A task hands it a job and
# polls the call it gets back; the job's result wakes the task.
#
# A full queue is back-pressure, not a new thread (section 3.3): `submit`
# answers busy at once, the job is dropped without running, and the lane
# keeps its threads. The caller answers its client: the S3 front with 503
# `SlowDown`, as the Rust release does for a read past its bound.
# =============================================================================

from std.collections import Optional

from async_rt.work_stealing.blocking_pool import (
    BlockingCall,
    BlockingJob,
    BlockingPool,
    BlockingQueueFullError,
)
from async_rt.work_stealing.step_io import StepIo


struct IoSubmission[J: BlockingJob](Movable):
    """What the lane answered a job: its call, or busy."""

    var _call: Optional[BlockingCall[Self.J]]
    var _busy: Bool
    var _queue: Int

    def __init__(out self, var call: Optional[BlockingCall[Self.J]], queue: Int):
        self._busy = not call
        self._call = call^
        self._queue = queue

    def busy(self) -> Bool:
        """True when every place of the queue was taken: the job was dropped
        without running."""
        return self._busy

    def take_call(mut self) raises -> BlockingCall[Self.J]:
        """The call of a job the lane took, to poll for its result. Raises
        when the lane was busy, or the call was taken already."""
        if self._busy:
            raise Error(String("tierstore: the I/O lane is busy (io_lane_queue=", self._queue, ")"))
        if not self._call:
            raise Error("tierstore: the call of this job was taken already")
        return self._call.take()


struct IoLane[J: BlockingJob](Movable):
    """A handle to the I/O lane of a service; its clones share the lane."""

    var _pool: BlockingPool[Self.J]
    var _threads: Int
    var _queue: Int

    def __init__(out self, pool: BlockingPool[Self.J], threads: Int, queue: Int):
        self._pool = pool.clone()
        self._threads = threads
        self._queue = queue

    def clone(self) -> Self:
        """Another handle to the same lane."""
        return Self(self._pool, self._threads, self._queue)

    def threads(self) -> Int:
        """The lane's threads, fixed at start."""
        return self._threads

    def queue(self) -> Int:
        """The places of the lane's queue, fixed at start."""
        return self._queue

    def submit(mut self, mut io: StepIo, var job: Self.J) raises -> IoSubmission[Self.J]:
        """Hands `job` to the lane from a task's step (`io`; `StepIo()` from a
        thread outside the runtime). Never waits: a full queue answers busy.
        Raises what the runtime raises for anything else (its table of
        registrations full)."""
        try:
            return IoSubmission[Self.J](self._pool.spawn_blocking(io, job^), self._queue)
        except e:
            if String(e) == String(BlockingQueueFullError(self._queue)):
                return IoSubmission[Self.J](None, self._queue)
            raise e^
