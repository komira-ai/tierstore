# =============================================================================
# s3_store.mojo: the `TreeStore` of a put to the S3 front of the node, over
# komira's `objectstore_s3` (crates/tierstore/src/server/verbs/tree.rs,
# `Node::store`).
#
# The node's front, `http://<address>`, addressed by path, signed with SigV4
# for the node's region by the key the put was given. HEAD is `head`, a
# create is `put_stream_sha256` under `If-None-Match: *` with the body read
# in pieces of 1 MiB and its SHA-256 named in `x-amz-checksum-sha256` (a body
# over 8 MiB goes up in parts, each with its own), DELETE is `delete`, and a
# listing is `list_page`. A bounded read (the mount provider's) is a HEAD,
# then a GET of an object within the bound; an object gone between the two is
# missing. komira's client tries nothing again
# (`max_attempts = 1`): the put tries each request again itself, by its own
# rule, as the Rust release does.
# =============================================================================

from std.collections import Optional
from std.sys.info import CompilationTarget

from async_rt.ops.waker_sink import NoopSink
from async_rt.reactor.reactor import BACKEND_EPOLL, BACKEND_KQUEUE, Reactor
from async_rt.runtime.runtime import PerCoreAsyncRuntime
from aws_core import AwsCredential, StaticCredsSource, SystemAwsClock
from http_client.client import HttpClientConfig
from http_core.transport.io_stream import Connector
from objectstore.path import Path
from objectstore.refined_store import ListCursor
from objectstore.types import STORE_ERR_NOT_FOUND, StoreError, WritePrecondition
from objectstore_s3 import AddressingStyle, S3ConditionalStore, S3Config
from retry import Backoff, Jitter, RetryPolicy
from tstr_codec import TreeDigest

from .folder_tree import READ_BYTES
from .store import Body, Fetched, KeyPage, ObjectReader, TreeStore

comptime PAGE_KEYS = 1000
"""The most keys of a page of a listing."""
comptime _RT = PerCoreAsyncRuntime[NoopSink]
"""The runtime whose reactors the store sends its requests on."""


def _reactor() raises -> Reactor[NoopSink]:
    """A reactor on the host's own backend, for the store to send its
    requests on."""
    comptime if CompilationTarget.is_linux():
        return Reactor[NoopSink](NoopSink(_placeholder=UInt8(0)), BACKEND_EPOLL)
    return Reactor[NoopSink](NoopSink(_placeholder=UInt8(0)), BACKEND_KQUEUE)


struct S3TreeStore[C: Connector](Movable, ObjectReader, TreeStore):
    """The bucket of the node's S3 front, through connections that
    `mk_connector` makes."""

    var _store: S3ConditionalStore[_RT, Self.C, StaticCredsSource, SystemAwsClock]

    def __init__(
        out self,
        endpoint: String,
        region: String,
        bucket: String,
        id: String,
        secret: String,
        mk_connector: def () raises thin -> Self.C,
    ) raises:
        var config = S3Config(
            region,
            endpoint=endpoint,
            addressing=AddressingStyle.path(),
            retry=RetryPolicy(
                Backoff(initial_ms=1, multiplier=2.0, max_ms=1, jitter=Jitter.full()),
                max_attempts=1,
                deadline_ms=Int64(60_000),
            ),
        )
        try:
            self._store = S3ConditionalStore[_RT, Self.C, StaticCredsSource, SystemAwsClock].built(
                bucket,
                config^,
                mk_connector,
                _reactor,
                HttpClientConfig.defaults(),
                StaticCredsSource(AwsCredential(id, secret, String(""))),
                SystemAwsClock(),
            )
        except e:
            raise Error(String("the S3 client: ", e))

    def length(mut self, key: String) raises -> Optional[UInt64]:
        try:
            return UInt64(Int(self._store.head(Path.parse(key)).size))
        except e:
            var said = String(e)
            if StoreError.kind_of(said) == STORE_ERR_NOT_FOUND:
                return None
            raise Error(said)

    def read(mut self, key: String, most: UInt64) raises -> Fetched:
        var size = self.length(key)
        if not size:
            return Fetched.missing()
        if size.value() > most:
            return Fetched.too_large()
        var bytes: List[UInt8]
        try:
            bytes = self._store.get(Path.parse(key))
        except e:
            var said = String(e)
            if StoreError.kind_of(said) == STORE_ERR_NOT_FOUND:
                return Fetched.missing()
            raise Error(said)
        # An object written again between the HEAD and the GET.
        if UInt64(len(bytes)) > most:
            return Fetched.too_large()
        return Fetched(True, False, bytes^)

    def create(mut self, key: String, size: UInt64, mut body: Body, sha256: TreeDigest) raises:
        var named = Array[UInt8, 32](fill=UInt8(0))
        for i in range(32):
            named[i] = sha256.byte(i)
        _ = self._store.put_stream_sha256(Path.parse(key), WritePrecondition.if_none_match_star(), READ_BYTES, body, named)

    def remove(mut self, key: String) raises:
        self._store.delete(Path.parse(key))

    def page(mut self, prefix: String, after: Optional[String]) raises -> KeyPage:
        var start = Optional[ListCursor](None)
        if after:
            start = ListCursor(after.value())
        var page = self._store.list_page(Path.parse(prefix), start, PAGE_KEYS)
        var keys = List[String]()
        for i in range(len(page.objects)):
            keys.append(page.objects[i].location.copy())
        var next = Optional[String](None)
        if page.next:
            next = page.next.value().token.copy()
        return KeyPage(keys^, next^)
