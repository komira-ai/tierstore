# =============================================================================
# bodies.mojo: the body of a write and the sink of a read, as the upstream
# hands them to an endpoint's store.
#
# Both wrap the caller's value for the length of one call and count what
# passed. The count is what lets the upstream send a request again after a
# failure that proves the store never saw it: only a request that took no
# byte of its body, or gave no byte to its sink, is sent again, so nothing is
# read twice from a body or given twice to a sink.
#
# `_BodyWindow` also holds a write to the length it declared: a body that ends
# short of it, or goes on past the end of the object, raises, and the store
# keeps nothing of a body that raised (the `ChunkSource` contract).
#
# Both are private to the package's verbs; they borrow the caller's value
# through a `Pointer` of a concrete origin, never past the call.
# =============================================================================

from objectstore import ChunkSink, ChunkSource


struct _BodyWindow[B: ChunkSource, o: MutOrigin](ChunkSource, Movable):
    """The next `length` bytes of the caller's body. With `last`, the body
    must end with them: one byte more raises."""

    var _body: Pointer[Self.B, Self.o]
    var _left: Int64
    var _length: Int64
    var _last: Bool
    var taken: Int64
    """The bytes read from the body so far."""

    def __init__(out self, body: Pointer[Self.B, Self.o], length: Int64, last: Bool):
        self._body = body
        self._left = length
        self._length = length
        self._last = last
        self.taken = 0

    def read_chunk[d: Origin[mut=True]](mut self, dst: Span[UInt8, d]) raises -> Int:
        if self._left == 0:
            if self._last:
                var one = List[UInt8](length=1, fill=UInt8(0))
                if self._body[].read_chunk(Span(one)) > 0:
                    raise Error(
                        String("UpstreamError: the body goes on past the ", self._length, " bytes declared")
                    )
            return 0
        var want = Int(min(Int64(len(dst)), self._left))
        var n = self._body[].read_chunk(dst[:want])
        if n <= 0:
            raise Error(
                String(
                    "UpstreamError: the body ended after ",
                    self.taken,
                    " of the ",
                    self._length,
                    " bytes declared",
                )
            )
        self._left -= Int64(n)
        self.taken += Int64(n)
        return n


struct _CountedSink[K: ChunkSink, o: MutOrigin](ChunkSink, Movable):
    """The caller's sink, counting the bytes given to it."""

    var _sink: Pointer[Self.K, Self.o]
    var given: Int64
    """The bytes given to the sink so far."""

    def __init__(out self, sink: Pointer[Self.K, Self.o]):
        self._sink = sink
        self.given = 0

    def take_chunk[c: Origin](mut self, chunk: Span[UInt8, c]) raises:
        self.given += Int64(len(chunk))
        self._sink[].take_chunk(chunk)
