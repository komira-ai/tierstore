# =============================================================================
# testing.mojo: what the tests of this package share.
#
# - `MemoryEndpoint` is an endpoint of an upstream over komira's shared
#   in-memory store, behind the cut store of tierstore_upstream and komira's
#   FaultStore, so a test plans failures and counts the calls that reached
#   it; `memory_upstreams` makes the upstreams of a front's threads over one.
# - `served` starts a service from a cache node's file (tierstore_service's
#   `node_file`) and its front over an in-memory store, checking signatures
#   at the fixed time `NOW`.
# - `Client` sends a request to the front on a connection of its own,
#   signed with the node file's access key at `NOW`, and gives back the
#   whole answer; `status_of`, `header_of`, `body_of`, `element_of` read it.
#
# No helper reads a clock or sleeps: a read of the answer waits on the
# socket at most `ANSWER_WAIT_MS` for each byte, and raises past it.
# =============================================================================

from async_rt.ops.waker_sink import NoopSink
from async_rt.reactor.reactor import BACKEND_EPOLL, BACKEND_KQUEUE, Reactor
from async_rt.reactor.socket_io import try_io_read
from async_rt.reactor.socket_setup import wait_readable
from async_rt.runtime.tcp_stream import TcpStream
from aws_core import AwsCredential, FixedClock, Header, SigV4SigningContext, amz_date_from_unix, sigv4_sign_payload_hash
from clock import ManualClock
from containers.slab import Slab
from crypto import hex_lower_array_32, sha256
from objectstore import FaultStore, SharedInMemoryConditionalStore
from std.sys.info import CompilationTarget
from tierstore_config import RunFlags
from tierstore_service import Service, start_service
from tierstore_service.testing import HeldJob, RequestTask, node_file, node_host, port_of
from tierstore_upstream import CutStore, Upstream, UpstreamTuning

from .front import Front, start_front

comptime MemoryEndpoint = FaultStore[CutStore[SharedInMemoryConditionalStore]]
"""An endpoint over the in-memory store (module header)."""
comptime MemoryUpstream = Upstream[MemoryEndpoint, ManualClock]
"""An upstream over in-memory endpoints."""
comptime TestService = Service[RequestTask, HeldJob]
"""The service the tests start."""
comptime TestFront = Front[MemoryEndpoint, ManualClock, FixedClock]
"""The front the tests start."""

comptime NOW = 1790000000
"""The time the front and the client sign at: 2026-09-21T14:13:20Z."""
comptime KEY_ID = "AKIDFIXTURE"
"""The id of the access key `node_file` writes."""
comptime SECRET = "fixture-secret-of-access"
"""The secret of the access key `node_file` writes."""
comptime BUCKET = "build-cas"
"""The bucket `node_file` names."""
comptime ANSWER_WAIT_MS = 30_000
comptime _READ_BYTES = 4096


# The `[local_cache]` line of every node a test starts a front for: a
# node that takes writes (the front refuses a read cache at its start).
comptime WRITES = "write_through = true\n"


def memory_endpoint(mem: SharedInMemoryConditionalStore) -> MemoryEndpoint:
    """An endpoint over `mem`."""
    return MemoryEndpoint(CutStore[SharedInMemoryConditionalStore](mem.clone()))


def memory_upstreams(endpoint: MemoryEndpoint, count: Int) raises -> Slab[MemoryUpstream]:
    """`count` upstreams, each over a handle on `endpoint` (sharing its
    store and its plan)."""
    var out = Slab[MemoryUpstream](capacity=count)
    for i in range(count):
        var endpoints = Slab[MemoryEndpoint]()
        endpoints.append(endpoint.clone())
        out.append(MemoryUpstream(endpoints^, ManualClock(), UpstreamTuning(seed=UInt64(i + 1))))
    return out^


struct Served(Movable):
    """A service and its front over an in-memory endpoint, and the port its
    first socket was given."""

    var service: TestService
    var front: Optional[TestFront]
    var port: UInt16

    def __init__(out self, var service: TestService, var front: TestFront, port: UInt16):
        self.service = service^
        self.front = Optional[TestFront](front^)
        self.port = port

    def stop(mut self) raises:
        """Ends the front's threads and closes its sockets."""
        if self.front:
            _ = self.front.take().stop(self.service)


def served(name: String, endpoint: MemoryEndpoint, server: String = "", threads: Int = 1) raises -> Served:
    """A service from the node file of `name` (`server` added to its
    `[server]`) and its front of `threads` threads over `endpoint`."""
    var file = node_file(name, server, cache=WRITES)
    var host = node_host(file)
    var service = start_service[RequestTask, HeldJob](file, host, RunFlags.none())
    var port = port_of(service.addresses()[0])
    var front = start_front(service, memory_upstreams(endpoint, threads), FixedClock(NOW), host)
    return Served(service^, front^, port)


def _reactor() raises -> Reactor[NoopSink]:
    comptime if CompilationTarget.is_macos():
        return Reactor[NoopSink](NoopSink(_placeholder=UInt8(0)), BACKEND_KQUEUE)
    else:
        return Reactor[NoopSink](NoopSink(_placeholder=UInt8(0)), BACKEND_EPOLL)


def _bytes(s: String) -> List[UInt8]:
    var out = List[UInt8]()
    out.extend(Span(s.as_bytes()))
    return out^


def _head_end(got: List[UInt8]) -> Int:
    """The offset of the blank line that ends the head in `got`, or -1."""
    for i in range(len(got) - 3):
        if got[i] == 13 and got[i + 1] == 10 and got[i + 2] == 13 and got[i + 3] == 10:
            return i
    return -1


def _answer_end(got: List[UInt8], bodyless: Bool) raises -> Int:
    """The length of the whole answer at the start of `got`, or -1 while its
    head is not all there; every answer of s3_server carries Content-Length."""
    var end = _head_end(got)
    if end < 0:
        return -1
    var head = String(unsafe_from_utf8=Span(got)[0 : end + 2]).lower()
    var at = head.find("\r\ncontent-length:")
    if at < 0:
        raise Error("Client: an answer without Content-Length")
    var line_end = head.find("\r\n", at + 2)
    var length = 0 if bodyless else Int(String(String(head[byte = at + 17 : line_end]).strip()))
    return end + 4 + length


struct Client(Movable):
    """Signed requests to a front on 127.0.0.1 (module header)."""

    var port: UInt16

    def __init__(out self, port: UInt16):
        self.port = port

    def send(
        self, method: String, target: String, extra: List[Header] = List[Header](), body: String = ""
    ) raises -> String:
        """`method target` with the headers `extra` and `body`, signed with the
        access key at `NOW`: the whole answer."""
        var headers = List[Header]()
        headers.append(Header(String("Host"), String("127.0.0.1:", Int(self.port))))
        for h in extra:
            headers.append(h.copy())
        var ctx = SigV4SigningContext(
            AwsCredential(String(KEY_ID), String(SECRET), String("")),
            String("us-east-1"),
            String("s3"),
            amz_date_from_unix(NOW),
            sign_payload_header=True,
            normalize_path=False,
            uri_encode_path=False,
        )
        var payload = _bytes(body)
        var signed = sigv4_sign_payload_hash(method, target, headers, hex_lower_array_32(sha256(Span(payload))), ctx)
        var wire = method + " " + target + " HTTP/1.1\r\n"
        for h in headers:
            wire += h.name + ": " + h.value + "\r\n"
        for h in signed.headers_to_add:
            wire += h.name + ": " + h.value + "\r\n"
        wire += "Content-Length: " + String(len(payload)) + "\r\n\r\n" + body
        return self.exchange(_bytes(wire), method == "HEAD")

    def exchange(self, request: List[UInt8], bodyless: Bool) raises -> String:
        """Sends `request` on a new connection and gives back the whole
        answer; raises when none comes within `ANSWER_WAIT_MS` of a byte, or
        the connection ends first."""
        var reactor = _reactor()
        var stream = TcpStream.connect_loopback[NoopSink](reactor, self.port)
        var fd = stream.fd()
        var sent = 0
        while sent < len(request):
            sent += Int(stream.write[NoopSink](reactor, Span(request)[sent:]))
        var got = List[UInt8]()
        var buf = List[UInt8](length=_READ_BYTES, fill=UInt8(0))
        while True:
            var end = _answer_end(got, bodyless)
            if end >= 0 and len(got) >= end:
                got.resize(end, UInt8(0))
                break
            var r = try_io_read(fd, Span(buf))
            if r.is_would_block():
                if not wait_readable(fd, Int32(-1), ANSWER_WAIT_MS):
                    raise Error(String("Client: no answer within ", ANSWER_WAIT_MS, " ms"))
                continue
            if r.is_error() or Int(r.value()) <= 0:
                raise Error(String("Client: the connection ended after ", len(got), " bytes of the answer"))
            got.extend(Span(buf)[0 : Int(r.value())])
        _ = stream^
        _ = reactor^
        return String(unsafe_from_utf8=Span(got))


def header(name: String, value: String) -> List[Header]:
    """The one header `name: value`."""
    var out = List[Header]()
    out.append(Header(name, value))
    return out^


def status_of(answer: String) -> String:
    """The status of `answer`, as `200 OK`."""
    return String(answer[byte = 9 : answer.find("\r\n")])


def body_of(answer: String) -> String:
    """The body of `answer`."""
    return String(answer[byte = answer.find("\r\n\r\n") + 4 :])


def header_of(answer: String, name: String) -> String:
    """The value of the header `name` (lower case) of `answer`, or `<none>`."""
    var head = String(answer[byte = 0 : answer.find("\r\n\r\n")]).lower()
    var at = head.find("\r\n" + name + ": ")
    if at < 0:
        return String("<none>")
    var start = at + 4 + name.byte_length()
    var end = head.find("\r\n", start)
    if end < 0:
        end = head.byte_length()
    return String(answer[byte=start:end])


def element_of(answer: String, name: String) -> String:
    """The text of the first element `name` of `answer`'s body, or `<none>`."""
    var b = body_of(answer)
    var at = b.find("<" + name + ">")
    if at < 0:
        return String("<none>")
    var start = at + name.byte_length() + 2
    return String(b[byte = start : b.find("</" + name + ">", start)])
