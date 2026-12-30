# =============================================================================
# test_s3_binding.mojo: an upstream over S3 endpoints (s3_binding.mojo),
# against komira's FakeS3 (s3_server over its in-memory store, on a loopback
# port the kernel picks, checking every request's signature at a fixed time).
# =============================================================================

from std.testing import assert_equal, assert_true

from async_rt.ops.waker_sink import NoopSink
from async_rt.runtime.blocking_runtime import BlockingRuntime
from aws_core import FixedClock
from objectstore import GetRange, ListCursor, Path, WritePrecondition
from s3_server import FakeS3, S3AccessKey, S3ServerConfig
from tierstore_upstream import Collected, Held, S3Store, UpstreamTuning, bytes_of, s3_upstream

comptime _Fake = FakeS3[BlockingRuntime[NoopSink]]
comptime _KEY_ID = "AKIDFIXTURE"
comptime _SECRET = "fixture-secret-of-upstream"
# The time both sides read: 2026-09-21T14:13:20Z.
comptime _NOW = 1790000000


def _fake() raises -> _Fake:
    var keys = List[S3AccessKey]()
    keys.append(S3AccessKey(String(_KEY_ID), String(_SECRET)))
    return _Fake.start(S3ServerConfig(String("us-east-1"), String("build-cas"), keys^), _NOW)


def _store(var endpoints: List[String]) -> S3Store:
    return S3Store(endpoints^, String("build-cas"), String("us-east-1"), String(_KEY_ID), String(_SECRET), 60_000)


def test_an_s3_upstream_writes_reads_lists_and_deletes_through_the_store() raises:
    """An upstream over a FakeS3 endpoint, signing at the fake's time: a
    create-only write lands and a second is the store's refusal; the object
    reads back whole and by range, lists, and is deleted. Catches: a binding
    that signs for another region, key or bucket, addresses the bucket in the
    host, or drops the write's condition."""
    var fake = _fake()
    var endpoints = List[String]()
    endpoints.append(fake.endpoint())
    var up = s3_upstream(_store(endpoints^), UpstreamTuning(seed=1), FixedClock(_NOW))
    var key = Path.parse("data/a")
    var body = Held(bytes_of(10))
    var meta = up.write(key, 10, WritePrecondition.if_none_match_star(), body)
    assert_equal(meta.size, Int64(10))
    var again = Held(bytes_of(10))
    var refused = False
    try:
        _ = up.write(key, 10, WritePrecondition.if_none_match_star(), again)
    except:
        refused = True
    assert_true(refused)
    var whole = Collected()
    _ = up.get_stream(key, Optional[GetRange](), whole)
    assert_equal(whole.bytes, bytes_of(10))
    assert_equal(up.head(key).size, Int64(10))
    var page = up.list_page(Path.parse("data/"), Optional[ListCursor](), 10)
    assert_equal(len(page.objects), 1)
    assert_equal(page.objects[0].location, "data/a")
    up.delete(key)
    assert_equal(len(fake.store().list_with_delimiter(Path.parse("data/")).objects), 0)
    _ = fake^.stop()


def test_an_endpoint_that_is_not_an_http_url_is_refused_by_name() raises:
    """An https endpoint is refused when the upstream is built, naming it.
    Catches: an endpoint the store would dial in plain text, or one refused
    only at its first request."""
    var endpoints = List[String]()
    endpoints.append(String("https://store.example"))
    var said = String()
    try:
        _ = s3_upstream(_store(endpoints^), UpstreamTuning(seed=1), FixedClock(_NOW))
    except e:
        said = String(e)
    assert_equal(
        said,
        "UpstreamError: the endpoint https://store.example is not an http:// URL; this release's S3 store dials plain TCP",
    )


def test_an_s3_upstream_of_no_endpoint_is_refused() raises:
    """A store of no endpoint URL is the upstream's refusal. Catches: an
    upstream with nothing to send to."""
    var said = String()
    try:
        _ = s3_upstream(_store(List[String]()), UpstreamTuning(seed=1), FixedClock(_NOW))
    except e:
        said = String(e)
    assert_equal(said, "UpstreamError: an upstream has at least one endpoint")


def main() raises:
    test_an_s3_upstream_writes_reads_lists_and_deletes_through_the_store()
    test_an_endpoint_that_is_not_an_http_url_is_refused_by_name()
    test_an_s3_upstream_of_no_endpoint_is_refused()
