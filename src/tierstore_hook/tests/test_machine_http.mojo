# =============================================================================
# test_machine_http.mojo: the GET of the instances' public port on the real
# machine's ports: the request it sends, the answer it reads (status and body),
# and what it refuses (the Rust release's machine/instances.rs and its tests).
# A server is a loopback listener on port 0 served from the test's own thread
# between the two steps of a request (`HttpCall`: connect and send, then read the
# answer).
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true
from std.time import sleep

from async_rt.reactor.socket_io import try_io_read, try_io_write
from async_rt.runtime.named_thread import NamedThread, ThreadBody
from async_rt.runtime.tcp_stream import TcpListener, TcpStream
from tierstore_hook.machine_http import HttpCall, MAX_ANSWER, is_path, parse_reply
from tierstore_hook.ports import Reply
from tierstore_hook.report import Done, Reason
from tierstore_hook.testing_runner import scratch_machine, scratch_root


def _bytes(text: String) -> List[UInt8]:
    var out = List[UInt8]()
    out.extend(text.as_bytes())
    return out^


def _serve(mut listener: TcpListener, answer: List[UInt8]) raises -> String:
    """Accepts the connection waiting on `listener`, reads the request to its
    blank line, sends `answer` and closes. Returns the request."""
    var fd = Int32(-1)
    for _ in range(1000):
        var r = listener.try_accept()
        if r.is_ready():
            fd = Int32(Int(r.value()))
            break
    assert_true(fd >= Int32(0), "the connection reached the listener")
    var server = TcpStream(fd)
    var request = List[UInt8]()
    var piece = List[UInt8](length=4096, fill=UInt8(0))
    while not String(unsafe_from_utf8=Span(request)).endswith("\r\n\r\n"):
        var r = try_io_read(server.fd(), Span(piece))
        assert_true(r.is_ready() and Int(r.value()) > 0, "the request came whole")
        request.extend(Span(piece)[0 : Int(r.value())])
    var sent = 0
    while sent < len(answer):
        var w = try_io_write(server.fd(), Span(answer)[sent:])
        assert_true(w.is_ready(), "the answer went out")
        sent += Int(w.value())
    return String(unsafe_from_utf8=Span(request))


def _get(answer: String, path: String = "/readyz") raises -> Reply:
    """The reply to a GET of `path` from a server that answers `answer`."""
    var listener = TcpListener.bind_loopback(0, 8)
    var call = HttpCall(listener.local_port(), path, 5000)
    _ = _serve(listener, _bytes(answer))
    return call.finish()


def test_the_request_is_a_http_1_1_get_with_close_and_the_answer_is_read() raises:
    """The server receives `GET /metricz HTTP/1.1`, a `Host` of the loopback
    address and port, and `Connection: close`; the status and body of its
    answer come back. Catches: a request a server of this program does not
    answer, or a body cut at the first read."""
    var listener = TcpListener.bind_loopback(0, 8)
    var port = listener.local_port()
    var call = HttpCall(port, "/metricz", 5000)
    var request = _serve(listener, _bytes("HTTP/1.1 200 OK\r\nContent-Length: 11\r\n\r\nhello world"))
    assert_equal(
        request,
        String("GET /metricz HTTP/1.1\r\nHost: 127.0.0.1:", port, "\r\nConnection: close\r\n\r\n"),
    )
    var reply = call.finish()
    assert_equal(Int(reply.status), 200)
    assert_equal(reply.body, "hello world")


def test_an_answer_with_no_length_is_read_to_its_end_and_a_status_is_kept() raises:
    """A 503 with no `Content-Length` is read until the server closes, its status
    kept. Catches: a status other than 200 turned into an error, or a body read
    only in part."""
    var reply = _get("HTTP/1.1 503 Service Unavailable\r\n\r\nnot ready")
    assert_equal(Int(reply.status), 503)
    assert_equal(reply.body, "not ready")


def test_a_body_longer_than_one_read_comes_whole() raises:
    """An answer of 6000 bytes read 64 bytes at a time comes whole: the body is
    exactly what was sent. Catches: a read that stops at its first piece."""
    var body = String()
    for i in range(6000):
        body += String(i % 10)
    var listener = TcpListener.bind_loopback(0, 8)
    var call = HttpCall(listener.local_port(), "/metricz", 5000)
    call.with_sizes(MAX_ANSWER, 64)
    _ = _serve(listener, _bytes(String("HTTP/1.1 200 OK\r\nContent-Length: 6000\r\n\r\n", body)))
    var reply = call.finish()
    assert_equal(reply.body.byte_length(), 6000)
    assert_equal(reply.body, body)


def test_an_answer_that_is_chunked_cut_short_or_not_http_is_refused() raises:
    """A chunked answer, one shorter than its `Content-Length`, one with no end
    of headers and one with no status line are each refused with the Rust words,
    as a failure of the `instances` port. Catches: a half answer taken for the
    whole one."""
    var cases = [
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nwiki\r\n0\r\n\r\n",
        "HTTP/1.1 200 OK\r\nContent-Length: 20\r\n\r\nshort",
        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n",
        "garbage\r\n\r\nbody",
        "HTTP/1.1 70000 Huge\r\n\r\n",
    ]
    var words = [
        "the answer is chunked, which this client does not read",
        "the answer was cut short",
        "the answer has no end of headers",
        '"garbage" is not a status line',
        '"HTTP/1.1 70000 Huge" is not a status line',
    ]
    for i in range(len(cases)):
        var raised = False
        try:
            _ = _get(String(cases[i]))
        except e:
            raised = True
            assert_equal(String(e), String(words[i]))
        assert_true(raised, String(words[i]))


def test_an_answer_past_the_largest_is_refused() raises:
    """An answer of more than the largest (1 MiB; 4096 bytes here, as a server
    that is read only after it has written cannot send a mebibyte) is an error,
    not read to its end. Catches: a reply that fills the hook's memory."""
    var listener = TcpListener.bind_loopback(0, 8)
    var call = HttpCall(listener.local_port(), "/metricz", 5000)
    call.with_sizes(4096, 1024)
    var head = _bytes("HTTP/1.1 200 OK\r\n\r\n")
    var big = List[UInt8](length=5000, fill=UInt8(120))
    head.extend(Span(big))
    _ = _serve(listener, head)
    var raised = False
    try:
        _ = call.finish()
    except e:
        raised = True
        assert_equal(String(e), "the answer is larger than 1 MiB")
    assert_true(raised)
    assert_equal(MAX_ANSWER, 1048576)


def test_a_server_that_never_answers_ends_the_look_at_its_limit() raises:
    """A server that accepts and says nothing: the look fails with the limit in
    its words. Catches: a probe that hangs the step when the instance is
    stuck."""
    var listener = TcpListener.bind_loopback(0, 8)
    var call = HttpCall(listener.local_port(), "/readyz", 50)
    var raised = False
    try:
        _ = call.finish()
    except e:
        raised = True
        assert_equal(String(e), "no whole answer within 50ms")
    assert_true(raised)
    _ = listener^


def test_a_port_nobody_listens_on_and_a_path_that_is_none_are_failures_of_the_port() raises:
    """`get` on a port with no listener fails with a `host_failed` that names
    the address and the path; a path the request line cannot carry is refused
    before any connection. Catches: a connection refused taken for an answer."""
    var listener = TcpListener.bind_loopback(0, 8)
    var port = listener.local_port()
    _ = listener^
    var machine = scratch_machine(scratch_root("http_refused"))
    var refused = False
    try:
        _ = machine.get(port, "/readyz")
    except done:
        refused = True
        assert_true(done.report.reason.value() == Reason.HOST_FAILED)
        assert_true(done.detail_text().startswith(String("instances: GET 127.0.0.1:", port, "/readyz: ")))
    assert_true(refused)
    var bad = False
    try:
        _ = machine.get(port, "/a b")
    except done:
        bad = True
        assert_equal(done.detail_text(), String("instances: GET 127.0.0.1:", port, '/a b: "/a b" is not a path'))
    assert_true(bad)


def test_the_path_rule_is_the_rust_releases() raises:
    """A path starts with `/` and holds no space, control character or DEL.
    Catches: a request line that a header could be smuggled into."""
    assert_true(is_path("/readyz"))
    assert_true(is_path("/"))
    assert_false(is_path(""))
    assert_false(is_path("readyz"))
    assert_false(is_path("/a b"))
    assert_false(is_path("/a\r\nHost: x"))
    assert_false(is_path("/a\x7f"))


def test_parse_reply_reads_the_status_line_and_headers_in_any_case() raises:
    """Headers are read case-insensitively and a body longer than its length is
    kept whole. Catches: a `content-length` in lower case ignored."""
    var raw = _bytes("HTTP/1.1 404 Not Found\r\ncontent-length: 3\r\nX: y\r\n\r\nabcdef")
    var reply = parse_reply(Span(raw))
    assert_equal(Int(reply.status), 404)
    assert_equal(reply.body, "abcdef")


def _refusal(text: String) -> String:
    """The words `parse_reply` refuses `text` with, or `accepted`."""
    var raw = _bytes(text)
    try:
        _ = parse_reply(Span(raw))
    except e:
        return String(e)
    return "accepted"


def test_a_status_line_with_extra_spaces_and_a_header_with_no_colon_are_read() raises:
    """A status line whose words are parted by more than one space still gives
    its second word as the status, and a header line with no colon is passed
    over while the headers after it are read. Catches: a status line with a
    doubled space refused as none, or a stray header line that hides the
    `Content-Length` after it."""
    var raw = _bytes("HTTP/1.1   204  No Content\r\nstray line\r\nContent-Length: 2\r\n\r\nok")
    var reply = parse_reply(Span(raw))
    assert_equal(Int(reply.status), 204)
    assert_equal(reply.body, "ok")


def test_a_status_or_length_that_is_not_a_plain_number_is_not_one() raises:
    """A status of letters, of digits and a letter, of more than nine digits, or
    one past 65535 is no status line; a `Content-Length` with no digits, or of
    a letter among them, sets no length, so that the body is kept as it came.
    Catches: a status such as `2x0` or `99999999999` taken for a number, or an
    empty `Content-Length` taken for 0."""
    assert_equal(_refusal("HTTP/1.1 abc OK\r\n\r\n"), "\"HTTP/1.1 abc OK\" is not a status line")
    assert_equal(_refusal("HTTP/1.1 2x0 OK\r\n\r\n"), "\"HTTP/1.1 2x0 OK\" is not a status line")
    assert_equal(_refusal("HTTP/1.1 1234567890 OK\r\n\r\n"), "\"HTTP/1.1 1234567890 OK\" is not a status line")
    assert_equal(_refusal("HTTP/1.1 70000 OK\r\n\r\n"), "\"HTTP/1.1 70000 OK\" is not a status line")
    assert_equal(_refusal("HTTP/1.1\r\n\r\n"), "\"HTTP/1.1\" is not a status line")
    var empty = _bytes("HTTP/1.1 200 OK\r\nContent-Length:\r\n\r\nbody")
    assert_equal(parse_reply(Span(empty)).body, "body")
    var letter = _bytes("HTTP/1.1 200 OK\r\nContent-Length: 4x\r\n\r\nbody")
    assert_equal(parse_reply(Span(letter)).body, "body")


struct _ServeOnce(ThreadBody):
    """A thread that accepts one connection, reads its request to the blank
    line, sends `answer` and lets the connection go."""

    var listener: TcpListener
    var answer: List[UInt8]
    var request: String

    def __init__(out self, var listener: TcpListener, var answer: List[UInt8]):
        self.listener = listener^
        self.answer = answer^
        self.request = String()

    def run(mut self) raises:
        var fd = Int32(-1)
        # A hang guard of about ten seconds, not a time the test measures.
        for _ in range(5000):
            var r = self.listener.try_accept()
            if r.is_ready():
                fd = Int32(Int(r.value()))
                break
            sleep(0.002)
        if fd < Int32(0):
            raise Error("no connection reached the listener")
        var server = TcpStream(fd)
        var request = List[UInt8]()
        var piece = List[UInt8](length=4096, fill=UInt8(0))
        while not String(unsafe_from_utf8=Span(request)).endswith("\r\n\r\n"):
            var r = try_io_read(server.fd(), Span(piece))
            if r.is_ready() and Int(r.value()) > 0:
                request.extend(Span(piece)[0 : Int(r.value())])
            elif not r.is_would_block():
                raise Error("the request did not come whole")
        self.request = String(unsafe_from_utf8=Span(request))
        var sent = 0
        while sent < len(self.answer):
            var w = try_io_write(server.fd(), Span(self.answer)[sent:])
            if w.is_ready():
                sent += Int(w.value())
            elif not w.is_would_block():
                raise Error("the answer did not go out")
        _ = server^


def test_a_machine_gets_the_answer_of_a_service_that_answers_after_the_request() raises:
    """`Machine.get` connects to the port, sends its GET and returns the status
    and body of an answer a server sends only once it has the request (so the
    read waits for it); `pause_ms` returns. Catches: a get that returns before
    the answer, or one that loses the body."""
    var root = scratch_root("machine_get")
    var machine = scratch_machine(root)
    var listener = TcpListener.bind_loopback(0, 8)
    var port = listener.local_port()
    var served = NamedThread[_ServeOnce](
        "hook-http",
        _ServeOnce(listener^, _bytes("HTTP/1.1 503 Unavailable\r\nContent-Length: 4\r\n\r\nwait")),
    )
    var reply = machine.get(port, "/readyz")
    var body = served.join()
    assert_equal(Int(reply.status), 503)
    assert_equal(reply.body, "wait")
    assert_equal(
        body.request,
        String("GET /readyz HTTP/1.1\r\nHost: 127.0.0.1:", port, "\r\nConnection: close\r\n\r\n"),
    )
    machine.pause_ms(1)


def main() raises:
    test_the_request_is_a_http_1_1_get_with_close_and_the_answer_is_read()
    test_an_answer_with_no_length_is_read_to_its_end_and_a_status_is_kept()
    test_a_body_longer_than_one_read_comes_whole()
    test_an_answer_that_is_chunked_cut_short_or_not_http_is_refused()
    test_an_answer_past_the_largest_is_refused()
    test_a_server_that_never_answers_ends_the_look_at_its_limit()
    test_a_port_nobody_listens_on_and_a_path_that_is_none_are_failures_of_the_port()
    test_the_path_rule_is_the_rust_releases()
    test_parse_reply_reads_the_status_line_and_headers_in_any_case()
    test_a_status_line_with_extra_spaces_and_a_header_with_no_colon_are_read()
    test_a_status_or_length_that_is_not_a_plain_number_is_not_one()
    test_a_machine_gets_the_answer_of_a_service_that_answers_after_the_request()
