# =============================================================================
# mount_grpc.mojo: the system's mount service: `Prepare`, `Mount` and
# `Release` of `tierstore.mount.v1` as gRPC over the provider's Unix socket,
# one connection per call (the Rust release's crates/tierstore/src/server/
# verbs/mount_service.rs, `Service`), on komira's `grpc` client.
#
# Each call builds an HTTP client of its own over `UnixConnector` and drives
# one unary call of `GrpcClient` with `plaintext_h2c`: HTTP/2 with prior
# knowledge on the cleartext socket, which is what the node's tonic server
# speaks (komira's server answers it with `h2_prior_knowledge`). A call is
# bounded as jobscheduler's agent bounds it (`Prepare` 10 s, `Mount` 30 s,
# `Release` 5 s): the bound is the client's request timeout and the deadline
# the call states to the peer (`grpc-timeout`).
#
# How a failed call is told (`fault_of`): an error that carries a gRPC status
# (`[grpc:<N>] <reason>`) is the service's answer; a socket that could not be
# connected to (`unix_connect('<path>'): <why>`) is closed, with the system's
# words and whether the user was refused (EACCES); a request timeout is "no
# answer within <N> ms"; anything else is silent with komira's text.
#
# Where it differs from the Rust release: komira's client bounds the time to
# the answer's head, not the whole call, so a peer that answers its head and
# stalls its body is not cut at the bound; the transport's error words are
# komira's; and the socket's errno reads `(os error N)` as in Rust.
# `ask`, `prepare_over`, `mount_over` and `release_over` take any connector
# and an authority, so a test can drive them over loopback TCP: tests/test_mount_grpc.mojo does, against the
# provider front served on a loopback h2c socket (mount_grpc_testing.mojo).
# =============================================================================

from std.collections import Optional

from async_rt.cancellation.token import CancellationToken
from async_rt.ops.waker_sink import NoopSink
from async_rt.reactor.reactor import BACKEND_EPOLL, BACKEND_KQUEUE, Reactor
from async_rt.runtime.runtime import PerCoreAsyncRuntime
from clock import now_unix_ms
from grpc import CallOptions, GrpcClient, ProtocolGrpcProto, parse_grpc_status_code
from http_client import UnixConnector
from http_client.client import HttpClient, HttpClientConfig
from http_client.url import Url
from http_core.transport.io_stream import Connector
from std.sys.info import CompilationTarget

from .mount_service import (
    Fault,
    MOUNT_BOUND_MS,
    MountCalls,
    PREPARE_BOUND_MS,
    RELEASE_BOUND_MS,
)
from .provider_wire import MODE_READ_ONLY, MountResponse, PrepareRequest, Source, SourceRequest, method_path

comptime _RT = PerCoreAsyncRuntime[NoopSink]

comptime UNIX_HOST = "provider"
"""The host of a call over a Unix socket: it travels only as the `Host`."""

comptime UNIX_PORT: UInt16 = 80


def _reactor() raises -> Reactor[NoopSink]:
    comptime if CompilationTarget.is_linux():
        return Reactor[NoopSink](NoopSink(_placeholder=UInt8(0)), BACKEND_EPOLL)
    return Reactor[NoopSink](NoopSink(_placeholder=UInt8(0)), BACKEND_KQUEUE)


def _call[
    C: Connector
](
    var connector: C, host: String, port: UInt16, method: String, request: List[UInt8], bound_ms: UInt64
) raises -> List[UInt8]:
    """One unary call of `method` with the message `request` over
    `connector`, within `bound_ms`: the bytes of the answer's message."""
    var config = HttpClientConfig.defaults()
    config.request_timeout_us = Int(bound_ms) * 1000
    var http = HttpClient[C](config=config, connector=connector^)
    var url = Url.parse(String("http://", host, ":", port, "/"))
    var client = GrpcClient[C](http^, url^, True)
    var reactor = _reactor()
    var token = CancellationToken.new()
    var now = Int(now_unix_ms()) * 1000
    var opts = CallOptions()
    opts.with_relative_deadline_us(now, Int(bound_ms) * 1000)
    var result = client.unary_call[_RT, ProtocolGrpcProto](method_path(method), Span(request), opts, now, reactor, token)
    return result.message_bytes.copy()


def _after(text: String, marker: String) -> String:
    """What follows the first `marker` in `text`, or nothing."""
    var at = text.find(marker).or_else(-1)
    if at < 0:
        return String()
    return String(text[byte = at + marker.byte_length() :])


def fault_of(method: String, error: String, bound_ms: UInt64) -> Fault:
    """The fault a failed call of `method` (bound `bound_ms`) with the
    komira error text `error` is."""
    if "[grpc:" in error:
        var anchor = String(error[byte = error.find("[grpc:").or_else(-1) :])
        return Fault.answered(parse_grpc_status_code(error), _after(anchor, "] "))
    if "unix_connect('" in error:
        var cause = _after(error, "'): ")
        var denied = "(errno 13)" in cause
        return Fault.closed(cause.replace("(errno ", "(os error "), denied)
    if "TIMEOUT" in error:
        return Fault.silent(method, String("no answer within ", bound_ms, " ms"))
    return Fault.silent(method, error)


def ask[
    C: Connector
](
    var connector: C, host: String, port: UInt16, method: String, request: List[UInt8], bound_ms: UInt64
) raises Fault -> List[UInt8]:
    """The message that `method` answers `request` with over `connector`,
    within `bound_ms`; a call that fails raises its `Fault`."""
    var answer: List[UInt8]
    try:
        answer = _call[C](connector^, host, port, method, request, bound_ms)
    except e:
        raise fault_of(method, String(e), bound_ms)
    return answer^


def prepare_over[
    C: Connector
](var connector: C, host: String, port: UInt16, source: Source, reference: String) raises Fault:
    """`Prepare` of `source` with the ref `reference`, read-only."""
    var request = PrepareRequest(Optional[Source](source.copy()), reference, MODE_READ_ONLY, String()).encode()
    _ = ask(connector^, host, port, "Prepare", request, PREPARE_BOUND_MS)


def mount_over[C: Connector](var connector: C, host: String, port: UInt16, source: Source) raises Fault -> String:
    """`Mount` of `source`: the directory of its tree."""
    var request = SourceRequest(Optional[Source](source.copy())).encode()
    var answer = ask(connector^, host, port, "Mount", request, MOUNT_BOUND_MS)
    try:
        return MountResponse.decode(Span(answer)).path
    except e:
        raise Fault.silent("Mount", String(e))


def release_over[C: Connector](var connector: C, host: String, port: UInt16, source: Source) raises Fault:
    """`Release` of `source`."""
    var request = SourceRequest(Optional[Source](source.copy())).encode()
    _ = ask(connector^, host, port, "Release", request, RELEASE_BOUND_MS)


struct UnixCalls(MountCalls):
    """The mount service on the provider's Unix socket."""

    var _socket: String

    def __init__(out self, socket: String = String()):
        self._socket = socket

    def at(self, socket: String) -> Self:
        return Self(socket)

    def socket(self) -> String:
        return self._socket

    def prepare(mut self, source: Source, reference: String) raises Fault:
        prepare_over(UnixConnector(self._socket), String(UNIX_HOST), UNIX_PORT, source, reference)

    def mount(mut self, source: Source) raises Fault -> String:
        return mount_over(UnixConnector(self._socket), String(UNIX_HOST), UNIX_PORT, source)

    def release(mut self, source: Source) raises Fault:
        release_over(UnixConnector(self._socket), String(UNIX_HOST), UNIX_PORT, source)
