# =============================================================================
# test_front_threads.mojo: what the front does when its threads end badly
# (front.mojo's `_join_bodies` and `_stopped_start`, over real threads whose
# bodies raise or wait), the pause of a thread's server, and the signing
# client's refusals of an answer that is not whole (testing.mojo's
# `_answer_end` and `Pending.answer`), over a listener of the test's own on a
# loopback port the system picks.
# =============================================================================

from std.memory import ArcPointer
from std.testing import assert_equal, assert_false, assert_true

from async_rt.reactor.socket_io import try_io_write
from async_rt.runtime.named_thread import NamedThread, ThreadBody
from async_rt.runtime.tcp_stream import TcpListener, TcpStream
from aws_core import FixedClock
from clock import ManualClock
from containers.slab import Slab
from http_server.routing import Router
from http_server.server import HttpServer
from http_server.server_config import HttpServerConfig
from objectstore import SharedInMemoryConditionalStore
from tierstore_config import RunFlags
from tierstore_front.cached import CachedReads
from tierstore_front.front import _Served, _Stop, _join_bodies, _raise_failure, _stopped_start, front_config
from tierstore_front.handler import FrontHandler
from tierstore_front.store import FrontStore
from tierstore_front.testing import (
    NOW,
    WRITES,
    MemoryEndpoint,
    Pending,
    _answer_end,
    fixture_build,
    memory_endpoint,
    memory_upstreams,
)
from tierstore_service import MetriczBlocks, start_service
from tierstore_service.testing import HeldJob, RequestTask, node_file, node_host, port_of


struct Ends(ThreadBody):
    """A thread that ends at once, raising `message` if it has one."""

    var message: String
    var ran: Bool

    def __init__(out self, message: String):
        self.message = message
        self.ran = False

    def run(mut self) raises:
        self.ran = True
        if self.message.byte_length() > 0:
            raise Error(self.message)


struct UntilStopped(ThreadBody):
    """A thread that runs until `stop` is set, then raises `message` if it
    has one."""

    var stop: ArcPointer[_Stop]
    var message: String

    def __init__(out self, stop: ArcPointer[_Stop], message: String):
        self.stop = stop.copy()
        self.message = message

    def run(mut self) raises:
        while self.stop[].word.load() == Int64(0):
            pass
        if self.message.byte_length() > 0:
            raise Error(self.message)


def test_every_thread_is_joined_and_the_first_failure_is_reported() raises:
    """Three threads, the second and third of which raise: all are joined,
    the one that ended well hands back its body, and the failure reported is
    the one of the thread joined first (the last one started). Catches: a
    join that stops at the first failed thread and leaves the rest running,
    or one that reports the last failure and not the first."""
    var threads = Slab[NamedThread[Ends]](capacity=3)
    threads.append(NamedThread[Ends]("ends-0", Ends(String())))
    threads.append(NamedThread[Ends]("ends-1", Ends(String("broke 1"))))
    threads.append(NamedThread[Ends]("ends-2", Ends(String("broke 2"))))
    var bodies = Slab[Ends](capacity=3)
    var failure = _join_bodies(threads, bodies)
    assert_equal(len(threads), 0)
    assert_equal(len(bodies), 1)
    assert_true(bodies[0].ran)
    assert_true(Bool(failure))
    assert_equal(failure.value(), "NamedThread ends-2: broke 2")


def test_threads_that_all_end_well_hand_back_every_body_and_no_failure() raises:
    """Two threads that end well: both bodies come back, with no failure.
    Catches: a join that drops the body of a thread that ended well."""
    var threads = Slab[NamedThread[Ends]](capacity=2)
    threads.append(NamedThread[Ends]("ends-0", Ends(String())))
    threads.append(NamedThread[Ends]("ends-1", Ends(String())))
    var bodies = Slab[Ends](capacity=2)
    var failure = _join_bodies(threads, bodies)
    assert_false(Bool(failure))
    assert_equal(len(bodies), 2)


def test_a_failure_the_join_kept_is_raised_with_its_own_words_and_none_raises_nothing() raises:
    """The first failure of a join, once the sockets are closed, is raised
    as an error with the same text; no failure raises nothing. Catches: a
    join that drops the failure of a thread and reports success."""
    _raise_failure(Optional[String]())
    var said = String()
    try:
        _raise_failure(Optional[String]("NamedThread s3-front-0: it broke"))
    except e:
        said = String(e)
    assert_equal(said, "NamedThread s3-front-0: it broke")


def test_a_start_that_failed_stops_and_joins_its_threads_and_hands_back_its_own_error() raises:
    """Two threads that run until the stop is set, one of which raises when
    it ends: the failed start sets the stop, joins both, does not report what
    the thread raised, and hands back the start's own error unchanged.
    Catches: a failed start that leaves a thread polling a socket after it
    raised, or one that replaces its error with a thread's."""
    var stop = ArcPointer[_Stop](_Stop())
    var threads = Slab[NamedThread[UntilStopped]](capacity=2)
    threads.append(NamedThread[UntilStopped]("until-0", UntilStopped(stop, String())))
    threads.append(NamedThread[UntilStopped]("until-1", UntilStopped(stop, String("thread broke"))))
    var error = _stopped_start(stop, threads, Error("the start broke"))
    assert_equal(String(error), "the start broke")
    assert_equal(len(threads), 0)
    assert_true(stop[].word.load() != Int64(0))


def test_the_pause_of_a_threads_server_returns_after_its_wait() raises:
    """A server over a lent socket, built as each thread of the front builds
    its own, is paused for a millisecond and returns (the pause only waits;
    the test asserts no time). Catches: a pause that does not return."""
    var mem = SharedInMemoryConditionalStore()
    var file = node_file("front-threads-pause", cache=WRITES)
    var host = node_host(file)
    var service = start_service[RequestTask, HeldJob](file, host, RunFlags.none())
    var fds = service.lend_sockets()
    var server = HttpServer.from_listening_fd(
        config=HttpServerConfig.default_ephemeral(), router=Router(), listen_fd=fds[0]
    )
    var upstreams = memory_upstreams(memory_endpoint(mem), 1)
    var upstream = upstreams.take_at(0)
    var handler = FrontHandler[MemoryEndpoint, ManualClock, FixedClock](
        front_config(service.settings(), host),
        FrontStore[MemoryEndpoint, ManualClock](upstream^, Optional[CachedReads]()),
        FixedClock(NOW),
        service.gate(),
        service.metricz(fixture_build(), MetriczBlocks.none()),
    )
    var served = _Served[MemoryEndpoint, ManualClock, FixedClock](server^, handler^, 1000)
    served.pause(1)
    assert_equal(served.body_idle_ms, 1000)
    _ = served^
    service.close_listeners()


def test_an_answer_without_content_length_is_refused() raises:
    """A head that ends with no `Content-Length` header is refused by name,
    and a head that has one gives the length of the whole answer; a head not
    yet whole gives -1. Catches: a client that waits for a body of unknown
    length and reports a timeout instead."""
    var head = List[UInt8]()
    head.extend(String("HTTP/1.1 200 OK\r\nServer: s\r\n\r\n").as_bytes())
    var said = String()
    try:
        _ = _answer_end(head, False)
    except e:
        said = String(e)
    assert_equal(said, "Client: an answer without Content-Length")
    var counted = List[UInt8]()
    counted.extend(String("HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello").as_bytes())
    assert_equal(_answer_end(counted, False), len(counted))
    var partial = List[UInt8]()
    partial.extend(String("HTTP/1.1 200 OK\r\nContent-Le").as_bytes())
    assert_equal(_answer_end(partial, False), -1)


def _accepted(mut listener: TcpListener) raises -> TcpStream:
    """The connection waiting on `listener`."""
    for _ in range(1000):
        var r = listener.try_accept()
        if r.is_ready():
            return TcpStream(Int32(Int(r.value())))
    raise Error("no connection reached the listener")


def test_a_connection_that_ends_mid_answer_is_refused_with_the_bytes_it_gave() raises:
    """A server that sends the head of an answer and part of its body, then
    closes: the client raises that the connection ended after exactly the
    bytes it had read. Catches: a client that returns a cut answer as whole,
    or one that hides how far it got."""
    var listener = TcpListener.bind_loopback(0, 8)
    var pending = Pending(listener.local_port())
    var server = _accepted(listener)
    var part = String("HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nabc")
    var sent = 0
    var bytes = List[UInt8]()
    bytes.extend(part.as_bytes())
    while sent < len(bytes):
        var w = try_io_write(server.fd(), Span(bytes)[sent:])
        assert_true(w.is_ready(), "the part went out")
        sent += Int(w.value())
    _ = server^
    var said = String()
    try:
        _ = pending^.answer(False)
    except e:
        said = String(e)
    assert_equal(said, String("Client: the connection ended after ", len(bytes), " bytes of the answer"))
    _ = listener^


def main() raises:
    test_every_thread_is_joined_and_the_first_failure_is_reported()
    test_threads_that_all_end_well_hand_back_every_body_and_no_failure()
    test_a_failure_the_join_kept_is_raised_with_its_own_words_and_none_raises_nothing()
    test_a_start_that_failed_stops_and_joins_its_threads_and_hands_back_its_own_error()
    test_the_pause_of_a_threads_server_returns_after_its_wait()
    test_an_answer_without_content_length_is_refused()
    test_a_connection_that_ends_mid_answer_is_refused_with_the_bytes_it_gave()
