# =============================================================================
# test_cached.mojo: the front's reads through the node's cache (cached.mojo):
# the range a GET selects, the streaming of a range of a cache file, the
# prefixes a node file caches, and a store started with a fill, over komira's
# in-memory store (the front's upstream and the fill's share it).
# =============================================================================

from std.os import makedirs
from std.testing import assert_equal, assert_false, assert_true

from clock import ManualClock, MonotonicClock
from containers.slab import Slab
from objectstore import (
    GetRange,
    Path,
    STORE_ERR_MALFORMED,
    STORE_ERR_NOT_FOUND,
    STORE_ERR_TRANSPORT,
    SharedInMemoryConditionalStore,
    StoreError,
)
from objectstore.refined_store import ChunkSink
from runtime_paths import test_tmpdir
from tierstore_config import RunFlags, load_checked
from tierstore_fill import FillService
from tierstore_fill.testing import Endpoint, small_config
from tierstore_front import PIECE_BYTES, CachedReads, FrontStore, cached_prefixes, range_of, stream_range
from tierstore_front.testing import MemoryEndpoint, MemoryUpstream, memory_endpoint
from tierstore_service.testing import node_file, node_host
from tierstore_upstream import Collected, CutStore, Upstream, UpstreamTuning, bytes_of

comptime FillUpstream = Upstream[Endpoint, MonotonicClock]
comptime Fill = FillService[Endpoint, MonotonicClock]
comptime Store = FrontStore[MemoryEndpoint, ManualClock]


def _fill(mem: SharedInMemoryConditionalStore, name: String) raises -> Fill:
    """A fill of three upstreams over `mem`, its cache under the test's
    scratch directory `name`."""
    var dir = String(test_tmpdir(), "/", name)
    makedirs(dir, exist_ok=True)
    var endpoint = Endpoint(CutStore[SharedInMemoryConditionalStore](mem.clone()))
    var upstreams = Slab[FillUpstream](capacity=3)
    for i in range(3):
        var endpoints = Slab[Endpoint]()
        endpoints.append(endpoint.clone())
        upstreams.append(FillUpstream(endpoints^, MonotonicClock(), UpstreamTuning(seed=UInt64(i + 1))))
    return Fill.start(dir, upstreams^, small_config(60_000), MonotonicClock())


def _cas() -> List[String]:
    var prefixes = List[String]()
    prefixes.append(String("cas/"))
    return prefixes^


def _store(mem: SharedInMemoryConditionalStore, fill: Fill) raises -> Store:
    """A front's store over `mem` that reads `cas/` through `fill`."""
    var endpoints = Slab[MemoryEndpoint]()
    endpoints.append(memory_endpoint(mem))
    return Store(
        MemoryUpstream(endpoints^, ManualClock(), UpstreamTuning(seed=1)),
        Optional[CachedReads](CachedReads(fill.client(), _cas())),
    )


def _range(byte_range: Optional[GetRange], size: UInt64) -> String:
    var r = range_of(byte_range, size)
    return String(r.start, "+", r.length)


def _slice(bytes: List[UInt8], start: Int, end: Int) -> List[UInt8]:
    var out = List[UInt8]()
    for i in range(start, end):
        out.append(bytes[i])
    return out^


struct _Pieces(ChunkSink, Movable):
    """A sink that keeps the bytes and the size of each piece."""

    var bytes: List[UInt8]
    var sizes: List[Int]

    def __init__(out self):
        self.bytes = List[UInt8]()
        self.sizes = List[Int]()

    def take_chunk[o: Origin](mut self, chunk: Span[UInt8, o]) raises:
        self.bytes.extend(chunk)
        self.sizes.append(len(chunk))


def _write(path: String, bytes: List[UInt8]) raises:
    with open(path, "w") as f:
        f.write_bytes(Span(bytes))


def test_the_range_a_get_selects_is_the_one_s3_selects() raises:
    """Of an object of 10 bytes: none is all of it; a bounded range is
    closed-open and cut at the end; an offset runs to the end; a suffix is the
    last bytes, all of them when it is longer; a start at or past the end and
    an empty bounded range select none. Catches: an end read as inclusive, a
    range past the end not cut, a suffix longer than the object that wraps."""
    assert_equal(_range(None, 10), "0+10")
    assert_equal(_range(GetRange.bounded(2, 5), 10), "2+3")
    assert_equal(_range(GetRange.bounded(2, 50), 10), "2+8")
    assert_equal(_range(GetRange.offset(4), 10), "4+6")
    assert_equal(_range(GetRange.suffix(3), 10), "7+3")
    assert_equal(_range(GetRange.suffix(30), 10), "0+10")
    assert_equal(_range(GetRange.suffix(10), 10), "0+10")
    assert_equal(_range(GetRange.offset(10), 10), "10+0")
    assert_equal(_range(GetRange.bounded(12, 20), 10), "10+0")
    assert_equal(_range(GetRange.bounded(3, 3), 10), "3+0")
    assert_equal(_range(None, 0), "0+0")


def test_a_range_of_a_cache_file_comes_in_pieces_of_at_most_a_mebibyte() raises:
    """Two mebibytes and 50 bytes from offset 10 of a file of two mebibytes
    and 100 bytes come as two whole pieces and one of 50, and are the file's
    bytes. Catches: a read of the whole range at once, an offset not sought,
    a last piece read past the range."""
    var dir = String(test_tmpdir(), "/front-cached-pieces")
    makedirs(dir, exist_ok=True)
    var path = String(dir, "/f.pack")
    var data = bytes_of(2 * PIECE_BYTES + 100, 3)
    _write(path, data)
    var sink = _Pieces()
    stream_range(path, 10, UInt64(2 * PIECE_BYTES + 50), sink)
    assert_equal(len(sink.sizes), 3)
    assert_equal(sink.sizes[0], PIECE_BYTES)
    assert_equal(sink.sizes[1], PIECE_BYTES)
    assert_equal(sink.sizes[2], 50)
    assert_true(sink.bytes == _slice(data, 10, 2 * PIECE_BYTES + 60))


def test_a_cache_file_shorter_than_its_range_is_malformed_by_name() raises:
    """Ten bytes from offset 2 of a file of 5 bytes give the 3 it has, then
    raise MALFORMED naming the file and the 7 bytes it lacks. Catches: a
    short file served as a short body with no error, or a read that loops on
    an end of file."""
    var dir = String(test_tmpdir(), "/front-cached-short")
    makedirs(dir, exist_ok=True)
    var path = String(dir, "/f.pack")
    _write(path, bytes_of(5))
    var sink = _Pieces()
    var said = String()
    try:
        stream_range(path, 2, 10, sink)
    except e:
        said = String(e)
    assert_equal(len(sink.bytes), 3)
    assert_equal(Int(StoreError.kind_of(said)), Int(STORE_ERR_MALFORMED), said)
    assert_true(
        String("the cache file ", path, " ends 7 bytes before the range it holds") in said, said
    )


def test_the_cached_prefixes_are_the_policies_that_cache_in_file_order() raises:
    """A file of three policies, `cas/` cached, `` not and `keep/` cached,
    caches `cas/` and `keep/` in that order. Catches: a policy with
    `cache = false` taken, or the file's order lost."""
    var file = node_file("front-cached-prefixes")
    var text = String()
    with open(file, "r") as f:
        text = f.read()
    var policies = String(
        '[[policy]]\nprefix = "cas/"\ncache = true\n\n',
        '[[policy]]\nprefix = ""\ncache = false\n\n',
        '[[policy]]\nprefix = "keep/"\ncache = true\n',
    )
    var old = String('[[policy]]\nprefix = ""\ncache = true\n')
    assert_true(old in text)
    with open(file, "w") as f:
        f.write(text.replace(old, policies))
    var settings = load_checked(file, node_host(file).facts, RunFlags.none()).settings.copy()
    var prefixes = cached_prefixes(settings)
    assert_equal(len(prefixes), 2)
    assert_equal(prefixes[0], "cas/")
    assert_equal(prefixes[1], "keep/")


def test_a_cached_get_fills_once_and_streams_the_bytes_it_selects() raises:
    """A GET of 100 bytes of a `cas/` object is answered with those bytes and
    the object's head; the same GET again reaches the store for its head
    alone; an empty range asks the fill for nothing; a key outside `cas/`
    passes through to the upstream. Catches: a cached GET that never reaches
    the fill, a fill asked again for what the cache holds, a range served
    from the wrong offset, a key outside the cache taken into it."""
    var mem = SharedInMemoryConditionalStore()
    var body = bytes_of(3000, 5)
    _ = mem.put(Path.parse("cas/obj"), body)
    _ = mem.put(Path.parse("tools/x"), bytes_of(40, 9))
    var fill = _fill(mem, "front-cached-get")
    var store = _store(mem, fill)
    var sink = Collected()
    var meta = store.get_stream(Path.parse("cas/obj"), GetRange.bounded(100, 200), 65536, sink)
    assert_equal(Int(meta.size), 3000)
    assert_true(sink.bytes == _slice(body, 100, 200))
    var gets = mem.n_get()
    var heads = mem.n_head()
    var again = Collected()
    _ = store.get_stream(Path.parse("cas/obj"), GetRange.bounded(100, 200), 65536, again)
    assert_true(again.bytes == _slice(body, 100, 200))
    assert_equal(mem.n_get(), gets)
    assert_equal(mem.n_head(), heads + 1)
    var empty = Collected()
    _ = store.get_stream(Path.parse("cas/obj"), GetRange.bounded(5, 5), 65536, empty)
    assert_equal(len(empty.bytes), 0)
    assert_equal(mem.n_get(), gets)
    var passed = Collected()
    _ = store.get_stream(Path.parse("tools/x"), None, 65536, passed)
    assert_true(passed.bytes == bytes_of(40, 9))
    assert_equal(mem.n_get(), gets + 1)
    fill^.stop()


def test_a_miss_of_the_fill_is_not_found_and_another_failure_is_transport() raises:
    """A read of a `cas/` key the store does not have is NOT_FOUND naming the
    key; a read through a fill that is stopped is a TRANSPORT error with the
    fill's words. Catches: a miss answered 500 (an agent would retry it), or
    a failure of the fill answered as a miss."""
    var mem = SharedInMemoryConditionalStore()
    var fill = _fill(mem, "front-cached-miss")
    var reads = CachedReads(fill.client(), _cas())
    assert_true(reads.covers("cas/x"))
    assert_false(reads.covers("tools/x"))
    assert_false(reads.covers("ca"))
    var said = String()
    var sink = Collected()
    try:
        reads.read("cas/none", range_of(None, 10), sink)
    except e:
        said = String(e)
    assert_equal(Int(StoreError.kind_of(said)), Int(STORE_ERR_NOT_FOUND), said)
    assert_true("key cas/none: " in said, said)
    fill^.stop()
    said = String()
    try:
        reads.read("cas/none", range_of(None, 10), sink)
    except e:
        said = String(e)
    assert_equal(Int(StoreError.kind_of(said)), Int(STORE_ERR_TRANSPORT), said)
    assert_true("FillError: " in said, said)
    assert_equal(len(sink.bytes), 0)


def main() raises:
    test_the_range_a_get_selects_is_the_one_s3_selects()
    test_a_range_of_a_cache_file_comes_in_pieces_of_at_most_a_mebibyte()
    test_a_cache_file_shorter_than_its_range_is_malformed_by_name()
    test_the_cached_prefixes_are_the_policies_that_cache_in_file_order()
    test_a_cached_get_fills_once_and_streams_the_bytes_it_selects()
    test_a_miss_of_the_fill_is_not_found_and_another_failure_is_transport()
