# =============================================================================
# load.mojo: the jobs of the shared-host measurement, threads that spin.
#
# Each spinner sets its own nice value (`setpriority` acts on the calling
# thread) and confines itself to the jobs' CPUs, says it is ready, and then
# computes until it is told to stop: a runnable thread that never sleeps, as a
# compile is. `Load.start` returns once every spinner is ready, so the reads
# begin with every job core busy, or raises the first spinner's failure once
# every one has either started or failed. `stop` tells them to stop and joins
# them; dropping a `Load` tells them to stop too, so no spinner outlives a
# run that failed.
# =============================================================================

from std.memory import ArcPointer

from async_rt.runtime.named_thread import NamedThread, ThreadBody
from async_rt.runtime.wake_primitives import cpu_pause
from atomic_alias import AtomicI32
from containers.slab import Slab
from host_probe.cpu_topology import confine_current_thread_to
from libc.process_calls import setpriority

from .plan import ArmPlan

comptime _ROUND = 4096
"""The steps a spinner computes between two looks at the stop word."""


struct _Board(Movable):
    """What the spinners of one load share."""

    var stop: AtomicI32
    var ready: AtomicI32
    var failed: AtomicI32

    def __init__(out self):
        self.stop = AtomicI32(Int32(0))
        self.ready = AtomicI32(Int32(0))
        self.failed = AtomicI32(Int32(0))


struct _Spinner(ThreadBody):
    """One spinner: the CPUs it runs on, its nice value, why it could not
    start (empty when it did) and what it computed."""

    var board: ArcPointer[_Board]
    var cpus: List[Int]
    var nice: Int
    var failure: String
    var value: UInt64

    def __init__(out self, board: ArcPointer[_Board], cpus: List[Int], nice: Int):
        self.board = ArcPointer[_Board](copy=board)
        self.cpus = cpus.copy()
        self.nice = nice
        self.failure = String()
        self.value = 1

    def run(mut self) raises:
        try:
            setpriority(self.nice)
        except e:
            self.failure = String(e)
            _ = self.board[].failed.fetch_add(Int32(1))
            return
        if not confine_current_thread_to(self.cpus):
            self.failure = String("a spinner could not be confined to the CPUs of the jobs")
            _ = self.board[].failed.fetch_add(Int32(1))
            return
        _ = self.board[].ready.fetch_add(Int32(1))
        var x = self.value
        while self.board[].stop.load() == 0:
            for _ in range(_ROUND):
                x = x * 6364136223846793005 + 1442695040888963407
        self.value = x


struct Load(Movable):
    """The spinners of one arm, running."""

    var _board: ArcPointer[_Board]
    var _threads: Slab[NamedThread[_Spinner]]

    def __init__(out self, board: ArcPointer[_Board], var threads: Slab[NamedThread[_Spinner]]):
        self._board = ArcPointer[_Board](copy=board)
        self._threads = threads^

    def __del__(deinit self):
        self._board[].stop.store(Int32(1))

    @staticmethod
    def start(plan: ArmPlan) raises -> Load:
        """Starts `plan.spinners` spinners on `plan.job_cpus` at
        `plan.spinner_nice` and waits for each to be ready. Raises the first
        failure of a spinner, after every one has started or failed; the
        spinners that started are stopped."""
        var board = ArcPointer[_Board](_Board())
        var threads = Slab[NamedThread[_Spinner]].with_capacity(plan.spinners)
        var load = Load(board, threads^)
        for i in range(plan.spinners):
            var body = _Spinner(board, plan.job_cpus, plan.spinner_nice)
            load._threads.append(NamedThread[_Spinner](String("t26-spin-", i), body^))
        while Int(board[].ready.load() + board[].failed.load()) < plan.spinners:
            cpu_pause()
        if board[].failed.load() > 0:
            _ = load._join_all()
        return load^

    def count(self) -> Int:
        """How many spinners were started."""
        return len(self._threads)

    def stop(var self) raises -> Int:
        """Stops every spinner and waits for it; how many there were. Raises
        the first failure of a spinner that could not start, after every one
        has stopped."""
        return self._join_all()

    def _join_all(mut self) raises -> Int:
        self._board[].stop.store(Int32(1))
        var failure = String()
        var stopped = 0
        while True:
            var next = self._threads.pop()
            if not next:
                break
            var thread = next.take()
            var body = thread.join()
            stopped += 1
            if body.failure.byte_length() > 0:
                failure = body.failure
        if failure.byte_length() > 0:
            raise Error(String("shared-host load: ", failure))
        return stopped
