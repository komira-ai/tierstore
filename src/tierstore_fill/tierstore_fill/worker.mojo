# =============================================================================
# worker.mojo: a GET worker thread.
#
# A worker owns one `Upstream` and runs the GETs the engine thread gives it,
# one at a time: the ranged `get_stream` of the object, whose chunks go to
# the engine thread through the GET's link (shared.mojo), each handed over
# whole and waited for until the engine thread has taken it. A GET the engine
# cancels ends at its next chunk: the sink raises, the store stops reading.
#
# komira's `get_stream` has no `If-Match` (the Rust release's part sends the
# object's tag, so no part reads another object than the one LOCATE found).
# The answer to the engine is therefore the generation it asked for, as the
# bytes of the first chunk arrive, and the generation of the store's meta
# (which comes with the end of the body) is checked once the body is read: a
# body of another generation is a failed GET (`precondition failed`, naming
# the generation the object holds), so the engine does not take it for a
# good part. What a part of another object may already have put in a cell
# is caught by the client's SHA-256 check of the range, which is the
# check this fill relies on.
#
# A store error becomes the engine's `UpstreamError` kind: a 404 is `not
# found`, a lost condition `precondition failed`, a throttle `unavailable`
# (retry after 1 s, as the Rust release's 5xx), anything else `transport`
# with the store's words.
# =============================================================================

from std.memory import ArcPointer

from clock import Clock, MonotonicClock
from containers.slab import Slab
from objectstore import (
    ChunkSink,
    GetRange,
    Path,
    RefinedStore,
    STORE_ERR_NOT_FOUND,
    STORE_ERR_PRECONDITION,
    STORE_ERR_THROTTLED,
    StoreError,
)
from async_rt.runtime.named_thread import ThreadBody
from tierstore_fetch import (
    DeviceRef,
    DriveSignals,
    Generation,
    UPSTREAM_NOT_FOUND,
    UPSTREAM_PRECONDITION_FAILED,
    UPSTREAM_TRANSPORT,
    UPSTREAM_UNAVAILABLE,
    UpstreamError,
)
from tierstore_upstream import Upstream

from .generation import generation_of
from .shared import _Failure, _GetLink, _Job, _Shared, _Worker

comptime RETRY_AFTER_MS = UInt64(1_000)
"""How long the engine waits before it asks again after the store throttled
a part (the Rust release's `RETRY_AFTER_MS`)."""
# How long a worker waits for a signal before it looks again (machine time).
comptime _LOOK_NS = UInt64(5_000_000)


def failure_of(text: String) -> _Failure:
    """The failure a store's error text is to the engine (module header)."""
    var kind = StoreError.kind_of(text)
    if kind == STORE_ERR_NOT_FOUND:
        return _Failure(UPSTREAM_NOT_FOUND, text, None)
    if kind == STORE_ERR_PRECONDITION:
        return _Failure(UPSTREAM_PRECONDITION_FAILED, text, None)
    if kind == STORE_ERR_THROTTLED:
        return _Failure(UPSTREAM_UNAVAILABLE, text, None)
    return _Failure(UPSTREAM_TRANSPORT, text, None)


def error_of(key: String, failure: _Failure, device: DeviceRef) -> UpstreamError:
    """The engine's error for a GET of `key` that failed as `failure` says,
    on `device`."""
    if failure.kind == UPSTREAM_NOT_FOUND:
        return UpstreamError.not_found(key, device)
    if failure.kind == UPSTREAM_PRECONDITION_FAILED:
        return UpstreamError.precondition_failed(key, device, failure.actual)
    if failure.kind == UPSTREAM_UNAVAILABLE:
        return UpstreamError.unavailable(key, device, RETRY_AFTER_MS, DriveSignals.none())
    return UpstreamError.transport(key, device, failure.reason)


def check_generation(etag: String, asked: Generation) -> Optional[_Failure]:
    """Why a body whose store meta carries `etag` is not the object of
    generation `asked`: no failure when it is, a transport failure when the
    answer has no ETag (which object its bytes are of cannot be told), a
    precondition failure naming the generation the object holds when it is
    another."""
    if etag.byte_length() == 0:
        return Optional[_Failure](
            _Failure(
                UPSTREAM_TRANSPORT,
                "the store's answer has no ETag: which object its bytes are of cannot be told",
                None,
            )
        )
    var actual = generation_of(etag)
    if actual != asked:
        return Optional[_Failure](
            _Failure(
                UPSTREAM_PRECONDITION_FAILED,
                String("the object holds another generation (", actual, ")"),
                Optional[Generation](actual),
            )
        )
    return None


struct _Sink(ChunkSink, Movable):
    """The sink of one GET: each chunk goes to the engine thread, and the
    store is not read on until it has taken it (module header)."""

    var link: ArcPointer[_GetLink]
    var shared: ArcPointer[_Shared]

    def __init__(out self, link: ArcPointer[_GetLink], shared: ArcPointer[_Shared]):
        self.link = link.copy()
        self.shared = shared.copy()

    def take_chunk[o: Origin](mut self, chunk: Span[UInt8, o]) raises:
        if len(chunk) == 0:
            return
        if not self.link[].hand(chunk):
            raise Error("FillError: the GET was cancelled")
        self.shared[].wake.notify()
        var real = MonotonicClock()
        while not self.link[].is_taken():
            _ = self.link[].cv.wait_until(real, real.now_ns() + _LOOK_NS)
        if self.link[].is_cancelled():
            raise Error("FillError: the GET was cancelled")


struct WorkerBody[S: RefinedStore, C: Clock & Copyable](ThreadBody):
    """A GET worker thread (module header)."""

    var _worker: ArcPointer[_Worker]
    var _shared: ArcPointer[_Shared]
    var _upstream: Upstream[Self.S, Self.C]

    def __init__(
        out self,
        worker: ArcPointer[_Worker],
        shared: ArcPointer[_Shared],
        var upstream: Upstream[Self.S, Self.C],
    ):
        self._worker = worker.copy()
        self._shared = shared.copy()
        self._upstream = upstream^

    def run(mut self) raises:
        var real = MonotonicClock()
        while True:
            var job = self._worker[].take()
            if job:
                self._get(job.take())
            elif self._worker[].is_stopping():
                return
            else:
                _ = self._worker[].cv.wait_until(real, real.now_ns() + _LOOK_NS)

    def _get(mut self, var job: _Job):
        """Runs one GET and tells its link how it ended."""
        var sink = _Sink(job.link, self._shared)
        try:
            var start = Int64(job.offset)
            var range = GetRange.bounded(start, start + Int64(job.length))
            var meta = self._upstream.get_stream(Path.parse(job.key), Optional[GetRange](range), sink)
            var wrong = check_generation(meta.etag, job.generation)
            if wrong:
                job.link[].fail(wrong.take())
            else:
                job.link[].answer()
                job.link[].end()
        except e:
            job.link[].fail(failure_of(String(e)))
        self._shared[].wake.notify()
