# =============================================================================
# service.mojo: `FillService`, the cache's fill as a running service.
#
# `start` opens the entry store under the cache directory (`packs-v2/`) and
# runs the threads: ONE engine thread that owns the fetch engine, the open
# entries and the budget (core.mojo), and the GET workers, one for each
# upstream but one (the engine thread keeps that one, for HEADs); at least
# one worker, so at least two upstreams. `client()` hands out the handle the
# mount and the S3 front call (client.mojo); `stop` ends the threads.
#
# What the fill does not do in this step:
#   - No journal. A `PackEntry` starts every cell absent at each start, so
#     nothing survives a restart: a range filled before is filled again.
#   - No eviction. The evictor needs a hold on each entry for as long as a
#     reader has it open, and a `HeldSpan` has no release to give back; the
#     cache directory grows until the step that adds the hold.
#   - No digests: the fill's `PackSpec` has none (the objects it fills are
#     checked by the client's SHA-256 of the range).
# =============================================================================

from std.memory import ArcPointer

from async_rt.runtime.named_thread import NamedThread, ThreadBody
from clock import Clock
from containers.slab import Slab
from objectstore import RefinedStore
from tierstore_cache import EntryStore
from tierstore_fetch import FetchEngine
from tierstore_upstream import Upstream

from .budget import FillBudget
from .client import FillClient
from .config import FillConfig
from .core import Core
from .entry import FillEntry
from .error import FILL_STOPPED, FillError
from .shared import _Shared, _Worker
from .worker import WorkerBody


def _unwind[B: ThreadBody](shared: ArcPointer[_Shared], cells: List[ArcPointer[_Worker]], mut threads: Slab[NamedThread[B]]):
    """Undoes a start that failed part way: the service is stopped, every
    worker told to stop, and the threads started so far joined (what they
    raise is not reported: the start's own error is the one raised)."""
    _ = shared[].stop()
    for i in range(len(cells)):
        cells[i][].request_stop()
    while len(threads) > 0:
        var started = threads.take_at(len(threads) - 1)
        try:
            _ = started.join()
        except:
            pass


def _spawn[S: RefinedStore, C: Clock & Copyable](
    worker_name: String,
    engine_name: String,
    shared: ArcPointer[_Shared],
    mut upstreams: Slab[Upstream[S, C]],
    workers: Int,
    var heads: Upstream[S, C],
    var engine: FetchEngine[FillBudget, C, FillEntry],
    var store: EntryStore,
    clock: C,
    tick_ms: UInt64,
    mut cells: List[ArcPointer[_Worker]],
    mut threads: Slab[NamedThread[WorkerBody[S, C]]],
) raises -> NamedThread[Core[S, C]]:
    """Starts the `workers` GET worker threads (named `worker_name` and their
    number, each taking the last of `upstreams`) and then the engine thread
    (named `engine_name`); the threads started before a failure are stopped
    and joined, and the failure is raised."""
    try:
        for i in range(workers):
            var cell = ArcPointer[_Worker](_Worker())
            var body = WorkerBody[S, C](cell, shared, upstreams.take_at(len(upstreams) - 1))
            threads.append(NamedThread[WorkerBody[S, C]](String(worker_name, i), body^))
            cells.append(cell^)
        var core = Core[S, C](shared, engine^, store^, heads^, clock, cells.copy(), tick_ms)
        return NamedThread[Core[S, C]](engine_name, core^)
    except e:
        _unwind(shared, cells, threads)
        raise e^


def _join_all[A: ThreadBody, B: ThreadBody](var engine: NamedThread[A], mut workers: Slab[NamedThread[B]]) raises:
    """Joins the engine thread, then every worker thread, whatever any of
    them raised; the first failure is raised once all are joined."""
    var failure = String()
    try:
        _ = engine.join()
    except e:
        failure = String(e)
    while len(workers) > 0:
        var thread = workers.take_at(len(workers) - 1)
        try:
            _ = thread.join()
        except e:
            if failure.byte_length() == 0:
                failure = String(e)
    if failure.byte_length() > 0:
        raise Error(failure)


struct FillService[S: RefinedStore, C: Clock & Copyable](Movable):
    """The running fill (module header)."""

    var _shared: ArcPointer[_Shared]
    var _workers: List[ArcPointer[_Worker]]
    var _engine: Optional[NamedThread[Core[Self.S, Self.C]]]
    var _threads: Slab[NamedThread[WorkerBody[Self.S, Self.C]]]
    var _clock: Self.C
    var _timeout_ms: UInt64

    def __init__(
        out self,
        shared: ArcPointer[_Shared],
        var workers: List[ArcPointer[_Worker]],
        var engine: NamedThread[Core[Self.S, Self.C]],
        var threads: Slab[NamedThread[WorkerBody[Self.S, Self.C]]],
        clock: Self.C,
        timeout_ms: UInt64,
    ):
        self._shared = shared.copy()
        self._workers = workers^
        self._engine = Optional[NamedThread[Core[Self.S, Self.C]]](engine^)
        self._threads = threads^
        self._clock = clock.copy()
        self._timeout_ms = timeout_ms

    @staticmethod
    def start(
        cache_dir: String, var upstreams: Slab[Upstream[Self.S, Self.C]], config: FillConfig, clock: Self.C
    ) raises -> Self:
        """Starts the fill over `cache_dir` with `upstreams` (at least two:
        one for the engine thread's HEADs, one GET worker for each of the
        others), `config`, and `clock`, which the engine's timers and the
        clients' deadlines are read from (the threads wait on the machine's
        clock, a slice at a time, and look at `clock` after each). The GETs in flight at once are the budget
        `max_concurrent_fills`, never more than the workers. Raises when the
        entry store cannot be made, the engine cannot be built, or a thread
        cannot be started (the threads started before it are stopped)."""
        if len(upstreams) < 2:
            raise Error(
                String(
                    "FillError: the fill needs at least two upstreams, one for its HEADs and one for its GETs, ",
                    len(upstreams),
                    " given",
                )
            )
        var store = EntryStore(cache_dir)
        var workers = len(upstreams) - 1
        var budget = FillBudget(min(max(config.max_concurrent_fills, 1), workers))
        var engine = FetchEngine[FillBudget, Self.C, FillEntry](budget^, clock.copy(), config.engine_config())
        var shared = ArcPointer[_Shared](_Shared())
        var heads = upstreams.take_at(len(upstreams) - 1)
        var cells = List[ArcPointer[_Worker]]()
        var threads = Slab[NamedThread[WorkerBody[Self.S, Self.C]]](capacity=workers)
        var thread = _spawn(
            String("fill-get-"),
            String("fill-engine"),
            shared,
            upstreams,
            workers,
            heads^,
            engine^,
            store^,
            clock,
            max(config.tick_ms, UInt64(1)),
            cells,
            threads,
        )
        return Self(shared, cells^, thread^, threads^, clock, max(config.fetch_timeout_ms, UInt64(1)))

    def client(self) -> FillClient[Self.C]:
        """A handle for the calls of the mount and the S3 front; its copies
        are the same handle."""
        return FillClient[Self.C](self._shared, self._clock, self._timeout_ms)

    def stop(var self) raises:
        """Ends the threads: every call that waits is answered `FillError:
        the fill service is stopped`, the GETs are cancelled at their next
        chunk, and the threads are joined (a GET blocked inside the store
        is waited for). A call made after this is refused. The first
        failure of a thread, if any, is raised once all are joined."""
        var asks = self._shared[].stop()
        for i in range(len(asks)):
            _ = asks[i][].finish_failed(FillError(FILL_STOPPED, String("FillError: the fill service is stopped")))
        self._shared[].wake.notify()
        for i in range(len(self._workers)):
            self._workers[i][].request_stop()
        _join_all(self._engine.take(), self._threads)
