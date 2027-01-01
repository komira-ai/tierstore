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
# 2. answered as a probe when it is a GET or a HEAD of the path `/healthz`,
#    `/readyz` or `/metricz` on a host that is not a bucket's, as the Rust
#    release answers those probes (crates/tierstore/src/server/mod.rs,
#    `probe`): not signed, `text/plain`, and for a HEAD the length of the
#    body and no body. `/healthz` is 200 `ok`; `/readyz` is 200 with the
#    ready body the front was started with (`ready`, `ready read-write` or
#    `ready read-only`) until the service's drain begins
#    (`RequestGate.ready`), then 503 `draining`; `/metricz` is 200 with the
#    page of tierstore_service's `Metricz`, which the thread holds, the live
#    gauges (`LiveGauges`) set on it first when the thread has them. On a
#    bucket's virtual host (`server.domains`) the path is a key, and any
#    other method or path goes on as an S3 request;
# 3. refused, when the front is a read cache (`local_cache.write_through =
#    false`, its default; front.mojo) and its method is neither GET nor HEAD:
#    403 `AccessDenied` with the Rust release's words (`READ_CACHE_WORDS`,
#    `S3Error::read_cache` in crates/tierstore/src/server/reply.rs), its body
#    read and dropped, nothing stored. The Rust release refuses every other
#    method of a read cache, copies and multipart calls included, in one
#    place, as here; it checks the request's signature first, which this
#    front leaves to s3_server, so a write to a read cache whose signature
#    is wrong is answered this 403 and not the signature's;
# 4. given its length: the length of its body's data, as its head states it
#    (`x-amz-decoded-content-length` for an aws-chunked body, else
#    `Content-Length`), is declared to the front's store, which a write
#    takes (store.mojo); s3_server checks the body against those headers;
# 5. answered by komira's `S3Handler` over the front's store.
# =============================================================================

from async_rt.reactor.reactor import Reactor
from async_rt.runtime.runtime_trait import Runtime
from aws_core import AwsClock
from clock import Clock
from http_core.codec.types import HTTP_METHOD_GET, HTTP_METHOD_HEAD, HttpRequest, HttpResponse
from http_server.dispatch_streamed import StreamedRequestDispatcher
from http_server.request_body import RequestBodyReader
from objectstore import RefinedStore
from s3_server import S3Error, S3Handler, S3ServerConfig
from s3_server.body import drain
from s3_server.handler import error_answer, request_id_text
from s3_server.request import TARGET_ROOT, resolve_target
from tierstore_service import LiveGauges, Metricz, RequestGate

from .store import FrontStore, NONE_DECLARED

comptime METRICZ_PATH = "/metricz"
"""The path of the page of the metric families."""
comptime HEALTHZ_PATH = "/healthz"
"""The path of the probe that says the process runs."""
comptime READYZ_PATH = "/readyz"
"""The path of the probe that says the process takes new work."""
comptime DRAINING_BODY = "draining"
"""The body of the 503 of `/readyz` once the drain has begun."""
comptime READ_CACHE_WORDS = (
    "This tierstore is a read cache: it does not accept writes; send them to the storage endpoint it reads from."
)
"""The message of the 403 `AccessDenied` a read cache answers a write with
(module header)."""
comptime _DRAIN_BYTES = 1 << 20
"""The most bytes of a probe's body read and dropped before its answer, as
s3_server drains the body of a request it refuses unread."""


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


def is_probe_of(req: HttpRequest, domains: List[String], path: String) raises -> Bool:
    """Whether `req` is the probe of `path` (module header): a GET or a HEAD
    of that path, its query aside, on a host that is not a bucket's virtual
    host under one of `domains`."""
    var method = req.method.code
    if method != HTTP_METHOD_GET and method != HTTP_METHOD_HEAD:
        return False
    if req.path != path:
        return False
    var host = String()
    for kv in req.headers.items():
        if kv.key.lower() == "host":
            host = kv.value.copy()
    return resolve_target(String("/"), host, domains).kind == TARGET_ROOT


def is_metricz(req: HttpRequest, domains: List[String]) raises -> Bool:
    """Whether `req` is the probe of `/metricz` (`is_probe_of`)."""
    return is_probe_of(req, domains, METRICZ_PATH)


def metricz_answer(var page: String, head: Bool) -> HttpResponse:
    """The answer to the probe: 200, `text/plain`, the page as its body, or
    for a HEAD its length and no body (http_server sends whatever body it is
    given, even to a HEAD)."""
    return probe_answer(Int32(200), page^, head)


def probe_answer(status: Int32, var text: String, head: Bool) -> HttpResponse:
    """The answer to a probe: `status`, `text/plain`, `text` as its body, or
    for a HEAD its length and no body."""
    var answer = HttpResponse.ok(text^)
    answer.status = status
    if head:
        answer.body = List[UInt8]()
    return answer^


struct FrontHandler[S: RefinedStore, C: Clock, K: AwsClock & Movable & Deinitable](StreamedRequestDispatcher):
    """A request of the front: counted by the gate, its length declared, and
    answered by s3_server over the front's store (module header)."""

    var s3: S3Handler[FrontStore[Self.S, Self.C], Self.K]
    var gate: RequestGate
    var page: Metricz
    var domains: List[String]
    var ready_body: String
    var gauges: Optional[LiveGauges]
    var read_cache: Bool

    def __init__(
        out self,
        var config: S3ServerConfig,
        var store: FrontStore[Self.S, Self.C],
        var clock: Self.K,
        gate: RequestGate,
        var page: Metricz,
        var ready_body: String = String("ready"),
        gauges: Optional[LiveGauges] = None,
        read_cache: Bool = False,
    ):
        self.ready_body = ready_body^
        self.gauges = gauges
        self.read_cache = read_cache
        self.domains = config.virtual_host_domains.copy()
        self.s3 = S3Handler[FrontStore[Self.S, Self.C], Self.K](config^, store^, clock^)
        self.gate = gate.copy()
        self.page = page^

    def dispatch_streamed[
        RT: Runtime
    ](mut self, mut reactor: Reactor[RT.Sink], var req: HttpRequest, mut body: RequestBodyReader) raises -> HttpResponse:
        var admitted = self.gate.admit()
        var head = req.method.code == HTTP_METHOD_HEAD
        if is_probe_of(req, self.domains, HEALTHZ_PATH):
            drain(body, _DRAIN_BYTES)
            _ = admitted^
            return probe_answer(Int32(200), String("ok"), head)
        if is_probe_of(req, self.domains, READYZ_PATH):
            drain(body, _DRAIN_BYTES)
            _ = admitted^
            if self.gate.ready():
                return probe_answer(Int32(200), self.ready_body.copy(), head)
            return probe_answer(Int32(503), String(DRAINING_BODY), head)
        if is_metricz(req, self.domains):
            drain(body, _DRAIN_BYTES)
            if self.gauges:
                self.gauges.value().apply(self.page)
            var probe = metricz_answer(self.page.render(), head)
            _ = admitted^
            return probe^
        if self.read_cache and req.method.code != HTTP_METHOD_GET and not head:
            drain(body, _DRAIN_BYTES)
            # The id is the S3 handler's next, as its own refusals take one.
            self.s3.requests += 1
            var request_id = request_id_text(self.s3.requests)
            var refusal = error_answer(S3Error(String("AccessDenied"), String(READ_CACHE_WORDS)), req.path, request_id)
            refusal.headers[String("x-amz-request-id")] = request_id
            _ = admitted^
            return refusal^
        self.s3.store.declare(declared_length(req))
        var answer = self.s3.dispatch_streamed[RT](reactor, req^, body)
        self.s3.store.declare(NONE_DECLARED)
        _ = admitted^
        return answer^
