# =============================================================================
# provider_front.mojo: the mount provider as gRPC calls, under its two
# package names (the Rust release's crates/tierstore/src/server/provider/
# service.rs and listener.rs, `renamed`).
#
# `ProviderFront` is a komira `GrpcDispatch` (and a `GrpcStreamDispatch` that
# has no streams), the shape komira's `HttpServer` takes. A call's path names
# the package, the service and the method:
#
#   /tierstore.mount.v1.MountProvider/<method>         (the current name)
#   /jobscheduler.provider.v1.MountProvider/<method>   (the name before it,
#                                                       served the same way)
#
# with the method one of Prepare, Mount, Release and Sweep. Any other path, a
# method of neither name or a service that only begins like one, is answered
# UNIMPLEMENTED, as tonic answers it. The body is one gRPC message, not
# compressed, of the content type `application/grpc` (or `+proto`); another
# content type is UNIMPLEMENTED. A body that is not one message, or whose
# protobuf bytes do not read, is INTERNAL (a compressed one is UNIMPLEMENTED:
# komira's reader says so). A refusal of the provider is its status
# (INVALID_ARGUMENT, FAILED_PRECONDITION or UNAVAILABLE) and its reason, at
# most 256 bytes, percent-encoded in `grpc-message` as gRPC writes it.
# =============================================================================

from std.collections import Optional

from connect import (
    GRPC_CONTENT_TYPE_PROTO,
    GRPC_STATUS_INTERNAL,
    GRPC_STATUS_OK,
    GRPC_STATUS_UNIMPLEMENTED,
    CODEC_ID_GRPC,
    codec_id_for_content_type,
    grpc_decode_unary,
    grpc_encode_unary,
    grpc_percent_encode_message,
)
from http_core.transport.grpc_emit import (
    GRPC_KIND_UNARY,
    GrpcDispatch,
    GrpcResponse,
    GrpcStreamDispatch,
    GrpcStreamResponse,
)
from http_core.transport.grpc_metadata import GrpcMetadata

from .provider import MountProvider
from .provider_error import ProviderError, bounded_reason
from .provider_wire import (
    LEGACY_PACKAGE,
    PACKAGE,
    SERVICE,
    MountResponse,
    PrepareRequest,
    SourceRequest,
    SweepRequest,
    PrepareStep,
    sweep_response,
)
from .seams import Ticks
from .store import ObjectReader

def is_method(name: String) -> Bool:
    """Whether `name` is a method of the service: Prepare, Mount, Release or
    Sweep."""
    return name == "Prepare" or name == "Mount" or name == "Release" or name == "Sweep"


def method_of(path: String) -> Optional[String]:
    """The method a call's path names under either package name, none for a
    path of neither."""
    var current = String("/", PACKAGE, ".", SERVICE, "/")
    var legacy = String("/", LEGACY_PACKAGE, ".", SERVICE, "/")
    var method: String
    if path.startswith(current):
        method = String(path[byte = current.byte_length() :])
    elif path.startswith(legacy):
        method = String(path[byte = legacy.byte_length() :])
    else:
        return None
    if not is_method(method):
        return None
    return method^


struct ProviderFront[R: ObjectReader, T: Ticks](GrpcDispatch, GrpcStreamDispatch):
    """The gRPC calls of a `MountProvider`."""

    var provider: MountProvider[Self.R, Self.T]

    def __init__(out self, var provider: MountProvider[Self.R, Self.T]):
        self.provider = provider^

    def dispatch_grpc(
        mut self, path: String, content_type: String, metadata: GrpcMetadata, request_body: List[UInt8]
    ) -> GrpcResponse:
        """Answers one unary call. `metadata` is not read: no answer depends on
        a call's header fields."""
        var method = method_of(path)
        if not method:
            return _status(GRPC_STATUS_UNIMPLEMENTED, String())
        if codec_id_for_content_type(content_type) != CODEC_ID_GRPC:
            return _status(GRPC_STATUS_UNIMPLEMENTED, String("unsupported content-type"))
        var message = List[UInt8]()
        try:
            message.extend(grpc_decode_unary(Span(request_body)))
        except e:
            var said = String(e)
            if said.startswith("[grpc:12]"):
                return _status(GRPC_STATUS_UNIMPLEMENTED, said)
            return _status(GRPC_STATUS_INTERNAL, said)
        var answer: _Answer
        try:
            answer = self._call(method.value(), message)
        except e:
            return _status(GRPC_STATUS_INTERNAL, String("the request is not a message of the contract: ", e))
        if answer.code != GRPC_STATUS_OK:
            return _status(answer.code, answer.reason)
        return GrpcResponse(
            grpc_encode_unary(Span(answer.body)), 200, GRPC_STATUS_OK, String(), String(GRPC_CONTENT_TYPE_PROTO), True
        )

    def _call(mut self, method: String, message: List[UInt8]) raises -> _Answer:
        """The answer to `method` with the request `message`: the bytes of its
        message, or the provider's refusal. Raises the reader's error for
        bytes that do not read."""
        if method == "Prepare":
            var request = PrepareRequest.decode(Span(message))
            try:
                self.provider.prepare(request.source, request.tree_ref, request.mode)
            except e:
                return _Answer.refused(e)
            return _Answer.ok(List[UInt8]())
        if method == "Mount":
            var request = SourceRequest.decode(Span(message))
            try:
                var path = self.provider.mount(request.source)
                return _Answer.ok(MountResponse(path^, 0, List[PrepareStep]()).encode())
            except e:
                return _Answer.refused(e)
        if method == "Release":
            var request = SourceRequest.decode(Span(message))
            try:
                self.provider.release(request.source)
            except e:
                return _Answer.refused(e)
            return _Answer.ok(List[UInt8]())
        var request = SweepRequest.decode(Span(message))
        try:
            var released = self.provider.sweep(request.agent, request.keep, request.keep_attempts)
            return _Answer.ok(sweep_response(released))
        except e:
            return _Answer.refused(e)

    def dispatch_grpc_stream(
        mut self, path: String, content_type: String, kind: UInt8, metadata: GrpcMetadata, request_body: List[UInt8]
    ) -> GrpcStreamResponse:
        return GrpcStreamResponse.unimplemented()

    def grpc_stream_kind(self, path: String) -> UInt8:
        return GRPC_KIND_UNARY


@fieldwise_init
struct _Answer(Movable):
    """The answer to a call: OK and the bytes of its message, or a refusal's
    status and reason."""

    var code: UInt8
    var reason: String
    var body: List[UInt8]

    @staticmethod
    def ok(var body: List[UInt8]) -> _Answer:
        return _Answer(GRPC_STATUS_OK, String(), body^)

    @staticmethod
    def refused(error: ProviderError) -> _Answer:
        return _Answer(error.code, error.reason.copy(), List[UInt8]())


def _status(code: UInt8, reason: String) -> GrpcResponse:
    """An answer of no message, the status `code` and `reason` (cut to 256
    bytes, percent-encoded)."""
    return GrpcResponse(
        List[UInt8](),
        200,
        code,
        grpc_percent_encode_message(bounded_reason(reason)),
        String(GRPC_CONTENT_TYPE_PROTO),
        True,
    )
