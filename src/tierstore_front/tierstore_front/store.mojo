# =============================================================================
# store.mojo: the store komira's s3_server serves the S3 front from.
#
# `FrontStore[S, C]` is an objectstore `RefinedStore` over the tierstore
# upstream (`tierstore_upstream.Upstream[S, C]`): s3_server turns each S3
# request into calls of its verbs, and each verb passes through to the
# upstream (step T5 of docs/design/mojo-tierstore.md), but for the GETs a
# store started with `CachedReads` serves from the node's cache (below, step
# T19a). On the way it applies the front's one rule of its own, the reserved
# prefixes (reserved.mojo), as the Rust release's S3 front does:
#
#   - every verb on a reserved key, a copy whose source or destination is
#     one among them, raises PERMISSION_DENIED before the upstream is called
#     and before a byte of a body is read; s3_server answers 403 AccessDenied
#     (for DeleteObjects, that key's own error in a 200 answer);
#   - a listing of a reserved prefix is empty, with no call upstream, and a
#     page of any other leaves out the reserved keys it holds, so s3_server
#     never folds one into a common prefix. The page keeps the upstream's
#     cursor: s3_server reads on while a page has one and room is left.
#
# A write needs its length before its first byte goes upstream (the
# upstream sends one PUT, or a multipart upload, by it), and s3_server's
# `put_stream` and `upload_part` name none: the front's handler `declare`s
# the length the request's head states before it hands the request on, and
# the verb takes it. A write with none declared is refused, MALFORMED.
#
# A store started with `CachedReads` (cached.mojo) serves a GET of a key
# under a prefix the node caches from the cache, with the head of the object
# from the upstream; every other verb, and a GET of any other key, passes
# through.
#
# A `FrontStore` and its clones share one upstream and serve one thread: each
# thread of the front (front.mojo) builds its own. The verbs s3_server does
# not call (`list_with_delimiter` and the buffered reads and writes) raise
# NOT_IMPLEMENTED, naming the verb.
# =============================================================================

from std.memory import ArcPointer

from clock import Clock
from objectstore import (
    ChunkSink,
    ChunkSource,
    CompletedPart,
    ContentType,
    GetRange,
    ListCursor,
    ListPage,
    ObjectMeta,
    Path,
    PutOptions,
    RefinedStore,
    StoreError,
    UploadId,
    WritePrecondition,
)
from objectstore.store import CloneableConditionalWriteStore, ConditionalWriteStore, ObjectStore
from objectstore.types import CoalescePolicy, ListResult
from tierstore_upstream import OBJECT_TYPE, Upstream

from .cached import CachedReads, range_of
from .reserved import is_reserved

comptime NONE_DECLARED: Int64 = -1
"""The declared length when the handler declared none."""


struct _Shared[S: RefinedStore, C: Clock](Movable):
    """What a store and its clones share: the upstream, and the length the
    handler declared for the write it hands on."""

    var upstream: Upstream[Self.S, Self.C]
    var declared: Int64
    var cached: Optional[CachedReads]

    def __init__(out self, var upstream: Upstream[Self.S, Self.C], var cached: Optional[CachedReads] = None):
        self.upstream = upstream^
        self.declared = NONE_DECLARED
        self.cached = cached^


def _refused(key: String) -> Error:
    return StoreError.permission_denied(String("key ", key, " is under a reserved prefix")).to_error()


def _check(path: Path) raises:
    if is_reserved(path.raw()):
        raise _refused(path.raw())


def _buffered(verb: String) -> Error:
    return StoreError.not_implemented(String(verb, ": the S3 front serves the streamed verbs alone")).to_error()


def _object_options() raises -> PutOptions:
    """The options of a client's multipart upload: the type every write of
    the upstream names (tierstore_upstream's `OBJECT_TYPE`)."""
    return PutOptions(content_type=ContentType(OBJECT_TYPE))


struct FrontStore[S: RefinedStore, C: Clock](
    CloneableConditionalWriteStore,
    ConditionalWriteStore,
    ObjectStore,
    RefinedStore,
    Movable,
    Deinitable,
):
    """The verbs of s3_server over the upstream, with the reserved prefixes
    out of reach (module header)."""

    var _shared: ArcPointer[_Shared[Self.S, Self.C]]

    def __init__(out self, var upstream: Upstream[Self.S, Self.C], var cached: Optional[CachedReads] = None):
        self._shared = ArcPointer[_Shared[Self.S, Self.C]](_Shared[Self.S, Self.C](upstream^, cached^))

    def __init__(out self, *, shared: ArcPointer[_Shared[Self.S, Self.C]]):
        self._shared = shared.copy()

    def clone(self) -> Self:
        """A handle on the same upstream."""
        return Self(shared=self._shared)

    def declare(self, length: Int64):
        """The length the next write's body has, as its request states it;
        `NONE_DECLARED` when it states none."""
        self._shared[].declared = length

    def run_pending(self) -> Int:
        """Runs the upstream's work that is due (its looks after cut PUTs,
        its aborts, its probes) and gives how many ran."""
        return self._shared[].upstream.run_pending()

    def _take_declared(self, what: String) raises -> Int64:
        var length = self._shared[].declared
        self._shared[].declared = NONE_DECLARED
        if length < 0:
            raise StoreError.malformed(String(what, ": the request states no length of its body")).to_error()
        return length

    # ---- ObjectStore ----

    def head(self, path: Path) raises -> ObjectMeta:
        _check(path)
        return self._shared[].upstream.head(path)

    def list_with_delimiter(self, prefix: Path) raises -> ListResult:
        raise _buffered("list_with_delimiter")

    def coalesce_policy(self) -> CoalescePolicy:
        return CoalescePolicy.default()

    # ---- ConditionalWriteStore ----
    # s3_server writes and reads through the streamed verbs alone; the
    # buffered ones are refused by name (module header).

    def conditional_put(self, path: Path, bytes: List[UInt8], precond: WritePrecondition) raises -> ObjectMeta:
        raise _buffered("conditional_put")

    def compare_and_swap(self, path: Path, bytes: List[UInt8], expected_version: String) raises -> ObjectMeta:
        raise _buffered("compare_and_swap")

    def put(self, path: Path, bytes: List[UInt8]) raises -> ObjectMeta:
        raise _buffered("put")

    def get_range(self, path: Path, start: Int64, length: Int64) raises -> List[UInt8]:
        raise _buffered("get_range")

    def get(self, path: Path) raises -> List[UInt8]:
        raise _buffered("get")

    def delete(self, path: Path) raises -> None:
        _check(path)
        self._shared[].upstream.delete(path)

    # ---- Refining verbs ----

    def get_stream[K: ChunkSink](
        self, path: Path, byte_range: Optional[GetRange], chunk_bytes: Int, mut sink: K
    ) raises -> ObjectMeta:
        """The bytes of `path` that `byte_range` selects, in the upstream's
        own pieces (`chunk_bytes` is the caller's wish; the upstream sets its
        size at its start); for a key the node caches, from the cache, with
        the object's head from the upstream (module header)."""
        _check(path)
        if self._shared[].cached and self._shared[].cached.value().covers(path.raw()):
            var meta = self._shared[].upstream.head(path)
            self._shared[].cached.value().read(path.raw(), range_of(byte_range, UInt64(meta.size)), sink)
            return meta^
        return self._shared[].upstream.get_stream(path, byte_range, sink)

    def put_stream[B: ChunkSource](
        self,
        path: Path,
        precond: WritePrecondition,
        chunk_bytes: Int,
        mut body: B,
        opts: PutOptions = PutOptions(),
    ) raises -> ObjectMeta:
        """A write of the declared length (module header) through the
        upstream, which names its own options."""
        _check(path)
        var length = self._take_declared(String("PUT ", path.raw()))
        return self._shared[].upstream.write(path, length, precond, body)

    def list_page(self, prefix: Path, start: Optional[ListCursor], max_keys: Int) raises -> ListPage:
        """A page of the upstream's listing, without its reserved keys; for a
        reserved prefix, an empty last page (module header)."""
        if is_reserved(prefix.raw()):
            return ListPage(List[ObjectMeta](), Optional[ListCursor]())
        var page = self._shared[].upstream.list_page(prefix, start, max_keys)
        var kept = List[ObjectMeta](capacity=len(page.objects))
        for i in range(len(page.objects)):
            if not is_reserved(page.objects[i].location):
                kept.append(page.objects[i].copy())
        return ListPage(kept^, page.next.copy())

    def delete_if_match(self, path: Path, etag: String) raises:
        _check(path)
        self._shared[].upstream.delete_if_match(path, etag)

    def create_upload(self, path: Path, opts: PutOptions = PutOptions()) raises -> UploadId:
        _check(path)
        return self._shared[].upstream.create_upload(path, _object_options())

    def upload_part[B: ChunkSource](
        self, path: Path, upload: UploadId, number: Int, chunk_bytes: Int, mut body: B
    ) raises -> String:
        _check(path)
        var length = self._take_declared(String("part ", number, " of ", path.raw()))
        return self._shared[].upstream.upload_part(path, upload, number, length, body)

    def complete_upload(
        self, path: Path, upload: UploadId, parts: List[CompletedPart], precond: WritePrecondition
    ) raises -> ObjectMeta:
        _check(path)
        return self._shared[].upstream.complete_upload(path, upload, parts, precond)

    def abort_upload(self, path: Path, upload: UploadId) raises:
        _check(path)
        self._shared[].upstream.abort_upload(path, upload)

    def copy_object(self, source: Path, source_etag: String, dest: Path) raises -> ObjectMeta:
        _check(source)
        _check(dest)
        return self._shared[].upstream.copy_object(source, source_etag, dest)
