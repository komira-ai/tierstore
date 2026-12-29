# =============================================================================
# test_io_lane.mojo: the I/O lane of a started service (docs/design/
# mojo-tierstore.md, sections 3.2 and 3.3): its threads and its queue are
# fixed at start; a job past a full queue is answered busy at once, is never
# run, and adds no thread.
#
# No case reads a clock or sleeps: a held job waits on its board until the
# test lets it go, and the test waits on the board or reads the runtime's
# counters again after a `cpu_pause`.
# =============================================================================

from std.collections import Optional
from std.testing import assert_equal, assert_false, assert_true

from async_rt.runtime.wake_primitives import cpu_pause
from async_rt.work_stealing.blocking_pool import BlockingCall
from async_rt.work_stealing.runtime import WorkStealingConfig, WorkStealingRuntime
from async_rt.work_stealing.step_io import StepIo
from async_rt.work_stealing.task_cell import OUTCOME_DONE, OUTCOME_ERR
from containers.slab import Slab
from tierstore_config import RunFlags

from tierstore_service import IO_QUEUE_PER_THREAD, IoLane, Service, start_service
from tierstore_service.testing import Board, HeldJob, RequestTask, await_result, node_file, node_host


comptime THREADS: Int = 16
"""The fewest threads `server.max_blocking_threads` allows."""


def _service(name: String) raises -> Service[RequestTask, HeldJob]:
    var file = node_file(name, String("max_blocking_threads = ", THREADS, "\nmax_concurrent_reads = 1\n"))
    return start_service[RequestTask, HeldJob](file, node_host(file), RunFlags.none())


def _await_busy(service: Service[RequestTask, HeldJob], count: Int):
    while service.metrics().blocking_busy != count:
        cpu_pause()


def test_a_full_io_lane_answers_busy_and_does_not_grow() raises:
    """A lane of 16 threads and 1024 places: every thread is held and every
    place is taken. The next job is answered busy at once; it is counted as
    refused, never runs, and the lane keeps 16 threads busy and 1024 jobs
    queued. Once the held jobs are let go, every job taken runs, all on the
    lane's 16 threads. Catches a lane that adds a thread for a full queue,
    one that waits instead of answering, and one that queues past its
    places."""
    var service = _service("io-full")
    var lane = service.io_lane()
    assert_equal(lane.threads(), THREADS)
    assert_equal(lane.queue(), THREADS * IO_QUEUE_PER_THREAD)
    var board = Board()
    var io = StepIo()
    var calls = Slab[BlockingCall[HeldJob]].with_capacity(THREADS + lane.queue())
    for i in range(THREADS):
        var held = lane.submit(io, HeldJob(board, i))
        calls.append(held.take_call())
    board.wait_entered(THREADS)
    _await_busy(service, THREADS)
    for i in range(lane.queue()):
        var queued = lane.submit(io, HeldJob(board, THREADS + i))
        assert_false(queued.busy())
        calls.append(queued.take_call())
    assert_equal(service.metrics().blocking_queue_depth, lane.queue())

    var refused = lane.submit(io, HeldJob(board, -1))
    assert_true(refused.busy())
    var message = String()
    try:
        _ = refused.take_call()
    except e:
        message = String(e)
    assert_equal(message, "tierstore: the I/O lane is busy (io_lane_queue=1024)")
    var after = service.metrics()
    assert_equal(after.blocking_refused, 1)
    assert_equal(after.blocking_busy, THREADS)
    assert_equal(after.blocking_queue_depth, lane.queue())

    board.release()
    for i in range(len(calls)):
        assert_equal(await_result(calls[i]), i)
    assert_equal(board.ran(), THREADS + lane.queue())
    assert_equal(len(board.threads()), THREADS)
    _ = calls^
    _ = service^


def test_a_request_whose_lane_is_busy_ends_with_the_answer_busy() raises:
    """A lane of 16 threads, each held, and its 1024 places taken: a
    request's task is answered busy, ends with that error, and its request is
    ended (none in flight). Catches a task that waits on a full lane, or
    holds its request when refused."""
    var service = _service("io-task-busy")
    var lane = service.io_lane()
    var board = Board()
    var io = StepIo()
    var calls = Slab[BlockingCall[HeldJob]].with_capacity(THREADS + lane.queue())
    for i in range(THREADS):
        var held = lane.submit(io, HeldJob(board, i))
        calls.append(held.take_call())
    board.wait_entered(THREADS)
    _await_busy(service, THREADS)
    for i in range(THREADS, THREADS + lane.queue()):
        var taken = lane.submit(io, HeldJob(board, i))
        calls.append(taken.take_call())
    var request = service.admit()
    assert_true(Bool(request))
    var task = service.spawn(RequestTask(request.take(), lane, HeldJob(board, 99)))
    var outcome = task^.join()
    assert_equal(outcome.kind(), OUTCOME_ERR)
    assert_equal(outcome.message(), "tierstore: the I/O lane is busy (io_lane_queue=1024)")
    assert_equal(service.gate().in_flight(), 0)
    board.release()
    for i in range(len(calls)):
        assert_equal(await_result(calls[i]), i)
    _ = calls^
    _ = service^


def test_a_request_runs_its_job_on_the_lane_and_ends_with_it() raises:
    """A request's task hands its job to the lane, parks, and is woken by the
    job's result; its request is counted until then. Catches a task that
    ends its request before its job, or is never woken."""
    var service = _service("io-task")
    var board = Board()
    var request = service.admit()
    var task = service.spawn(RequestTask(request.take(), service.io_lane(), HeldJob(board, 7)))
    board.wait_entered(1)
    assert_equal(service.gate().in_flight(), 1)
    board.release()
    var outcome = task^.join()
    assert_equal(outcome.kind(), OUTCOME_DONE)
    assert_equal(outcome.take_value(), 7)
    assert_equal(service.gate().in_flight(), 0)
    _ = service^


def test_an_error_of_the_runtime_other_than_a_full_queue_is_raised() raises:
    """A runtime whose two registrations are taken, with places left in its
    queue: the third job raises the runtime's own error, not busy. Catches
    every refusal taken for busy."""
    var rt = WorkStealingRuntime[RequestTask, HeldJob](
        WorkStealingConfig(
            blocking_queue=8, blocking_threads=1, max_registrations=2, max_tasks=1, worker_threads=Optional[Int](1)
        )
    )
    var lane = IoLane[HeldJob](rt.blocking_pool(), 1, 8)
    var board = Board()
    var io = StepIo()
    var first = lane.submit(io, HeldJob(board, 1))
    var second = lane.submit(io, HeldJob(board, 2))
    var message = String()
    try:
        _ = lane.submit(io, HeldJob(board, 3))
    except e:
        message = String(e)
    assert_equal(message, "work-stealing runtime: registration limit reached (max_registrations=2)")
    board.release()
    var a = first.take_call()
    var b = second.take_call()
    assert_equal(await_result(a), 1)
    assert_equal(await_result(b), 2)
    var again = String()
    try:
        _ = first.take_call()
    except e:
        again = String(e)
    assert_equal(again, "tierstore: the call of this job was taken already")
    _ = a^
    _ = b^
    _ = rt^


def main() raises:
    test_a_full_io_lane_answers_busy_and_does_not_grow()
    test_a_request_whose_lane_is_busy_ends_with_the_answer_busy()
    test_a_request_runs_its_job_on_the_lane_and_ends_with_it()
    test_an_error_of_the_runtime_other_than_a_full_queue_is_raised()
