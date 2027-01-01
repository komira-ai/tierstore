# =============================================================================
# cached.mojo: the S3 front's reads through the node's cache (step T19a of
# docs/design/mojo-tierstore.md).
#
# `CachedReads` is what a front started with a cache reads through: the
# node's fill (tierstore_fill's `FillClient`) and the prefixes of the node
# file's `[[policy]]` entries with `cache = true` (`cached_prefixes`). A GET of
# a key under one of them (`covers`) is served from the cache: the store asks
# the upstream for the object's head (its size, ETag and the rest of what the
# answer names), the fill for the range the request selects (`range_of`),
# which it fills into the object's entry of `packs-v2/` if the cache does not
# hold it yet, and then streams those bytes from the entry's `.pack` file in
# pieces of `PIECE_BYTES` (`stream_range`). Every other GET, and every other
# verb, passes through to the upstream, as before.
#
# Where it differs from the Rust release: every cached object goes into
# `packs-v2/`, whatever its size (the Rust release keeps an object smaller
# than `whole_fill_limit` whole under `obj/`, which this release does not
# have); the head is asked of the upstream for each GET (the Rust release
# answers it from the entry it holds); a fill that fails is the GET's
# failure (the store's error of a miss is NOT_FOUND, any other the error the
# fill names), with no pass-through in its place.
# =============================================================================

from clock import MonotonicClock
from objectstore import GetRange, StoreError
from objectstore.refined_store import ChunkSink
from tierstore_config import Settings
from tierstore_fill import Fetched, FillClient, FillError

comptime PIECE_BYTES = 1 << 20
"""The most bytes a cached read hands its sink at once."""


def cached_prefixes(settings: Settings) raises -> List[String]:
    """The prefixes of the node file's `[[policy]]` entries with
    `cache = true`, in the file's order."""
    var prefixes = List[String]()
    var i = 0
    while settings.has(String("policy[", i, "].prefix")):
        if settings.flag(String("policy[", i, "].cache")):
            prefixes.append(settings.text(String("policy[", i, "].prefix")))
        i += 1
    return prefixes^


@fieldwise_init
struct ByteRange(Copyable, Movable):
    """The bytes a read selects of an object: `length` from `start`."""

    var start: UInt64
    var length: UInt64


def range_of(byte_range: Optional[GetRange], size: UInt64) -> ByteRange:
    """The bytes `byte_range` selects of an object of `size` bytes: the whole
    object for none; a bounded range or an offset cut at the end; the last
    bytes for a suffix (all of them when it is longer). A start past the end
    selects none."""
    if not byte_range:
        return ByteRange(0, size)
    var r = byte_range.value()
    if r.is_suffix():
        var n = UInt64(r.v0)
        return ByteRange(size - n, n) if n < size else ByteRange(0, size)
    var start = UInt64(r.v0)
    if start >= size:
        return ByteRange(size, 0)
    var end = size
    if r.is_bounded() and UInt64(r.v1) < size:
        end = UInt64(r.v1)
    return ByteRange(start, end - start if end > start else 0)


def stream_range[K: ChunkSink](path: String, offset: UInt64, length: UInt64, mut sink: K) raises:
    """Hands `sink` the `length` bytes at `offset` of the file `path`, in
    pieces of at most `PIECE_BYTES`. Raises a file shorter than that, by
    name."""
    with open(path, "r") as f:
        _ = f.seek(Int(offset))
        var left = length
        while left > 0:
            var want = Int(min(left, UInt64(PIECE_BYTES)))
            var piece = f.read_bytes(want)
            if len(piece) == 0:
                raise StoreError.malformed(
                    String("the cache file ", path, " ends ", left, " bytes before the range it holds")
                ).to_error()
            sink.take_chunk(Span(piece))
            left -= UInt64(len(piece))


@fieldwise_init
struct _Got(Movable):
    var fetched: Optional[Fetched]
    var failure: Optional[FillError]


def _fetched(client: FillClient[MonotonicClock], key: String, selected: ByteRange) -> _Got:
    """The fill's answer to a read of `selected` of `key`, or its failure."""
    try:
        return _Got(Optional[Fetched](client.fetch(key, selected.start, selected.length)), None)
    except e:
        return _Got(None, Optional[FillError](e.copy()))


struct CachedReads(Copyable, Movable):
    """The fill a front reads through, and the prefixes it caches (module
    header)."""

    var client: FillClient[MonotonicClock]
    var prefixes: List[String]

    def __init__(out self, client: FillClient[MonotonicClock], var prefixes: List[String]):
        self.client = client.copy()
        self.prefixes = prefixes^

    def covers(self, key: String) -> Bool:
        """Whether `key` is under a prefix the node caches."""
        for prefix in self.prefixes:
            if key.startswith(prefix):
                return True
        return False

    def read[K: ChunkSink](self, key: String, selected: ByteRange, mut sink: K) raises:
        """Hands `sink` the bytes `selected` of `key` from the cache, filled
        first if it does not hold them. A miss raises NOT_FOUND; another
        failure of the fill raises its words."""
        if selected.length == 0:
            return
        var got = _fetched(self.client, key, selected)
        if got.failure:
            var failure = got.failure.value().copy()
            if failure.is_miss():
                raise StoreError.not_found(String("key ", key, ": ", failure.message)).to_error()
            raise StoreError.transport(String(failure)).to_error()
        var held = got.fetched.value().copy()
        stream_range(held.path, held.offset, held.length, sink)
