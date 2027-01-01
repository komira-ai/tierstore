# =============================================================================
# client.mojo: `FillClient`, what the mount's tree core and the S3 front's
# cached reads call.
#
# A client is a handle on the fill's shared state: its copies are the same
# service, and its calls may run on several threads at once, each blocking
# its own thread until its range is in the cache, the call fails, or
# `fetch_timeout_ms` has passed on the service's clock.
#
# - `span` (the tree core's `PackSpans`): the file `sha256` of `size` bytes
#   is at `offset` of the object `pack` of the upstream (a pack, or a whole
#   object `cas/l/<hex>` at offset 0). The fill puts that range of the object in
#   its entry's `.pack` file, and the client reads the range back and hashes
#   it: only bytes that hash to `sha256` are given (`HeldSpan(<the .pack
#   path>, offset)`), so a store that handed over another object's bytes, or a
#   cell that was written wrongly, is a failure, not a file. The failure is
#   an `Error` of one line, `FillError: ...`.
# - `holds_span` (the cache's `SpanCheck`): always true. The fill is on
#   demand, so a tree whose files are not in the cache yet is still
#   served: its first read fills them. (The cache holds nothing across a
#   restart, so a tree that was marked ready before one is served the same.)
# - `fetch` (the S3 front's cached reads): the range `length` from `offset`
#   of the object `key`, cut at the end of the object, with no digest to
#   check: its `.pack` path, the offset of the range in it, its length and the
#   object's size. A miss (the upstream has no such object) is a
#   `FillError` of kind `FILL_MISS`, which the caller tells from the others
#   (a `NoSuchKey`, not a 5xx).
#
# A call that waited too long gives its range up: the fill goes on for the
# cells already wanted, and a later call finds them.
# =============================================================================

from std.io import RawFileDescriptor
from std.memory import ArcPointer

from clock import Clock, MonotonicClock
from crypto import Sha256
from tierstore_cache import SpanCheck
from tierstore_trees import HeldSpan, PackSpans
from tstr_codec import TreeDigest

from .error import FILL_FAILED, FILL_MISMATCH, FILL_STOPPED, FILL_TIMEOUT, FillError
from .shared import _Shared

comptime _READ_BYTES = 1 << 20
# How long a call waits for its signal before it looks again (machine time).
comptime _SLICE_NS = UInt64(2_000_000)


@fieldwise_init
struct Fetched(Copyable, Movable):
    """Where the bytes `FillClient.fetch` asked for are."""

    var path: String
    """The `.pack` file of the object's entry in the cache."""
    var offset: UInt64
    """The offset of the range in the file (it is the offset in the
    object)."""
    var length: UInt64
    """The bytes of the range, after the cut at the object's end."""
    var object_size: UInt64
    """The object's size."""


@fieldwise_init
struct _Answer(Movable):
    var failure: Optional[FillError]
    var path: String
    var got: UInt64
    var object_size: UInt64


def _hash_of(path: String, offset: UInt64, size: UInt64) raises -> TreeDigest:
    """The SHA-256 of the `size` bytes at `offset` of the file `path`; a file
    that ends before them is refused."""
    var hasher = Sha256()
    var buffer = List[UInt8](length=_READ_BYTES, fill=UInt8(0))
    var left = Int(size)
    with open(path, "r") as file:
        _ = file.seek(Int(offset), 0)
        var reader = RawFileDescriptor(file)
        while left > 0:
            var want = min(left, _READ_BYTES)
            var window = Span(buffer)
            var n = Int(reader.read_bytes(window[:want]))
            if n == 0:
                raise Error(String("the file ends ", left, " bytes before the range does"))
            hasher.update(window[:n])
            left -= n
    var out = List[UInt8](length=32, fill=UInt8(0))
    hasher.finalize_into(Span(out))
    return TreeDigest.from_bytes(Span(out)).value()


struct FillClient[C: Clock & Copyable](Copyable, Movable, PackSpans, SpanCheck):
    """A handle on a `FillService` (module header)."""

    var _shared: ArcPointer[_Shared]
    var _clock: Self.C
    var _timeout_ns: UInt64

    def __init__(out self, shared: ArcPointer[_Shared], clock: Self.C, timeout_ms: UInt64):
        self._shared = shared.copy()
        self._clock = clock.copy()
        self._timeout_ns = timeout_ms * 1_000_000

    def __init__(out self, *, copy: Self):
        self._shared = copy._shared.copy()
        self._clock = copy._clock.copy()
        self._timeout_ns = copy._timeout_ns

    def span(mut self, sha256: TreeDigest, size: UInt64, pack: String, offset: UInt64) raises -> HeldSpan:
        """The `.pack` file and `offset` of the `size` bytes at `offset` of
        the object `pack`, which hash to `sha256` (module header). Raises
        `FillError: ...`."""
        var answer = self._ask(pack, offset, size, False)
        if answer.failure:
            raise Error(answer.failure.value().message)
        var empty = List[UInt8]()
        var got = TreeDigest.of(Span(empty))
        if size > 0:
            try:
                got = _hash_of(answer.path, offset, size)
            except e:
                raise Error(String("FillError: `", pack, "`: the bytes of the range cannot be read back: ", String(e)))
        if not (got == sha256):
            # The node's idea of the object's generation may be old.
            self._shared[].forget(pack)
            raise Error(
                String(
                    "FillError: `", pack, "`: the ", size, " bytes at ", offset, " hash to ", got, ", not the file's ", sha256
                )
            )
        return HeldSpan(answer.path.copy(), offset)

    def holds_span(self, key: String, offset: UInt64, size: UInt64) -> Bool:
        """Always true (module header)."""
        return True

    def fetch(self, key: String, offset: UInt64, length: UInt64) raises FillError -> Fetched:
        """The range `length` bytes from `offset` of the object `key`, cut at
        its end (module header)."""
        var answer = self._ask(key, offset, length, True)
        if answer.failure:
            raise answer.failure.take()
        return Fetched(answer.path.copy(), offset, answer.got, answer.object_size)

    def _ask(self, key: String, offset: UInt64, length: UInt64, cut: Bool) -> _Answer:
        """One call, waited for (module header): the answer of the engine
        thread, or a failure of the wait."""
        var none = _Answer(None, String(), 0, 0)
        if length == 0 and not cut:
            return none^
        # The time is read before the engine thread can see the ask.
        var deadline = self._clock.now_ns() + self._timeout_ns
        var asked = self._shared[].submit(key, offset, length, cut)
        if not asked:
            return _Answer(
                Optional[FillError](FillError(FILL_STOPPED, String("FillError: the fill service is stopped"))),
                String(),
                0,
                0,
            )
        var ask = asked.take()
        # The waits run on the machine's clock, a slice at a time, and the
        # call's deadline is read from the injected one at each look: a
        # test's clock that moves ends the call within one slice, and an
        # answer is looked for at least once a slice.
        var real = MonotonicClock()
        while not ask[].is_done():
            if self._clock.now_ns() >= deadline:
                _ = ask[].finish_failed(
                    FillError(
                        FILL_TIMEOUT,
                        String(
                            "FillError: `", key, "`: the range of ", length, " bytes at ", offset, " was not there in ", self._timeout_ns // 1_000_000, " ms"
                        ),
                    )
                )
                break
            _ = ask[].cv.wait_until(real, real.now_ns() + _SLICE_NS)
        self._shared[].retire(ask[].id)
        # The engine thread drops an answered ask at its next look.
        self._shared[].wake.notify()
        var given = ask[].given()
        if given.kind >= 0:
            return _Answer(
                Optional[FillError](FillError(UInt8(given.kind), given.message.copy())), String(), 0, 0
            )
        return _Answer(None, given.path.copy(), given.got, given.object_size)
