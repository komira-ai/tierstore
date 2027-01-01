# =============================================================================
# core.mojo: the engine thread of the fill.
#
# One thread owns the fetch engine, the open entries of the cache directory,
# the budget (inside the engine) and one upstream, which it keeps for HEADs.
# Everything the engine asks it does here, or hands to a worker:
#
#   OPEN     the entry of `packs-v2/` of the pack (opened once; a second ask
#            of the same pack gets the open entry);
#   LOCATE   the Rust release's `S3Upstream::located` is one HEAD of the key: a
#            404 is a definitive miss, any other failure `locate_failed`; the
#            object's generation is its ETag's (generation.mojo) and the one
#            source is the store's copy of the whole object. Here the HEAD of
#            the ask that named the pack serves its first LOCATE, and a LOCATE
#            of a key the node knows is answered from what it knows, with no
#            HEAD, unless a GET of the key has failed since (then the pack's
#            copy may be gone: a new HEAD, and a different generation is a
#            definitive miss, so the engine does not fill the old pack's
#            entry with the new object's bytes);
#   GET      a job of a worker (worker.mojo), whose chunks the thread takes from
#            the GET's link as the engine wants them (`wants_bytes`);
#   CANCEL   the GET's link is cancelled: its worker stops at its next chunk;
#   VERIFY   none: this fill gives no digests, so the engine asks for none;
#   PUBLISH  the job's bytes written into the entry (`PackEntry.publish`);
#   RECHECK  none: a fill with no journal has no cell to recheck;
#   REPORT   dropped: one node, no peers to tell.
#
# A call of a client (an `_Ask`) is begun here: the object's size and
# generation come from one HEAD, the first time the key is asked; the node
# keeps them (an object that is overwritten in the store is not seen until
# the client's check of a range fails and tells the node to forget the key,
# `_Shared.forget`: the next call names the new object's pack). The pack is
# `PackId(key, PackRoot.etag(generation))`, a `PackSpec` of the object's size
# with no digests, and the ask is a wait of the engine for the range. When the
# wait has its outcome, the ask is answered: the path of the entry's `.pack`
# on ready, a failure otherwise (a lost pack is a miss).
#
# The thread never waits for a GET. It looks at the asks, the links and the
# engine in turn, and when nothing moved it waits for its signal, at most
# `tick` (the engine has no accessor for its next deadline, so the engine is
# polled on a short tick for its timers).
# =============================================================================

from std.collections import Dict
from std.memory import ArcPointer

from async_rt.runtime.named_thread import ThreadBody
from clock import Clock, MonotonicClock
from containers.slab import Slab
from objectstore import Path, RefinedStore, STORE_ERR_NOT_FOUND, StoreError
from tierstore_cache import EntryStore, OpenEntries, PackEntry, PackId
from tierstore_fetch import (
    ACTION_CANCEL,
    ACTION_GET,
    ACTION_LOCATE,
    ACTION_OPEN,
    ACTION_PUBLISH,
    ACTION_REPORT,
    Action,
    ByteRange,
    ClientId,
    DeviceRef,
    DriveSignals,
    FetchEngine,
    Generation,
    Id16,
    JobReader,
    Located,
    Location,
    PackDigests,
    PackSpec,
    Source,
    SOURCE_HOT,
    UPSTREAM_NOT_FOUND,
    UPSTREAM_PRECONDITION_FAILED,
    UPSTREAM_UNAVAILABLE,
    UpstreamError,
    WAIT_EIO,
    WAIT_LOST,
    WaitId,
    WaitOutcome,
)
from tierstore_upstream import Upstream

from .budget import FillBudget
from .entry import FillEntry
from .error import FILL_FAILED, FILL_MISS, FILL_STOPPED, FillError
from .generation import etag_root, generation_of
from .shared import _Ask, _Failure, _GetLink, _Job, _Shared, _Worker
from .worker import error_of



def _device() -> DeviceRef:
    """The one device of the store, as the Rust release's `STORE`."""
    return DeviceRef.hot(0)


# The `kind` of a `_Head`.
comptime _HEAD_FOUND = UInt8(0)
comptime _HEAD_MISS = UInt8(1)
comptime _HEAD_FAILED = UInt8(2)


@fieldwise_init
struct _Known(Copyable, Movable):
    """What a HEAD said of a key: the generation of its object and its
    size."""

    var generation: Generation
    var size: UInt64


struct _Head(Copyable, Movable):
    """The answer of one HEAD."""

    var kind: UInt8
    var known: _Known
    var text: String

    def __init__(out self, kind: UInt8, var known: _Known, var text: String):
        self.kind = kind
        self.known = known^
        self.text = text^


@fieldwise_init
struct _Taken(Copyable, Movable):
    """An ask the engine is waiting for."""

    var ask: ArcPointer[_Ask]
    var pack: PackId
    var wait: WaitId
    var got: UInt64
    var size: UInt64


struct _Live(Copyable, Movable):
    """A GET the engine thread is feeding: its link, the bytes of the chunk
    it is giving the engine and how far."""

    var id: UInt64
    var key: String
    var link: ArcPointer[_GetLink]
    var worker: Int
    var generation: Generation
    var pending: List[UInt8]
    var at: Int
    var answered: Bool
    var finished: Bool

    def __init__(out self, id: UInt64, key: String, link: ArcPointer[_GetLink], worker: Int, generation: Generation):
        self.id = id
        self.key = key
        self.link = link.copy()
        self.worker = worker
        self.generation = generation
        self.pending = List[UInt8]()
        self.at = 0
        self.answered = False
        self.finished = False


struct _Writer(JobReader):
    """Writes a job's bytes as a cell of an entry."""

    var entry: ArcPointer[PackEntry]
    var cell: UInt32
    var ok: Bool
    var why: String

    def __init__(out self, entry: ArcPointer[PackEntry], cell: UInt32):
        self.entry = entry.copy()
        self.cell = cell
        self.ok = False
        self.why = String()

    def read[o: Origin](mut self, bytes: Span[UInt8, o]):
        try:
            self.entry[].publish(self.cell, bytes)
            self.ok = True
        except e:
            self.why = String(e)


struct Core[S: RefinedStore, C: Clock & Copyable](ThreadBody):
    """The engine thread (module header)."""

    var _shared: ArcPointer[_Shared]
    var _engine: FetchEngine[FillBudget, Self.C, FillEntry]
    var _store: EntryStore
    var _open: OpenEntries
    var _heads: Upstream[Self.S, Self.C]
    var _clock: Self.C
    var _workers: List[ArcPointer[_Worker]]
    var _loads: List[Int]
    var _known: Dict[String, _Known]
    var _fresh: Dict[String, _Known]
    var _notes: Dict[String, String]
    var _stale: Dict[String, Bool]
    var _taken: List[_Taken]
    var _live: List[_Live]
    var _tick_ns: UInt64
    var _client: ClientId

    def __init__(
        out self,
        shared: ArcPointer[_Shared],
        var engine: FetchEngine[FillBudget, Self.C, FillEntry],
        var store: EntryStore,
        var heads: Upstream[Self.S, Self.C],
        clock: Self.C,
        var workers: List[ArcPointer[_Worker]],
        tick_ms: UInt64,
    ):
        self._shared = shared.copy()
        self._engine = engine^
        self._store = store^
        self._open = OpenEntries()
        self._heads = heads^
        self._clock = clock.copy()
        self._loads = List[Int](length=len(workers), fill=0)
        self._workers = workers^
        self._known = Dict[String, _Known]()
        self._fresh = Dict[String, _Known]()
        self._notes = Dict[String, String]()
        self._stale = Dict[String, Bool]()
        self._taken = List[_Taken]()
        self._live = List[_Live]()
        self._tick_ns = tick_ms * 1_000_000
        self._client = ClientId(1)

    def run(mut self) raises:
        # The wait for the signal runs on the machine's clock, one tick at a
        # time (the injected clock, which a test holds still, is read for the
        # engine's timers at each poll).
        var real = MonotonicClock()
        while not self._shared[].is_stopping():
            var moved = False
            if self._begin_asks():
                moved = True
            if self._drive_links():
                moved = True
            if self._pump():
                moved = True
            if self._answer_asks():
                moved = True
            if not moved:
                _ = self._shared[].wake.wait_until(real, real.now_ns() + self._tick_ns)
        self._shutdown()

    # ---- the asks ----

    def _begin_asks(mut self) -> Bool:
        var forgotten = self._shared[].take_forgotten()
        for i in range(len(forgotten)):
            _ = self._known.pop(forgotten[i], _Known(Id16.of(0), 0))
        var asks = self._shared[].take_new()
        for i in range(len(asks)):
            self._begin(asks[i])
        return len(asks) > 0

    def _begin(mut self, ask: ArcPointer[_Ask]):
        """Names the ask's pack and starts the engine's wait for its range."""
        if ask[].is_done():
            return
        var key = ask[].key
        _ = self._notes.pop(key, String())
        if key not in self._known:
            var head = self._head(key)
            if head.kind == _HEAD_MISS:
                _ = ask[].finish_failed(FillError(FILL_MISS, String("FillError: `", key, "` is not in the upstream")))
                return
            if head.kind == _HEAD_FAILED:
                _ = ask[].finish_failed(FillError(FILL_FAILED, String("FillError: `", key, "`: ", head.text)))
                return
            self._known[key] = head.known.copy()
            self._fresh[key] = head.known.copy()
        var known = self._known.get(key).value().copy()
        var offset = ask[].offset
        var length = ask[].length
        if ask[].cut:
            length = min(length, known.size - min(offset, known.size))
        elif offset > known.size or length > known.size - offset:
            _ = ask[].finish_failed(
                FillError(
                    FILL_FAILED,
                    String(
                        "FillError: `", key, "`: the range of ", length, " bytes at ", offset, " is past the end of the object (", known.size, " bytes)"
                    ),
                )
            )
            return
        try:
            var pack = PackId(key, etag_root(known.generation))
            if length == 0:
                _ = ask[].finish_ok(self._store.paths_of(pack).data(), 0, known.size)
                return
            var spec = PackSpec(pack.copy(), known.size, Optional[PackDigests]())
            var wait = self._engine.wait(spec, ByteRange(offset, length), self._client)
            self._taken.append(_Taken(ask.copy(), pack^, wait, length, known.size))
        except e:
            _ = ask[].finish_failed(FillError(FILL_FAILED, String("FillError: `", key, "`: ", String(e))))

    def _answer_asks(mut self) -> Bool:
        """Answers the asks whose waits have an outcome, and ends the waits
        of the asks that were answered already (the client gave up, or the
        service stopped)."""
        var moved = False
        var keep = List[_Taken]()
        for i in range(len(self._taken)):
            var t = self._taken[i].copy()
            if t.ask[].is_done():
                self._engine.end_wait(t.wait)
                moved = True
                continue
            var outcome = self._engine.outcome(t.wait)
            if not outcome:
                keep.append(t^)
                continue
            self._engine.end_wait(t.wait)
            self._answer(t, outcome.value())
            moved = True
        self._taken = keep^
        return moved

    def _answer(mut self, t: _Taken, outcome: WaitOutcome):
        var key = t.pack.key
        var note = self._notes.get(key)
        var why = String(": ", note.value()) if note else String()
        if outcome == WaitOutcome.ready():
            _ = t.ask[].finish_ok(self._store.paths_of(t.pack).data(), t.got, t.size)
        elif outcome.kind == WAIT_EIO:
            _ = t.ask[].finish_failed(
                FillError(FILL_FAILED, String("FillError: `", key, "`: the fill failed at cell ", outcome.cell, why))
            )
        else:
            # The pack is lost: the object is gone, or is not the one the node
            # named. What the node knew of the key is forgotten.
            _ = self._known.pop(key, _Known(Id16.of(0), 0))
            if note:
                _ = t.ask[].finish_failed(FillError(FILL_FAILED, String("FillError: `", key, "`", why)))
            else:
                _ = t.ask[].finish_failed(FillError(FILL_MISS, String("FillError: `", key, "` is not in the upstream")))

    # ---- the engine's actions ----

    def _pump(mut self) -> Bool:
        var moved = False
        while True:
            var next = self._engine.poll()
            if not next:
                break
            self._perform(next.take())
            moved = True
        return moved

    def _perform(mut self, a: Action):
        if a.kind == ACTION_OPEN:
            self._open_entry(a)
        elif a.kind == ACTION_LOCATE:
            self._locate(a)
        elif a.kind == ACTION_GET:
            self._start_get(a)
        elif a.kind == ACTION_CANCEL:
            self._cancel_get(a.id)
        elif a.kind == ACTION_PUBLISH:
            self._publish(a)
        elif a.kind == ACTION_REPORT:
            pass

    def _open_entry(mut self, a: Action):
        var pack = a.pack.value().copy()
        var found = self._open.get(pack)
        if found:
            self._engine.opened(a.id, FillEntry(found.value()))
            return
        try:
            var entry = self._open.add(self._store.open(pack, a.size))
            self._engine.opened(a.id, FillEntry(entry))
        except e:
            self._notes[pack.key] = String(e)
            self._engine.open_failed(a.id)

    def _publish(mut self, a: Action):
        var pack = a.pack.value().copy()
        var found = self._open.get(pack)
        var ok = False
        if found:
            var writer = _Writer(found.value(), a.cell)
            self._engine.read_job(a.id, writer)
            ok = writer.ok
            if not ok and writer.why.byte_length() > 0:
                self._notes[pack.key] = writer.why
        self._engine.published(a.id, ok)

    def _head(mut self, key: String) -> _Head:
        """One HEAD of `key` (module header)."""
        try:
            var meta = self._heads.head(Path.parse(key))
            return _Head(
                _HEAD_FOUND, _Known(generation_of(meta.etag), UInt64(max(meta.size, Int64(0)))), String()
            )
        except e:
            var text = String(e)
            var kind = _HEAD_MISS if StoreError.kind_of(text) == STORE_ERR_NOT_FOUND else _HEAD_FAILED
            return _Head(kind, _Known(Id16.of(0), 0), text)

    def _head_for(mut self, key: String) -> _Head:
        """The HEAD an ask made of `key`, if no LOCATE used it yet, else a
        new one."""
        var fresh = self._fresh.get(key)
        if fresh:
            _ = self._fresh.pop(key, _Known(Id16.of(0), 0))
            return _Head(_HEAD_FOUND, fresh.take(), String())
        var known = self._known.get(key)
        if known and not self._stale.pop(key, False):
            return _Head(_HEAD_FOUND, known.take(), String())
        return self._head(key)

    def _locate(mut self, a: Action):
        var key = a.key
        var head = self._head_for(key)
        if head.kind == _HEAD_FAILED:
            self._engine.locate_failed(a.id, UpstreamError.transport(key, _device(), head.text))
            return
        if head.kind == _HEAD_MISS:
            _ = self._known.pop(key, _Known(Id16.of(0), 0))
            self._engine.located(a.id, Located.definitive_miss())
            return
        var known = self._known.get(key)
        if known and known.value().generation != head.known.generation:
            _ = self._known.pop(key, _Known(Id16.of(0), 0))
            self._notes[key] = String("the object was written again in the upstream; ask again")
            self._engine.located(a.id, Located.definitive_miss())
            return
        self._known[key] = head.known.copy()
        var sources = List[Source]()
        sources.append(
            Source(
                _device(), SOURCE_HOT, String("s3"), 0, 0, List[DeviceRef](), ByteRange(0, head.known.size)
            )
        )
        self._engine.located(a.id, Located.found(Location.of(head.known.generation, head.known.size, sources^)))

    # ---- the GETs ----

    def _start_get(mut self, a: Action):
        var request = a.request.value().copy()
        var worker = 0
        for i in range(1, len(self._loads)):
            if self._loads[i] < self._loads[worker]:
                worker = i
        var link = ArcPointer[_GetLink](_GetLink())
        self._workers[worker][].push(
            _Job(a.id, request.key, request.range.offset, request.range.len, request.generation, link)
        )
        self._loads[worker] += 1
        self._live.append(_Live(a.id, request.key, link, worker, request.generation))

    def _cancel_get(mut self, id: UInt64):
        for i in range(len(self._live)):
            if self._live[i].id == id and not self._live[i].finished:
                self._live[i].link[].cancel()
                self._finish(i)
                return

    def _finish(mut self, i: Int):
        self._live[i].finished = True
        self._loads[self._live[i].worker] -= 1

    def _drive_links(mut self) -> Bool:
        """Gives the engine what the workers read: each GET's answer, the
        chunk it can take, its end or its failure."""
        var moved = False
        var any_finished = False
        for i in range(len(self._live)):
            if self._live[i].finished:
                any_finished = True
                continue
            if self._drive(i):
                moved = True
            if self._live[i].finished:
                any_finished = True
        if any_finished:
            var keep = List[_Live]()
            for i in range(len(self._live)):
                if not self._live[i].finished:
                    keep.append(self._live[i].copy())
            self._live = keep^
        return moved

    def _drive(mut self, i: Int) -> Bool:
        var moved = False
        var id = self._live[i].id
        if len(self._live[i].pending) == 0:
            self._live[i].at = 0
        var link = self._live[i].link.copy()
        var seen = link[].collect(self._live[i].pending)
        if seen.answered and not self._live[i].answered:
            self._live[i].answered = True
            self._engine.get_answer(id, self._live[i].generation, DriveSignals.none())
            moved = True
        var took = 1
        while took > 0 and len(self._live[i].pending) > self._live[i].at and self._engine.wants_bytes(id):
            took = self._engine.get_chunk(id, Span(self._live[i].pending)[self._live[i].at :])
            self._live[i].at += took
            if took > 0:
                moved = True
        if len(self._live[i].pending) > 0 and self._live[i].at >= len(self._live[i].pending):
            self._live[i].pending.clear()
            self._live[i].at = 0
            link[].consumed()
            moved = True
        if seen.failure:
            self._stale[self._live[i].key] = True
            var error = error_of(self._live[i].key, seen.failure.value(), _device())
            self._engine.get_failed(id, error)
            self._finish(i)
            return True
        if seen.ended and len(self._live[i].pending) == 0:
            self._engine.get_end(id)
            self._finish(i)
            return True
        return moved

    # ---- the end ----

    def _shutdown(mut self):
        """The service stops: every GET is cancelled, every ask the engine
        was waiting for is answered, and the workers are told to stop."""
        for i in range(len(self._live)):
            self._live[i].link[].cancel()
        self._live.clear()
        for i in range(len(self._taken)):
            _ = self._taken[i].ask[].finish_failed(
                FillError(FILL_STOPPED, String("FillError: the fill service is stopped"))
            )
        self._taken.clear()
        for i in range(len(self._workers)):
            self._workers[i][].request_stop()
