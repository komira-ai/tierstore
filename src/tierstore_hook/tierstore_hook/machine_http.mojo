# =============================================================================
# machine_http.mojo: the instances' HTTP answers: a blocking GET on 127.0.0.1
# (the Rust release's crates/tierstore/src/server/update_hook/machine/
# instances.rs).
#
# The probes ask for small, known paths (`/readyz`, `/metricz`) of a server of
# this very program, so the client is the little that is needed: HTTP/1.1,
# `Connection: close`, the answer read to its end. A chunked answer is refused,
# not decoded: the servers send a length. The answer is at most 1 MiB; a larger
# one is an error.
#
# The whole request, the write and every read of the answer together, is bounded
# by one limit, so that an answer that comes a byte at a time cannot keep a look
# going past it. A connect to the loopback address is answered at once by the
# kernel (a connection, or a refusal), so it has no limit of its own.
#
# A request is made in two steps, `HttpCall.begin` (connect and send) and
# `HttpCall.finish` (read the answer), so that a test can serve it from the same
# thread between the two.
# =============================================================================

from clock import now_ns
from async_rt.ops.waker_sink import NoopSink
from async_rt.reactor.reactor import BACKEND_EPOLL, BACKEND_KQUEUE, Reactor
from async_rt.reactor.socket_io import try_io_read
from async_rt.reactor.socket_setup import wait_readable
from async_rt.runtime.tcp_stream import TcpStream
from std.sys.info import CompilationTarget

from tierstore_config.units import quoted

from .ports import Reply
from .runner import duration_text

comptime MAX_ANSWER = 1048576
"""The most of an answer that is read; a larger one is an error."""
comptime _HEAD_END = "\r\n\r\n"
comptime _READ_BYTES = 16384


def _reactor() raises -> Reactor[NoopSink]:
    comptime if CompilationTarget.is_macos():
        return Reactor[NoopSink](NoopSink(_placeholder=UInt8(0)), BACKEND_KQUEUE)
    else:
        return Reactor[NoopSink](NoopSink(_placeholder=UInt8(0)), BACKEND_EPOLL)


def _now_ms() -> Int:
    return Int(now_ns() // UInt64(1_000_000))


def is_path(path: String) -> Bool:
    """Whether `path` is one the request line can carry: it starts with `/`
    and holds no space, control character or DEL."""
    var bytes = path.as_bytes()
    if len(bytes) == 0 or bytes[0] != 47:
        return False
    for b in bytes:
        if b <= 32 or b == 127:
            return False
    return True


def parse_reply(raw: Span[UInt8, _]) raises -> Reply:
    """The status and body of the answer `raw`. Raises, with the words of the
    Rust release, for an answer with no end of headers, a status line that is
    none, a chunked answer, and one cut short of its `Content-Length`."""
    var text = String(unsafe_from_utf8=raw)
    var end = text.find(_HEAD_END).or_else(-1)
    if end < 0:
        raise Error("the answer has no end of headers")
    var head = String(text[byte=0:end])
    var body = String(text[byte = end + 4 :])
    var lines = head.split("\n")
    var status_line = String(lines[0].strip()) if len(lines) > 0 else String()
    var status = Optional[Int]()
    var words = status_line.split(" ")
    var seen = 0
    for word in words:
        if word.byte_length() == 0:
            continue
        seen += 1
        if seen == 2:
            status = _parse_status(String(word))
            break
    if status and status.value() > 65535:
        status = None
    if not status:
        raise Error(String(quoted(status_line), " is not a status line"))
    var length = Optional[Int]()
    for i in range(1, len(lines)):
        var line = String(lines[i].strip())
        var colon = line.find(":").or_else(-1)
        if colon < 0:
            continue
        var name = String(line[byte=0:colon]).lower()
        var value = String(String(line[byte = colon + 1 :]).strip())
        if name == "transfer-encoding":
            raise Error("the answer is chunked, which this client does not read")
        if name == "content-length":
            length = _parse_status(value)
    if length and body.byte_length() < length.value():
        raise Error("the answer was cut short")
    return Reply(UInt16(status.value()), body^)


def _parse_status(word: String) -> Optional[Int]:
    """The number `word` is, when it is only decimal digits and fits in 16
    bits; none otherwise (it serves a length too, with the same rule)."""
    var bytes = word.as_bytes()
    if len(bytes) == 0 or len(bytes) > 9:
        return None
    var n = 0
    for b in bytes:
        if b < 48 or b > 57:
            return None
        n = n * 10 + Int(b - 48)
    return Optional(n)


struct HttpCall(Movable):
    """A request sent and its answer to come: the connection to the loopback
    port, and the time it may still take."""

    var _reactor: Reactor[NoopSink]
    var _stream: TcpStream
    var _limit_ms: Int
    var _deadline_ms: Int
    var _max_answer: Int
    var _piece_bytes: Int

    def __init__(out self, port: UInt16, path: String, limit_ms: Int) raises:
        """Connects to `127.0.0.1:port` and sends `GET path`. Raises, with the
        fault's words, for a path the request line cannot carry, a connection
        that is refused, and a request that cannot be written."""
        if not is_path(path):
            raise Error(String(quoted(path), " is not a path"))
        var reactor = _reactor()
        var stream = TcpStream.connect_loopback[NoopSink](reactor, port)
        self._reactor = reactor^
        self._stream = stream^
        self._limit_ms = limit_ms
        self._deadline_ms = _now_ms() + limit_ms
        self._max_answer = MAX_ANSWER
        self._piece_bytes = _READ_BYTES
        var request = String(
            "GET ", path, " HTTP/1.1\r\nHost: 127.0.0.1:", port, "\r\nConnection: close\r\n\r\n"
        )
        var bytes = List[UInt8]()
        bytes.extend(request.as_bytes())
        var sent = 0
        while sent < len(bytes):
            sent += Int(self._stream.write[NoopSink](self._reactor, Span(bytes)[sent:]))

    def __del__(deinit self):
        """The stream before the reactor it is registered with."""
        _ = self._stream^
        _ = self._reactor^

    def with_sizes(mut self, max_answer: Int, piece_bytes: Int):
        """Changes the largest answer that is read and the size of one read, for
        a test whose server cannot send a whole mebibyte before it is read."""
        self._max_answer = max_answer
        self._piece_bytes = piece_bytes

    def finish(mut self) raises -> Reply:
        """Reads the answer to its end and returns it. Raises when no whole
        answer comes within the limit, and for a larger one than `MAX_ANSWER`
        or an answer `parse_reply` refuses."""
        var raw = List[UInt8]()
        var piece = List[UInt8](length=self._piece_bytes, fill=UInt8(0))
        while True:
            var r = try_io_read(self._stream.fd(), Span(piece))
            if r.is_would_block():
                var left = self._deadline_ms - _now_ms()
                if left <= 0 or not wait_readable(self._stream.fd(), Int32(-1), left):
                    raise Error(String("no whole answer within ", duration_text(self._limit_ms)))
                continue
            if r.is_error():
                raise Error(String("the read failed (errno ", Int(r.value()), ")"))
            var n = Int(r.value())
            if n <= 0:
                break
            raw.extend(Span(piece)[0:n])
            if len(raw) > self._max_answer:
                raise Error("the answer is larger than 1 MiB")
        return parse_reply(Span(raw))
