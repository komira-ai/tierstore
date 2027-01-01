# =============================================================================
# test_probes.mojo: `/healthz`, `/readyz` and the live gauges of `/metricz`
# on the S3 listener.
#
# As the Rust release answers them (crates/tierstore/src/server/mod.rs,
# `probe` and `ready_text`): a GET or a HEAD of the path on a host that is
# not a bucket's is not signed and is answered `text/plain`; `/healthz` is
# 200 `ok`; `/readyz` is 200 with the ready body until the drain begins and
# then 503 `draining`; on a bucket's virtual host the path is a key. The
# live gauges (tierstore_service's `LiveGauges`) are the five series of
# `/metricz` that the black-box case t3-stall reads.
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true

from objectstore import SharedInMemoryConditionalStore
from tierstore_service import LiveGauges
from tierstore_front.testing import Client, body_of, header_of, memory_endpoint, served, status_of


def _unsigned(method: String, path: String, host: String) -> List[UInt8]:
    var wire = String(method, " ", path, " HTTP/1.1\r\nHost: ", host, "\r\nContent-Length: 0\r\n\r\n")
    var out = List[UInt8]()
    out.extend(Span(wire.as_bytes()))
    return out^


def _own(port: UInt16) -> String:
    return String("127.0.0.1:", Int(port))


def _line_of(page: String, series: String) -> String:
    """The sample line of `series` (its name and labels, as written) with its
    value, or "" when the page has none."""
    for line in page.split("\n"):
        if line.startswith(series + " "):
            return String(line)
    return String()


def test_healthz_is_ok_before_and_after_the_drain_begins() raises:
    """An unsigned GET of `/healthz` is 200, `text/plain`, `ok`, and stays so
    once the drain has begun: the process runs. Catches: the probe sent to
    s3_server (403 for want of a signature), and a health that follows the
    readiness."""
    var mem = SharedInMemoryConditionalStore()
    var front = served("probe-healthz", memory_endpoint(mem), 'drain_lb_wait = "1s"\n')
    var client = Client(front.port)
    var answer = client.exchange(_unsigned("GET", "/healthz", _own(front.port)), False)
    assert_equal(status_of(answer), "200 OK")
    assert_equal(header_of(answer, "content-type"), "text/plain")
    assert_equal(body_of(answer), "ok")
    front.service.begin_drain(0)
    var later = client.exchange(_unsigned("GET", "/healthz", _own(front.port)), False)
    assert_equal(status_of(later), "200 OK")
    assert_equal(body_of(later), "ok")
    front.stop()


def test_readyz_says_ready_until_the_drain_begins_then_draining() raises:
    """An unsigned GET of `/readyz` is 200 `ready` while the service serves;
    once `begin_drain` has been called (the load balancer still moving
    clients away, the listener still open) it is 503 `draining`, both
    `text/plain`. Catches: a readiness fixed at 200, and one that waits for
    the settle."""
    var mem = SharedInMemoryConditionalStore()
    var front = served("probe-readyz", memory_endpoint(mem), 'drain_lb_wait = "1s"\n')
    var client = Client(front.port)
    var ready = client.exchange(_unsigned("GET", "/readyz", _own(front.port)), False)
    assert_equal(status_of(ready), "200 OK")
    assert_equal(header_of(ready, "content-type"), "text/plain")
    assert_equal(body_of(ready), "ready")
    front.service.begin_drain(0)
    var draining = client.exchange(_unsigned("GET", "/readyz", _own(front.port)), False)
    assert_equal(status_of(draining), "503 Service Unavailable")
    assert_equal(header_of(draining, "content-type"), "text/plain")
    assert_equal(body_of(draining), "draining")
    front.stop()


def test_the_ready_body_given_at_start_is_the_body_of_readyz() raises:
    """With `ready read-only` and `ready read-write` given at the start, a
    GET of `/readyz` carries that body (what the update hook reads back); the
    503 of a drain still says `draining`. Catches: a body fixed at `ready`."""
    var bodies = List[String]()
    bodies.append(String("ready read-only"))
    bodies.append(String("ready read-write"))
    for ready_body in bodies:
        var mem = SharedInMemoryConditionalStore()
        var front = served(
            "probe-body", memory_endpoint(mem), 'drain_lb_wait = "1s"\n', ready_body=ready_body
        )
        var client = Client(front.port)
        var ready = client.exchange(_unsigned("GET", "/readyz", _own(front.port)), False)
        assert_equal(status_of(ready), "200 OK")
        assert_equal(body_of(ready), ready_body)
        front.service.begin_drain(0)
        var draining = client.exchange(_unsigned("GET", "/readyz", _own(front.port)), False)
        assert_equal(status_of(draining), "503 Service Unavailable")
        assert_equal(body_of(draining), "draining")
        front.stop()


def test_a_head_of_a_probe_has_the_length_and_no_body() raises:
    """A HEAD of `/healthz` and of `/readyz` (ready and draining) has the
    status and the content length of the GET's body and no body. Catches: a
    body sent after the head of a HEAD's answer, and a length of zero."""
    var mem = SharedInMemoryConditionalStore()
    var front = served("probe-head", memory_endpoint(mem), 'drain_lb_wait = "1s"\n', ready_body="ready read-only")
    var client = Client(front.port)
    var health = client.exchange(_unsigned("HEAD", "/healthz", _own(front.port)), True)
    assert_equal(status_of(health), "200 OK")
    assert_equal(header_of(health, "content-length"), "2")
    assert_equal(body_of(health), "")
    var ready = client.exchange(_unsigned("HEAD", "/readyz", _own(front.port)), True)
    assert_equal(status_of(ready), "200 OK")
    assert_equal(header_of(ready, "content-length"), "15")
    assert_equal(body_of(ready), "")
    front.service.begin_drain(0)
    var draining = client.exchange(_unsigned("HEAD", "/readyz", _own(front.port)), True)
    assert_equal(status_of(draining), "503 Service Unavailable")
    assert_equal(header_of(draining, "content-length"), "8")
    assert_equal(body_of(draining), "")
    front.stop()


def test_a_probe_path_on_a_buckets_host_or_with_another_method_is_an_s3_request() raises:
    """On the virtual host of the bucket the paths `/healthz` and `/readyz`
    are keys named `healthz` and `readyz`, which s3_server refuses unsigned
    with an error document; a PUT of either, and a GET of a longer path, are
    S3 requests too. A query does not stop the probe. Catches: a probe
    answered where a key may be called `readyz`, for a method that writes,
    or for a longer path."""
    var mem = SharedInMemoryConditionalStore()
    var front = served("probe-s3", memory_endpoint(mem), 'domains = ["s3.test"]\n')
    var client = Client(front.port)
    var own = _own(front.port)
    var bucket = String("build-cas.s3.test:", Int(front.port))
    var cases = List[List[UInt8]]()
    cases.append(_unsigned("GET", "/readyz", bucket))
    cases.append(_unsigned("GET", "/healthz", bucket))
    cases.append(_unsigned("PUT", "/readyz", own))
    cases.append(_unsigned("PUT", "/healthz", own))
    cases.append(_unsigned("GET", "/readyz/x", own))
    cases.append(_unsigned("GET", "/healthz/x", own))
    for request in cases:
        var answer = client.exchange(request, False)
        assert_false(status_of(answer) == "200 OK", answer)
        assert_true("<Code>" in body_of(answer), answer)
    var queried = client.exchange(_unsigned("GET", "/readyz?x=1", own), False)
    assert_equal(status_of(queried), "200 OK")
    assert_equal(body_of(queried), "ready")
    front.stop()


def test_metricz_without_gauges_has_none_of_the_five_series() raises:
    """A front started without `LiveGauges` renders none of the families of
    the five series. Catches: the blocks turned on with nothing to set them,
    which would show zeros for figures nothing counts."""
    var mem = SharedInMemoryConditionalStore()
    var front = served("probe-nogauges", memory_endpoint(mem))
    var client = Client(front.port)
    var page = body_of(client.exchange(_unsigned("GET", "/metricz", _own(front.port)), False))
    assert_true("tierstore_build_info" in page)
    assert_false("tierstore_provider_preparing" in page, page)
    assert_false("tierstore_resource_held" in page, page)
    assert_false("tierstore_resource_budget" in page, page)
    assert_false("tierstore_blocking_threads" in page, page)
    front.stop()


def test_metricz_with_gauges_shows_the_five_series_set_from_another_thread() raises:
    """A front started with `LiveGauges` shows `tierstore_provider_preparing`,
    `tierstore_resource_held{resource="sources"}`, `tierstore_resource_budget{resource="sources"}`,
    `tierstore_blocking_threads` and `tierstore_blocking_threads_limit` at the
    values set through the handle (zero before any set), and a later set shows
    at the next scrape, on every thread of the front. Catches: figures copied
    once at the start, a label set the case t3-stall does not parse, and a
    page with the blocks that fails to render."""
    var mem = SharedInMemoryConditionalStore()
    var gauges = LiveGauges()
    var front = served("probe-gauges", memory_endpoint(mem), threads=2, gauges=gauges)
    var client = Client(front.port)
    var url = _own(front.port)
    var held = String('tierstore_resource_held{resource="sources"}')
    var budget = String('tierstore_resource_budget{resource="sources"}')
    var before = body_of(client.exchange(_unsigned("GET", "/metricz", url), False))
    assert_equal(_line_of(before, "tierstore_provider_preparing"), "tierstore_provider_preparing 0")
    assert_equal(_line_of(before, held), held + " 0")
    assert_equal(_line_of(before, "tierstore_blocking_threads"), "tierstore_blocking_threads 0")
    assert_true("# TYPE tierstore_build_info gauge" in before)
    gauges.set_preparing(3)
    gauges.set_sources(5, 64)
    gauges.set_blocking(7, 512)
    for _ in range(4):  # the threads of the front each hold a page of their own
        var page = body_of(client.exchange(_unsigned("GET", "/metricz", url), False))
        assert_equal(_line_of(page, "tierstore_provider_preparing"), "tierstore_provider_preparing 3")
        assert_equal(_line_of(page, held), held + " 5")
        assert_equal(_line_of(page, budget), budget + " 64")
        assert_equal(_line_of(page, "tierstore_blocking_threads"), "tierstore_blocking_threads 7")
        assert_equal(
            _line_of(page, "tierstore_blocking_threads_limit"), "tierstore_blocking_threads_limit 512"
        )
        assert_true("tierstore_build_info" in page)
    gauges.set_preparing(0)
    var after = body_of(client.exchange(_unsigned("GET", "/metricz", url), False))
    assert_equal(_line_of(after, "tierstore_provider_preparing"), "tierstore_provider_preparing 0")
    front.stop()


def main() raises:
    test_healthz_is_ok_before_and_after_the_drain_begins()
    test_readyz_says_ready_until_the_drain_begins_then_draining()
    test_the_ready_body_given_at_start_is_the_body_of_readyz()
    test_a_head_of_a_probe_has_the_length_and_no_body()
    test_a_probe_path_on_a_buckets_host_or_with_another_method_is_an_s3_request()
    test_metricz_without_gauges_has_none_of_the_five_series()
    test_metricz_with_gauges_shows_the_five_series_set_from_another_thread()
