# =============================================================================
# test_front_conformance.mojo: komira's object-store conformance suite
# (komira_objectstore_conformance) on objectstore_s3's S3 store, over real
# TCP to the S3 front, which passes each request through to an upstream over
# the in-memory store. The front refuses a create of the bytes a key already
# holds (412), as S3 does, so the suite runs with `IdenticalPut.refused()`.
# The beta check runs the Rust release's runner against the front the same
# way (tests/test_rust_conformance.mojo).
# =============================================================================

from std.sys.info import CompilationTarget
from std.testing import assert_equal, assert_true

from async_rt.ops.waker_sink import NoopSink
from async_rt.reactor.reactor import BACKEND_EPOLL, BACKEND_KQUEUE, Reactor
from async_rt.runtime.runtime import PerCoreAsyncRuntime
from aws_core import AwsCredential, FixedClock, StaticCredsSource
from http_client.client import HttpClientConfig
from http_core.transport.kernel_tcp import KernelTcpConnector
from komira_objectstore_conformance import IdenticalPut, run_suite
from objectstore import Path, SharedInMemoryConditionalStore
from objectstore_s3 import AddressingStyle, S3ConditionalStore, S3Config
from retry import Backoff, Jitter, RetryPolicy
from tierstore_front.testing import BUCKET, KEY_ID, NOW, SECRET, memory_endpoint, served

comptime ALL_PASS = (
    "PASS claims\n"
    + "PASS create-only\n"
    + "PASS identical-put\n"
    + "PASS create-race\n"
    + "PASS streamed\n"
    + "PASS range\n"
    + "PASS head\n"
    + "PASS delete\n"
    + "PASS list\n"
    + "PASS pages\n"
)

comptime _Client = S3ConditionalStore[PerCoreAsyncRuntime[NoopSink], KernelTcpConnector, StaticCredsSource, FixedClock]


def _mk_tcp() raises -> KernelTcpConnector:
    return KernelTcpConnector.new()


def _reactor() raises -> Reactor[NoopSink]:
    """A reactor on the host's own backend, for the store to send its
    requests on."""
    comptime if CompilationTarget.is_linux():
        return Reactor[NoopSink](NoopSink(_placeholder=UInt8(0)), BACKEND_EPOLL)
    return Reactor[NoopSink](NoopSink(_placeholder=UInt8(0)), BACKEND_KQUEUE)


def _client(port: UInt16) raises -> _Client:
    var config = S3Config(
        "us-east-1",
        endpoint=String("http://127.0.0.1:", Int(port)),
        addressing=AddressingStyle.path(),
        retry=RetryPolicy(
            Backoff(initial_ms=1, multiplier=2.0, max_ms=2, jitter=Jitter.full()),
            max_attempts=1,
            deadline_ms=Int64(60_000),
        ),
    )
    var creds = StaticCredsSource(AwsCredential(String(KEY_ID), String(SECRET), String("")))
    return _Client.built(String(BUCKET), config^, _mk_tcp, _reactor, HttpClientConfig.defaults(), creds^, FixedClock(NOW))


def test_the_front_passes_every_case_of_the_object_store_suite() raises:
    """Every case passes, in the suite's order, through a front of two
    threads; the run leaves nothing under its root, as the client lists it
    through the front and as the upstream's store holds it. Catches: any verb
    the front answers otherwise than an S3 store does."""
    var mem = SharedInMemoryConditionalStore()
    var front = served("front-suite", memory_endpoint(mem), threads=2)
    var store = _client(front.port)
    var report = run_suite(store, String("suite/"), IdenticalPut.refused())
    var left = store.list_page(Path.parse("suite/"), None, 1000)
    front.stop()
    assert_equal(String(report), String(ALL_PASS))
    assert_true(report.passed())
    assert_equal(len(left.objects), 0, "the run left objects behind")
    assert_equal(len(mem.list_with_delimiter(Path.parse("suite/")).objects), 0, "the upstream kept objects")


def main() raises:
    test_the_front_passes_every_case_of_the_object_store_suite()
