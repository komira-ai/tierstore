# =============================================================================
# test_drain.mojo: the drain of a started service, as the Rust release drains
# (crates/tierstore/src/server/drain_tests.rs): through `server.drain_lb_wait`
# it still takes and serves every request and `/readyz` says draining; then it
# closes its listeners (the kernel refuses a connect) and takes no new
# request; the requests taken before run to their end, and the drain ends with
# the last of them, or at `server.drain_deadline` with those still running
# counted as cut.
#
# The times are a manual clock's: `drain_step` is given them, and `drain`
# reads a `ManualClock` the test moves. No case reads the machine's clock or
# sleeps.
# =============================================================================

from std.collections import Optional
from std.testing import assert_equal, assert_false, assert_true

from async_rt.runtime.named_thread import NamedThread, ThreadBody
from async_rt.runtime.wake_primitives import cpu_pause
from async_rt.work_stealing.task_cell import OUTCOME_DONE
from clock import ManualClock
from tierstore_config import RunFlags

from tierstore_service import (
    DRAIN_ENDED,
    DRAIN_SETTLE,
    DRAIN_WAITING,
    NOT_READY,
    SERVING,
    SETTLED,
    Drained,
    DrainRun,
    RequestGate,
    Service,
    start_service,
)
from tierstore_service.testing import Board, HeldJob, RequestTask, connects, node_file, node_host, port_of

comptime MS: UInt64 = 1_000_000
comptime T0: UInt64 = 5_000 * MS


def _service(name: String, lb_wait: String, deadline: String) raises -> Service[RequestTask, HeldJob]:
    var file = node_file(
        name,
        String('drain_lb_wait = "', lb_wait, '"\ndrain_deadline = "', deadline, '"\nmax_concurrent_reads = 1\n'),
    )
    return start_service[RequestTask, HeldJob](file, node_host(file), RunFlags.none())


def test_drain_finishes_the_running_requests_and_refuses_new_ones() raises:
    """A request runs (its job held on the I/O lane) when the drain begins.
    Through the wait for the load balancer the service is not ready but
    still listens and takes a new request. At the settle it closes its
    listener, so a connect is refused, and takes no new request; the drain
    does not end while the running request runs, and ends with no request
    cut once it has finished with its answer. Catches a drain that cuts a
    running request, one that takes requests after the settle, one that keeps
    listening, and one that stops serving before the wait is over."""
    var service = _service("drain-finish", "1s", "1m")
    var port = port_of(service.addresses()[0])
    assert_true(service.ready())
    var board = Board()
    var running = service.admit()
    var task = service.spawn(RequestTask(running.take(), service.io_lane(), HeldJob(board, 42)))
    board.wait_entered(1)

    service.begin_drain(T0)
    assert_false(service.ready())
    assert_equal(service.gate().phase(), NOT_READY)
    var during = service.admit()
    assert_true(Bool(during))
    _ = during^
    assert_false(Bool(service.drain_step(T0 + 999 * MS)))
    assert_equal(len(service.addresses()), 1)
    assert_true(connects(port))

    assert_false(Bool(service.drain_step(T0 + 1_000 * MS)))
    assert_equal(service.gate().phase(), SETTLED)
    assert_equal(len(service.addresses()), 0)
    assert_false(connects(port))
    assert_false(Bool(service.admit()))
    assert_false(Bool(service.drain_step(T0 + 30_000 * MS)))
    assert_false(task.is_finished())

    board.release()
    var outcome = task^.join()
    assert_equal(outcome.kind(), OUTCOME_DONE)
    assert_equal(outcome.take_value(), 42)
    var drained = service.drain_step(T0 + 30_001 * MS)
    assert_true(Bool(drained))
    assert_equal(drained.value(), Drained(0))
    _ = service^


def test_the_deadline_cuts_the_requests_still_running() raises:
    """Two requests run past the settle: one millisecond before the
    deadline the drain goes on; at the deadline it ends with both counted as
    cut; a step after the end answers the same, with the runtime shut down
    once. Catches a deadline not kept, kept from the start of the drain
    instead of the settle, a cut count of the wrong requests, or an end that
    moves on."""
    var service = _service("drain-cut", "10s", "15m")
    var a = service.admit()
    var b = service.admit()
    service.begin_drain(T0)
    assert_false(Bool(service.drain_step(T0 + 10_000 * MS)))
    assert_false(Bool(service.drain_step(T0 + 10_000 * MS + 15 * 60_000 * MS - 1)))
    var drained = service.drain_step(T0 + 10_000 * MS + 15 * 60_000 * MS)
    assert_true(Bool(drained))
    assert_equal(drained.value(), Drained(2))
    assert_true(drained.value() != Drained(0))
    assert_equal(String(drained.value()), "Drained(abandoned=2)")
    var again = service.drain_step(T0 + 10_000 * MS + 16 * 60_000 * MS)
    assert_equal(again.value(), Drained(2))
    _ = a^
    _ = b^
    _ = service^


def test_a_second_begin_keeps_the_first_drain() raises:
    """The drain moves on the time of its first begin, and a step before any
    begin is refused. Catches a begin that starts the wait again, which would
    hold a node in its drain past its deadline."""
    var service = _service("drain-twice", "1s", "1m")
    var message = String()
    try:
        _ = service.drain_step(T0)
    except e:
        message = String(e)
    assert_equal(message, "tierstore: no drain has begun")
    service.begin_drain(T0)
    service.begin_drain(T0 + 900 * MS)
    var drained = service.drain_step(T0 + 1_000 * MS)
    assert_true(Bool(drained))
    assert_equal(drained.value(), Drained(0))
    _ = service^


def test_the_phases_of_a_gate_and_its_run() raises:
    """A run of a bare gate: begin once, settle once, then the end; a request
    taken in the settle and the steps after the end. Catches a settle answered
    twice (the listeners closed twice), and an end that moves on after it."""
    var gate = RequestGate()
    assert_equal(gate.phase(), SERVING)
    var held = gate.admit()
    var run = DrainRun(gate, 1, 1, T0)
    assert_false(gate.begin())
    assert_equal(run.next_ns(), T0 + MS)
    assert_equal(run.step(T0), DRAIN_WAITING)
    assert_equal(run.step(T0 + MS), DRAIN_SETTLE)
    assert_equal(run.next_ns(), T0 + 2 * MS)
    assert_equal(run.step(T0 + MS), DRAIN_WAITING)
    assert_false(Bool(gate.admit()))
    assert_equal(gate.in_flight(), 1)
    _ = held^
    assert_equal(run.step(T0 + MS), DRAIN_ENDED)
    assert_equal(run.step(T0 + 9 * MS), DRAIN_ENDED)
    assert_equal(run.drained().value(), Drained(0))


def test_waits_past_the_largest_time_stop_there() raises:
    """Waits that would pass the largest time end there instead of wrapping
    round to a time already past. Catches a wrap that settles at once and cuts
    every request."""
    var gate = RequestGate()
    var held = gate.admit()
    var run = DrainRun(gate, UInt64.MAX, UInt64.MAX, T0)
    assert_equal(run.next_ns(), UInt64.MAX)
    assert_equal(run.step(UInt64.MAX - 1), DRAIN_WAITING)
    assert_equal(run.step(UInt64.MAX), DRAIN_SETTLE)
    assert_equal(run.next_ns(), UInt64.MAX)
    assert_equal(run.step(UInt64.MAX), DRAIN_ENDED)
    assert_equal(run.drained().value(), Drained(1))
    _ = held^


def test_a_refused_request_is_never_counted() raises:
    """Once settled, a gate refuses every request without counting it, and a
    second settle changes nothing; the request taken before the settle is
    still counted, and its end is seen. Catches a refused request counted for
    a moment (a drain at its deadline would count it as cut), and a settle
    that shows in the count."""
    var gate = RequestGate()
    var held = gate.admit()
    gate.settle()
    gate.settle()
    assert_equal(gate.phase(), SETTLED)
    for _ in range(3):
        assert_false(Bool(gate.admit()))
    assert_equal(gate.in_flight(), 1)
    gate.wait_for_an_end(0, Int64(0))
    _ = held^
    assert_equal(gate.in_flight(), 0)
    assert_false(Bool(gate.admit()))
    assert_equal(gate.in_flight(), 0)


struct _Drainer(ThreadBody):
    var service: Service[RequestTask, HeldJob]
    var clock: ManualClock
    var drained: Optional[Drained]

    def __init__(out self, var service: Service[RequestTask, HeldJob], clock: ManualClock):
        self.service = service^
        self.clock = clock.copy()
        self.drained = None

    def run(mut self) raises:
        self.drained = self.service.drain(self.clock)


def test_drain_on_a_clock_runs_until_the_last_request_ends() raises:
    """`drain` on a manual clock: it settles only once the clock has passed
    the wait for the load balancer, and ends once the request it waited for
    ends. Catches a drain that reads the machine's clock, or misses the end
    of the last request."""
    var service = _service("drain-clock", "1ms", "1h")
    var gate = service.gate()
    var held = service.admit()
    var clock = ManualClock(T0)
    var thread = NamedThread[_Drainer]("ts-drain", _Drainer(service^, clock))
    while gate.phase() != NOT_READY:
        cpu_pause()
    clock.advance_ns(MS)
    while gate.phase() != SETTLED:
        cpu_pause()
    assert_false(Bool(gate.admit()))
    _ = held^
    var body = thread.join()
    assert_equal(body.drained.value(), Drained(0))


def main() raises:
    test_drain_finishes_the_running_requests_and_refuses_new_ones()
    test_the_deadline_cuts_the_requests_still_running()
    test_a_second_begin_keeps_the_first_drain()
    test_the_phases_of_a_gate_and_its_run()
    test_waits_past_the_largest_time_stop_there()
    test_a_refused_request_is_never_counted()
    test_drain_on_a_clock_runs_until_the_last_request_ends()
