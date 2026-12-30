# =============================================================================
# testing.mojo: a store for the tests of this package, and of later steps,
# that fails the ways an S3 endpoint fails after it has read a request.
#
# komira's `FaultStore` fails a call before it reaches the store it wraps.
# `CutStore[S]` models what happens after: it passes every call to the
# `RefinedStore` it wraps, except the ones a test planned:
#
#   keep_cuts(True)          the store keeps a PUT whose body failed or that
#                            was cut, as SeaweedFS does: an object of the
#                            bytes that came (0 for a body that failed before
#                            its first byte), with the PUT's user metadata,
#                            under the PUT's precondition; the PUT raises the
#                            body's error, or the planned one
#   cut_next_put(n, error)   the next put_stream reads `n` bytes of its body,
#                            then raises `error` (kept as above if asked)
#   stall_next_get(n)        the next get_stream gives the sink the first `n`
#                            bytes of the object, then raises STALLED
#   tick(clock, op, ns)      every call of kind `op` moves `clock` on by `ns`
#                            before it runs (a request that takes that long)
#
# It also records what each write that reached it named as its request's
# `Content-Type` (`content_types`): the PutOptions of every put_stream and
# create_upload, in the order they came, whether or not the call then failed.
#
# Its `head` raises a miss as `StoreError[NOT_FOUND]`, as komira's S3 store
# does (objectstore_s3's HeadObject); the in-memory store's `head` raises it
# as text that names no kind, and the upstream reads kinds.
#
# `clone()` shares the plan, so a test keeps a handle on the store the
# upstream holds. Nothing in production builds it.
# =============================================================================

from std.memory import ArcPointer

from clock import ManualClock
from objectstore import (
    ChunkSink,
    ChunkSource,
    CompletedPart,
    GetRange,
    ListCursor,
    ListPage,
    ObjectMeta,
    Path,
    PutOptions,
    RefinedStore,
    STORE_OP_ABORT_UPLOAD,
    STORE_OP_COMPLETE_UPLOAD,
    STORE_OP_COPY,
    STORE_OP_CREATE_UPLOAD,
    STORE_OP_DELETE,
    STORE_OP_DELETE_IF_MATCH,
    STORE_OP_GET,
    STORE_OP_HEAD,
    STORE_OP_LIST,
    STORE_OP_PUT,
    STORE_OP_UPLOAD_PART,
    StoreError,
    UploadId,
    WritePrecondition,
)
from objectstore.store import CloneableConditionalWriteStore, ConditionalWriteStore, ObjectStore
from objectstore.types import CoalescePolicy, ListResult


struct Held(ChunkSource, Movable):
    """A body of the bytes it holds."""

    var data: List[UInt8]
    var at: Int

    def __init__(out self, var data: List[UInt8]):
        self.data = data^
        self.at = 0

    def read_chunk[o: Origin[mut=True]](mut self, dst: Span[UInt8, o]) raises -> Int:
        var n = min(len(dst), len(self.data) - self.at)
        for i in range(n):
            dst[i] = self.data[self.at + i]
        self.at += n
        return n


struct Failing(ChunkSource, Movable):
    """A body that gives `data` and then raises, as the client of an upload
    that went away."""

    var data: List[UInt8]
    var at: Int

    def __init__(out self, var data: List[UInt8]):
        self.data = data^
        self.at = 0

    def read_chunk[o: Origin[mut=True]](mut self, dst: Span[UInt8, o]) raises -> Int:
        if self.at == len(self.data):
            raise Error("the client went away")
        var n = min(len(dst), len(self.data) - self.at)
        for i in range(n):
            dst[i] = self.data[self.at + i]
        self.at += n
        return n


struct Collected(ChunkSink, Movable):
    """A sink that keeps what it is given."""

    var bytes: List[UInt8]

    def __init__(out self):
        self.bytes = List[UInt8]()

    def take_chunk[o: Origin](mut self, chunk: Span[UInt8, o]) raises:
        self.bytes.extend(chunk)


def bytes_of(n: Int, seed: Int = 0) -> List[UInt8]:
    """`n` bytes that differ from one place to the next."""
    var out = List[UInt8](capacity=n)
    for i in range(n):
        out.append(UInt8((i * 7 + seed) & 0xFF))
    return out^


@fieldwise_init
struct _PutCut(Copyable, Movable):
    var after: Int
    var error: StoreError


struct _CutPlan(Movable):
    var keep_cuts: Bool
    var put_cuts: List[_PutCut]
    var get_stalls: List[Int]
    var clock: Optional[ManualClock]
    var tick_op: UInt8
    var tick_ns: UInt64
    # The kind (STORE_OP_PUT or STORE_OP_CREATE_UPLOAD) and the Content-Type
    # ("" for none) of each write that reached the store, in order.
    var sent_ops: List[UInt8]
    var sent_types: List[String]

    def __init__(out self):
        self.keep_cuts = False
        self.put_cuts = List[_PutCut]()
        self.get_stalls = List[Int]()
        self.clock = Optional[ManualClock]()
        self.tick_op = UInt8(0)
        self.tick_ns = 0
        self.sent_ops = List[UInt8]()
        self.sent_types = List[String]()


struct CutStore[S: RefinedStore](
    CloneableConditionalWriteStore,
    ConditionalWriteStore,
    ObjectStore,
    RefinedStore,
    Movable,
    Deinitable,
):
    """The wrapped store, failing as the test planned (module header)."""

    var _inner: Self.S
    var _plan: ArcPointer[_CutPlan]

    def __init__(out self, var inner: Self.S):
        self._inner = inner^
        self._plan = ArcPointer[_CutPlan](_CutPlan())

    def __init__(out self, var inner: Self.S, var plan: ArcPointer[_CutPlan]):
        self._inner = inner^
        self._plan = plan^

    def clone(self) -> Self:
        """A handle over a clone of the wrapped store, sharing the plan."""
        return Self(self._inner.clone(), self._plan.copy())

    # ---- The plan ----

    def keep_cuts(self, keep: Bool):
        """Whether a PUT that got no whole body or no answer is kept."""
        self._plan[].keep_cuts = keep

    def cut_next_put(self, after: Int, error: StoreError):
        """The next put_stream reads `after` bytes, then raises `error`."""
        self._plan[].put_cuts.append(_PutCut(after, error.copy()))

    def stall_next_get(self, after: Int):
        """The next get_stream gives `after` bytes, then raises STALLED."""
        self._plan[].get_stalls.append(after)

    def tick(self, clock: ManualClock, op: UInt8, ns: UInt64):
        """Every call of kind `op` moves `clock` on by `ns` before it runs."""
        self._plan[].clock = Optional[ManualClock](clock.copy())
        self._plan[].tick_op = op
        self._plan[].tick_ns = ns

    def content_types(self, op: UInt8) -> List[String]:
        """The `Content-Type` each call of kind `op` (STORE_OP_PUT for
        put_stream, STORE_OP_CREATE_UPLOAD for create_upload) that reached
        the store named in its PutOptions, in order; "" for one that named
        none."""
        ref plan = self._plan[]
        var out = List[String]()
        for i in range(len(plan.sent_ops)):
            if plan.sent_ops[i] == op:
                out.append(plan.sent_types[i])
        return out^

    def _enter(self, op: UInt8):
        ref plan = self._plan[]
        if plan.clock and plan.tick_op == op:
            plan.clock.value().advance_ns(plan.tick_ns)

    def _sent(self, op: UInt8, opts: PutOptions):
        """Record the `Content-Type` a write of kind `op` named."""
        ref plan = self._plan[]
        plan.sent_ops.append(op)
        plan.sent_types.append(opts.content_type.value().text() if opts.content_type else String())

    # ---- ObjectStore ----

    def head(self, path: Path) raises -> ObjectMeta:
        self._enter(STORE_OP_HEAD)
        try:
            return self._inner.head(path)
        except e:
            var message = String(e)
            if StoreError.kind_of(message) == 0:
                message = String(StoreError.not_found(message).to_error())
            raise Error(message)

    def list_with_delimiter(self, prefix: Path) raises -> ListResult:
        self._enter(STORE_OP_LIST)
        return self._inner.list_with_delimiter(prefix)

    def coalesce_policy(self) -> CoalescePolicy:
        return self._inner.coalesce_policy()

    # ---- ConditionalWriteStore ----

    def conditional_put(self, path: Path, bytes: List[UInt8], precond: WritePrecondition) raises -> ObjectMeta:
        self._enter(STORE_OP_PUT)
        return self._inner.conditional_put(path, bytes, precond)

    def compare_and_swap(self, path: Path, bytes: List[UInt8], expected_version: String) raises -> ObjectMeta:
        self._enter(STORE_OP_PUT)
        return self._inner.compare_and_swap(path, bytes, expected_version)

    def put(self, path: Path, bytes: List[UInt8]) raises -> ObjectMeta:
        self._enter(STORE_OP_PUT)
        return self._inner.put(path, bytes)

    def get_range(self, path: Path, start: Int64, length: Int64) raises -> List[UInt8]:
        self._enter(STORE_OP_GET)
        return self._inner.get_range(path, start, length)

    def get(self, path: Path) raises -> List[UInt8]:
        self._enter(STORE_OP_GET)
        return self._inner.get(path)

    def delete(self, path: Path) raises -> None:
        self._enter(STORE_OP_DELETE)
        self._inner.delete(path)

    # ---- Refining verbs ----

    def get_stream[K: ChunkSink](
        self, path: Path, byte_range: Optional[GetRange], chunk_bytes: Int, mut sink: K
    ) raises -> ObjectMeta:
        self._enter(STORE_OP_GET)
        ref plan = self._plan[]
        if len(plan.get_stalls) == 0:
            return self._inner.get_stream(path, byte_range, chunk_bytes, sink)
        var after = plan.get_stalls.pop(0)
        var whole = Collected()
        _ = self._inner.get_stream(path, byte_range, chunk_bytes, whole)
        sink.take_chunk(Span(whole.bytes)[: min(after, len(whole.bytes))])
        raise StoreError.stalled(String("GetObject ", path.raw(), ": no more of the answer came (CutStore)")).to_error()

    def put_stream[B: ChunkSource](
        self,
        path: Path,
        precond: WritePrecondition,
        chunk_bytes: Int,
        mut body: B,
        opts: PutOptions = PutOptions(),
    ) raises -> ObjectMeta:
        self._enter(STORE_OP_PUT)
        self._sent(STORE_OP_PUT, opts)
        ref plan = self._plan[]
        var cut = Optional[_PutCut]()
        if len(plan.put_cuts) > 0:
            cut = Optional[_PutCut](plan.put_cuts.pop(0))
        if not cut and not plan.keep_cuts:
            return self._inner.put_stream(path, precond, chunk_bytes, body, opts)
        var got = List[UInt8]()
        var failed = Optional[String]()
        var buf = List[UInt8](length=chunk_bytes, fill=UInt8(0))
        try:
            while not cut or len(got) < cut.value().after:
                var limit = chunk_bytes
                if cut:
                    limit = min(chunk_bytes, cut.value().after - len(got))
                var n = body.read_chunk(Span(buf)[:limit])
                if n == 0:
                    break
                got.extend(Span(buf)[:n])
        except e:
            failed = Optional[String](String(e))
        if not cut and not failed:
            var whole = Held(got^)
            return self._inner.put_stream(path, precond, chunk_bytes, whole, opts)
        if plan.keep_cuts:
            var kept = Held(got^)
            try:
                _ = self._inner.put_stream(path, precond, chunk_bytes, kept, opts)
            except:
                pass  # the store refused it under its precondition: the key is as it was
        if failed:
            raise Error(failed.value())
        raise cut.value().error.to_error()

    def list_page(self, prefix: Path, start: Optional[ListCursor], max_keys: Int) raises -> ListPage:
        self._enter(STORE_OP_LIST)
        return self._inner.list_page(prefix, start, max_keys)

    def delete_if_match(self, path: Path, etag: String) raises:
        self._enter(STORE_OP_DELETE_IF_MATCH)
        self._inner.delete_if_match(path, etag)

    def create_upload(self, path: Path, opts: PutOptions = PutOptions()) raises -> UploadId:
        self._enter(STORE_OP_CREATE_UPLOAD)
        self._sent(STORE_OP_CREATE_UPLOAD, opts)
        return self._inner.create_upload(path, opts)

    def upload_part[B: ChunkSource](
        self, path: Path, upload: UploadId, number: Int, chunk_bytes: Int, mut body: B
    ) raises -> String:
        self._enter(STORE_OP_UPLOAD_PART)
        return self._inner.upload_part(path, upload, number, chunk_bytes, body)

    def complete_upload(
        self, path: Path, upload: UploadId, parts: List[CompletedPart], precond: WritePrecondition
    ) raises -> ObjectMeta:
        self._enter(STORE_OP_COMPLETE_UPLOAD)
        return self._inner.complete_upload(path, upload, parts, precond)

    def abort_upload(self, path: Path, upload: UploadId) raises:
        self._enter(STORE_OP_ABORT_UPLOAD)
        self._inner.abort_upload(path, upload)

    def copy_object(self, source: Path, source_etag: String, dest: Path) raises -> ObjectMeta:
        self._enter(STORE_OP_COPY)
        return self._inner.copy_object(source, source_etag, dest)
