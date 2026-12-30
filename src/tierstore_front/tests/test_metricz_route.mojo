# =============================================================================
# test_metricz_route.mojo: `GET /metricz` on the S3 listener.
#
# As the Rust release answers it (crates/tierstore/src/server/mod.rs,
# `probe`): a GET or a HEAD of the path `/metricz` on a host that is not a
# bucket's is not signed and is answered 200, `text/plain`, with the page
# of the families the process has (tierstore_service's `Metricz`); on a
# bucket's virtual host the path is a key, and any other method is an S3
# request like the rest.
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true

from objectstore import SharedInMemoryConditionalStore
from tierstore_service import MetriczBlocks
from tierstore_front.testing import Client, body_of, fixture_build, header_of, memory_endpoint, served, status_of


def _unsigned(method: String, path: String, host: String) -> List[UInt8]:
    var wire = String(method, " ", path, " HTTP/1.1\r\nHost: ", host, "\r\nContent-Length: 0\r\n\r\n")
    var out = List[UInt8]()
    out.extend(Span(wire.as_bytes()))
    return out^


def test_an_unsigned_get_of_metricz_is_answered_with_the_page() raises:
    """An unsigned GET of `/metricz` on the listener's own host is 200,
    `text/plain`, and its body is the page of the service with none of the
    blocks on: the build gauge with the version and the commit the front
    was started with, and the digest of the node file. Catches: the probe
    sent to s3_server (which would answer 403 for want of a signature, or
    take `metricz` for a bucket), and a page made with other facts."""
    var mem = SharedInMemoryConditionalStore()
    var front = served("metricz-get", memory_endpoint(mem))
    var client = Client(front.port)
    var answer = client.exchange(_unsigned("GET", "/metricz", String("127.0.0.1:", Int(front.port))), False)
    assert_equal(status_of(answer), "200 OK")
    assert_equal(header_of(answer, "content-type"), "text/plain")
    var expected = front.service.metricz(fixture_build(), MetriczBlocks.none()).render()
    assert_equal(body_of(answer), expected)
    assert_true('tierstore_build_info{version="1.2.3",commit="0123456789ab"} 1\n' in expected)
    front.stop()


def test_a_head_of_metricz_is_answered_without_a_body() raises:
    """An unsigned HEAD of `/metricz` is 200, `text/plain`, with the length
    of the page and no body, as the Rust release answers it. Catches: a HEAD
    sent to s3_server, a length of zero, and the page sent after the head of
    a HEAD's answer, which a client would read as the start of its next
    answer."""
    var mem = SharedInMemoryConditionalStore()
    var front = served("metricz-head", memory_endpoint(mem))
    var client = Client(front.port)
    var answer = client.exchange(_unsigned("HEAD", "/metricz", String("127.0.0.1:", Int(front.port))), True)
    assert_equal(status_of(answer), "200 OK")
    assert_equal(body_of(answer), "")
    var page = front.service.metricz(fixture_build(), MetriczBlocks.none()).render()
    assert_equal(header_of(answer, "content-length"), String(page.byte_length()))
    assert_equal(header_of(answer, "content-type"), "text/plain")
    front.stop()


def test_metricz_on_a_buckets_host_or_with_another_method_is_an_s3_request() raises:
    """On the virtual host of the bucket (`server.domains`) `/metricz` is the
    key `metricz`, and a PUT of `/metricz` is an S3 request: s3_server
    answers both, refusing them unsigned with an error document, and
    neither carries the page. A GET of `/metricz/x` is not the probe either;
    one of `/metricz?x=1` is, as the Rust release matches the path alone.
    Catches: the probe answered on a bucket's host (where a key may be
    called `metricz`), for a method that writes, or for a longer path."""
    var mem = SharedInMemoryConditionalStore()
    var front = served("metricz-s3", memory_endpoint(mem), 'domains = ["s3.test"]\n')
    var client = Client(front.port)
    var own = String("127.0.0.1:", Int(front.port))
    var cases = List[List[UInt8]]()
    cases.append(_unsigned("GET", "/metricz", String("build-cas.s3.test:", Int(front.port))))
    cases.append(_unsigned("PUT", "/metricz", own))
    cases.append(_unsigned("GET", "/metricz/x", own))
    for request in cases:
        var answer = client.exchange(request, False)
        assert_false(status_of(answer) == "200 OK", answer)
        assert_true("<Code>" in body_of(answer), answer)
        assert_false("tierstore_build_info" in answer, answer)
    var answer = client.exchange(_unsigned("GET", "/metricz", own), False)
    assert_equal(status_of(answer), "200 OK")
    var queried = client.exchange(_unsigned("GET", "/metricz?x=1", own), False)
    assert_equal(status_of(queried), "200 OK")  # the path is the probe's whatever the query
    assert_true("tierstore_build_info" in body_of(queried))
    front.stop()


def main() raises:
    test_an_unsigned_get_of_metricz_is_answered_with_the_page()
    test_a_head_of_metricz_is_answered_without_a_body()
    test_metricz_on_a_buckets_host_or_with_another_method_is_an_s3_request()
