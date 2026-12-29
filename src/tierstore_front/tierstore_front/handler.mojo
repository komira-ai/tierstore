# =============================================================================
# handler.mojo: one request of the S3 front.
#
# `FrontHandler[S, C, K]` is the http_server dispatcher of a thread of the
# front. Each request is:
#
# 1. counted through the service's `RequestGate` (tierstore_service) until
#    its answer is made, so a drain waits for it. A request that comes after
#    the settle, before its thread has seen the settle and stopped taking
#    connections (front.mojo), is served all the same and not counted, as
#    the Rust release's door serves the connections queued at the settle;
# 2. given its length: the length of its body's data, as its head states it
#    (`x-amz-decoded-content-length` for an aws-chunked body, else
#    `Content-Length`), is declared to the front's store, which a write
#    takes (store.mojo); s3_server checks the body against those headers;
# 3. answered by komira's `S3Handler` over the front's store.
# =============================================================================

from async_rt.reactor.reactor import Reactor
from async_rt.runtime.runtime_trait import Runtime
from aws_core import AwsClock
from clock import Clock
from http_core.codec.types import HttpRequest, HttpResponse
from http_server.dispatch_streamed import StreamedRequestDispatcher
from http_server.request_body import RequestBodyReader
from objectstore import RefinedStore
from s3_server import S3Handler, S3ServerConfig
from tierstore_service import RequestGate

from .store import FrontStore, NONE_DECLARED

def declared_length(req: HttpRequest) -> Int64:
    """The length of the data of `req`'s body as its head states it, or
    `NONE_DECLARED` when it states none or one that is not a length."""
    var decoded = Optional[String]()
    var plain = Optional[String]()
    for kv in req.headers.items():
        var name = kv.key.lower()
        if name == "x-amz-decoded-content-length":
            decoded = Optional[String](kv.value)
        elif name == "content-length":
            plain = Optional[String](kv.value)
    var text = decoded.value() if decoded else (plain.value() if plain else String(""))
    if text.byte_length() == 0 or text.byte_length() > 18:
        return NONE_DECLARED
    var n: Int64 = 0
    for b in text.as_bytes():
        if b < UInt8(ord("0")) or b > UInt8(ord("9")):
            return NONE_DECLARED
        n = n * 10 + Int64(b - UInt8(ord("0")))
    return n


struct FrontHandler[S: RefinedStore, C: Clock, K: AwsClock & Movable & Deinitable](StreamedRequestDispatcher):
    """A request of the front: counted by the gate, its length declared, and
    answered by s3_server over the front's store (module header)."""

    var s3: S3Handler[FrontStore[Self.S, Self.C], Self.K]
    var gate: RequestGate

    def __init__(out self, var config: S3ServerConfig, var store: FrontStore[Self.S, Self.C], var clock: Self.K, gate: RequestGate):
        self.s3 = S3Handler[FrontStore[Self.S, Self.C], Self.K](config^, store^, clock^)
        self.gate = gate.copy()

    def dispatch_streamed[
        RT: Runtime
    ](mut self, mut reactor: Reactor[RT.Sink], var req: HttpRequest, mut body: RequestBodyReader) raises -> HttpResponse:
        var admitted = self.gate.admit()
        self.s3.store.declare(declared_length(req))
        var answer = self.s3.dispatch_streamed[RT](reactor, req^, body)
        self.s3.store.declare(NONE_DECLARED)
        _ = admitted^
        return answer^
