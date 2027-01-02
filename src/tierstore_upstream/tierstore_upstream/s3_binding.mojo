# =============================================================================
# s3_binding.mojo: an upstream over S3 endpoints.
#
# `s3_upstream` builds an `Upstream` whose endpoints are komira's S3 store
# (objectstore_s3's `S3ConditionalStore`), one for each endpoint URL of one
# logical store: the bucket, the region and the key are the same on each.
# The store dials plain TCP (http_core's `KernelTcpConnector`), so an
# endpoint is an `http://` URL; another is refused by name. Each store
# sends a request once (komira's retry policy of one attempt): sending it
# again, to the same endpoint or the next, is the upstream's to decide
# (upstream.mojo). Each store addresses the bucket by path, as SeaweedFS and
# any store on an address of its own needs; it waits at most
# `request_timeout_ms` for an answer. The upstream reads the time of its
# health and its pending work from a `MonotonicClock`, and each store signs
# with the clock it is given (`SystemAwsClock` in a service, a fixed one in
# a test).
# =============================================================================

from std.sys.info import CompilationTarget

from async_rt.ops.waker_sink import NoopSink
from async_rt.reactor.reactor import BACKEND_EPOLL, BACKEND_KQUEUE, Reactor
from async_rt.runtime.runtime import PerCoreAsyncRuntime
from aws_core import AwsClock, AwsCredential, StaticCredsSource
from clock import MonotonicClock
from containers.slab import Slab
from http_client.client import HttpClientConfig
from http_core.transport.kernel_tcp import KernelTcpConnector
from objectstore_s3 import AddressingStyle, S3ConditionalStore, S3Config
from retry import Backoff, Jitter, RetryPolicy

from .upstream import Upstream, UpstreamTuning

comptime US_PER_MS = 1000


@fieldwise_init
struct S3Store(Copyable, Movable):
    """One logical S3 store: its endpoint URLs, its bucket and region, and
    the key its requests are signed with."""

    var endpoints: List[String]
    var bucket: String
    var region: String
    var key_id: String
    var secret: String
    var request_timeout_ms: Int


comptime _RT = PerCoreAsyncRuntime[NoopSink]
"""The runtime whose reactors an endpoint sends its requests on."""


def _connector() raises -> KernelTcpConnector:
    return KernelTcpConnector.new()


def _reactor() raises -> Reactor[NoopSink]:
    """A reactor on the host's own backend, for the store to send its
    requests on."""
    comptime if CompilationTarget.is_linux():
        return Reactor[NoopSink](NoopSink(_placeholder=UInt8(0)), BACKEND_EPOLL)
    return Reactor[NoopSink](NoopSink(_placeholder=UInt8(0)), BACKEND_KQUEUE)


def _endpoint[
    K: AwsClock & Copyable & Deinitable
](store: S3Store, url: String, clock: K) raises -> S3ConditionalStore[_RT, KernelTcpConnector, StaticCredsSource, K]:
    if not url.startswith("http://"):
        raise Error(
            String("UpstreamError: the endpoint ", url, " is not an http:// URL; this release's S3 store dials plain TCP")
        )
    var config = S3Config(
        store.region,
        endpoint=url,
        addressing=AddressingStyle.path(),
        retry=RetryPolicy(
            Backoff(initial_ms=1, multiplier=2.0, max_ms=2, jitter=Jitter.full()),
            max_attempts=1,
            deadline_ms=Int64(store.request_timeout_ms),
        ),
    )
    var http = HttpClientConfig.defaults()
    http.request_timeout_us = store.request_timeout_ms * US_PER_MS
    var creds = StaticCredsSource(AwsCredential(store.key_id, store.secret, String("")))
    return S3ConditionalStore[_RT, KernelTcpConnector, StaticCredsSource, K].built(
        store.bucket, config^, _connector, _reactor, http, creds^, clock.copy()
    )


def s3_upstream[
    K: AwsClock & Copyable & Deinitable
](store: S3Store, tuning: UpstreamTuning, clock: K) raises -> Upstream[
    S3ConditionalStore[_RT, KernelTcpConnector, StaticCredsSource, K], MonotonicClock
]:
    """An upstream over each endpoint of `store`, in order, with `tuning`,
    its requests signed at the time `clock` reads. Refuses an endpoint that
    is not an `http://` URL, and what the upstream refuses."""
    var endpoints = Slab[S3ConditionalStore[_RT, KernelTcpConnector, StaticCredsSource, K]](
        capacity=max(len(store.endpoints), 1)
    )
    for url in store.endpoints:
        endpoints.append(_endpoint(store, url, clock))
    return Upstream[S3ConditionalStore[_RT, KernelTcpConnector, StaticCredsSource, K], MonotonicClock](
        endpoints^, MonotonicClock(), tuning
    )
