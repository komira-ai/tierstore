# =============================================================================
# test_s3_store.mojo: the S3 front as a `TreeStore`, through komira's
# `objectstore_s3` on a scripted connection (no socket is opened).
#
# Each request of a put reads the answer the way the put needs it: a HEAD of
# no object is none, a HEAD of one is its length; a create answered 412 is
# ALREADY_EXISTS and a refusal keeps its status; a delete answered 204 is
# done; a listing gives its full keys and the token of the next page; an
# answer of 500 keeps its status, so the put tries it again.
# =============================================================================

from std.collections import Optional
from std.testing import assert_equal, assert_false, assert_true

from http_core.transport.scripted import ScriptedConnector, ScriptedStream

from tierstore_trees.s3_store import S3TreeStore
from tierstore_trees.store import Body, already_there, store_status, tried_again
from tstr_codec import TreeDigest

comptime _Store = S3TreeStore[ScriptedConnector]


def _bytes(s: String) -> List[UInt8]:
    var out = List[UInt8]()
    out.extend(Span(s.as_bytes()))
    return out^


def _answer(status: Int, reason: String, body: String, headers: String = "") -> ScriptedConnector:
    """A connection that answers `status` with `body`, then closes."""
    return ScriptedConnector.with_stream(
        ScriptedStream.from_read_script(
            _bytes(
                String("HTTP/1.1 ", status, " ", reason, "\r\nContent-Length: ", body.byte_length(), "\r\n")
                + "Connection: close\r\n"
                + headers
                + "\r\n"
                + body
            )
        )
    )


def _store(mk: def () raises thin -> ScriptedConnector) raises -> _Store:
    return _Store("http://127.0.0.1:9300", "us-east-1", "tier-bucket", "AKIDTREEPUT", "secretsecretsecret", mk)


def _mk_404() raises -> ScriptedConnector:
    return _answer(404, "Not Found", "")


def _mk_200() raises -> ScriptedConnector:
    return _answer(200, "OK", "", 'ETag: "e1"\r\n')


def _mk_412() raises -> ScriptedConnector:
    return _answer(412, "Precondition Failed", "<Error><Code>PreconditionFailed</Code><Message>m</Message></Error>")


def _mk_500() raises -> ScriptedConnector:
    return _answer(500, "Internal Server Error", "<Error><Code>InternalError</Code><Message>m</Message></Error>")


def _mk_204() raises -> ScriptedConnector:
    return _answer(204, "No Content", "")


def _mk_list() raises -> ScriptedConnector:
    return _answer(
        200,
        "OK",
        String(
            "<ListBucketResult><Name>tier-bucket</Name><Prefix>cas/locks/</Prefix><KeyCount>2</KeyCount>",
            "<MaxKeys>1000</MaxKeys><IsTruncated>true</IsTruncated>",
            "<Contents><Key>cas/locks/a</Key><Size>0</Size></Contents>",
            "<Contents><Key>cas/locks/b</Key><Size>0</Size></Contents>",
            "<NextContinuationToken>next-page</NextContinuationToken></ListBucketResult>",
        ),
        "Content-Type: application/xml\r\n",
    )


def _mk_last_page() raises -> ScriptedConnector:
    return _answer(
        200,
        "OK",
        String(
            "<ListBucketResult><Name>tier-bucket</Name><Prefix>cas/locks/</Prefix><KeyCount>1</KeyCount>",
            "<MaxKeys>1000</MaxKeys><IsTruncated>false</IsTruncated>",
            "<Contents><Key>cas/locks/c</Key><Size>0</Size></Contents></ListBucketResult>",
        ),
        "Content-Type: application/xml\r\n",
    )


def _said(e: Error) -> String:
    return String(e)


def test_a_head_gives_none_for_no_object_and_the_length_of_one() raises:
    """A 404 is no object; a 200 is the object's length; a 500 is raised with
    its status, which the put tries again."""
    var absent = _store(_mk_404)
    assert_false(absent.length("cas/l/x"))
    var present = _store(_mk_200)
    assert_equal(present.length("cas/l/x").value(), UInt64(0))
    var failing = _store(_mk_500)
    var said = String("answered")
    try:
        _ = failing.length("cas/l/x")
    except e:
        said = _said(e)
    assert_equal(store_status(said), 500, said)
    assert_true(tried_again(said), said)


def test_a_create_is_written_or_refused_with_its_answer() raises:
    """A 200 writes the body; a 412 is a key that holds an object; a 500
    keeps its status."""
    var none = List[UInt8]()
    var sha = TreeDigest.of(Span(none))
    var ok = _store(_mk_200)
    var body = Body(none.copy())
    ok.create("cas/roots/x/never", 0, body, sha)
    var taken = _store(_mk_412)
    var again = Body(none.copy())
    var said = String("written")
    try:
        taken.create("cas/roots/x/never", 0, again, sha)
    except e:
        said = _said(e)
    assert_true(already_there(said), said)
    var failing = _store(_mk_500)
    var third = Body(none.copy())
    said = String("written")
    try:
        failing.create("cas/roots/x/never", 0, third, sha)
    except e:
        said = _said(e)
    assert_equal(store_status(said), 500, said)


def test_a_delete_and_a_listing_read_their_answers() raises:
    """A 204 deletes; a listing gives the full keys of its page and the token
    of the next, and the last page gives none."""
    var deleting = _store(_mk_204)
    deleting.remove("cas/locks/a")
    var listing = _store(_mk_list)
    var page = listing.page("cas/locks/", None)
    assert_equal(len(page.keys), 2)
    assert_equal(page.keys[0], "cas/locks/a")
    assert_equal(page.keys[1], "cas/locks/b")
    assert_equal(page.next.value(), "next-page")
    var last = _store(_mk_last_page)
    var end = last.page("cas/locks/", Optional[String]("next-page"))
    assert_equal(len(end.keys), 1)
    assert_equal(end.keys[0], "cas/locks/c")
    assert_false(end.next)


def main() raises:
    test_a_head_gives_none_for_no_object_and_the_length_of_one()
    test_a_create_is_written_or_refused_with_its_answer()
    test_a_delete_and_a_listing_read_their_answers()
    print("test_s3_store: PASS")
