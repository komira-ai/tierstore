# =============================================================================
# test_s3_store.mojo: the S3 front as a `TreeStore`, through komira's
# `objectstore_s3`, on scripted connections (no socket is opened).
#
# What a request sends: a connection that logs every byte written to it to a
# file of the test's scratch folder (a connector factory captures nothing, so
# the log is the way the bytes outlive the connection), read back after the
# call. A create is a PUT of its key with `If-None-Match: *`, the SHA-256 the
# put names in `x-amz-checksum-sha256`, and its bytes; a remove is a DELETE
# of its key.
#
# What an answer means: a HEAD of 404 is none and of 200 the length; a create
# answered 412 is ALREADY_EXISTS and one answered 500 keeps its status (the
# put tries it again); a listing gives its keys and the token of the next
# page.
# =============================================================================

from std.collections import Optional
from std.os import getenv
from std.pathlib import Path
from std.testing import assert_equal, assert_false, assert_true

from async_rt.reactor.reactor import Reactor
from async_rt.runtime.runtime_trait import Runtime
from crypto import sha256
from encoding import base64_encode
from http_core.transport.io_stream import Connector, IoStream, NEGOTIATED_HTTP_1_1, StreamIo, TRANSPORT_KIND_KERNEL_TCP
from http_core.transport.scripted import ScriptedConnector, ScriptedStream

from tierstore_trees.s3_store import S3TreeStore
from tierstore_trees.store import Body, already_there, store_status, tried_again
from tstr_codec import TreeDigest

comptime _Store = S3TreeStore[ScriptedConnector]
comptime _Logged = S3TreeStore[_LoggingConnector]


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


struct _LoggingStream(IoStream, Movable, Deinitable):
    """Appends every byte written to it to the file `log`, and answers from
    `answer`."""

    var _log: String
    var _answer: ScriptedStream

    def __init__(out self, log: String, var answer: List[UInt8]):
        self._log = log.copy()
        self._answer = ScriptedStream.from_read_script(answer^)

    def try_read[
        RT: Runtime, o: Origin[mut=True],
    ](mut self, mut reactor: Reactor[RT.Sink], dst: Span[UInt8, o]) raises -> StreamIo:
        return self._answer.try_read[RT, o](reactor, dst)

    def try_write[RT: Runtime](mut self, mut reactor: Reactor[RT.Sink], src: Span[UInt8, _]) raises -> StreamIo:
        with open(self._log, "a") as f:
            f.write_bytes(src)
        return StreamIo.ready(Int64(len(src)))

    def unread(mut self, src: Span[UInt8, _]) raises:
        self._answer.unread(src)

    def close(var self):
        pass

    def negotiated_protocol(self) -> UInt8:
        return NEGOTIATED_HTTP_1_1

    def fd(self) -> Int32:
        return Int32(-1)


struct _LoggingConnector(Connector, Movable, Deinitable):
    """Each dial is a `_LoggingStream` on the log `log`, answering
    `answer`."""

    comptime Stream = _LoggingStream

    var _log: String
    var _answer: List[UInt8]

    def __init__(out self, log: String, var answer: List[UInt8]):
        self._log = log.copy()
        self._answer = answer^

    def connect[RT: Runtime](
        mut self, mut reactor: Reactor[RT.Sink], ip_be: UInt32, port: UInt16
    ) raises -> _LoggingStream:
        _ = ip_be
        _ = port
        return _LoggingStream(self._log, self._answer.copy())

    def transport_kind(self) -> UInt8:
        return TRANSPORT_KIND_KERNEL_TCP

    def is_tls(self) -> Bool:
        return False

    def set_dial_host(mut self, var host: String):
        _ = host^


def _log_path(name: String) raises -> String:
    var tmp = getenv("TEST_TMPDIR", "")
    if tmp.byte_length() == 0:
        raise Error("TEST_TMPDIR is unset; run under the test runner")
    return String(tmp, "/", name, ".wire")


def _reply(status: Int, reason: String, headers: String) -> List[UInt8]:
    return _bytes(
        String("HTTP/1.1 ", status, " ", reason, "\r\nContent-Length: 0\r\nConnection: close\r\n", headers, "\r\n")
    )


def _mk_logged_put() raises -> _LoggingConnector:
    return _LoggingConnector(_log_path("put"), _reply(200, "OK", 'ETag: "e1"\r\n'))


def _mk_logged_delete() raises -> _LoggingConnector:
    return _LoggingConnector(_log_path("delete"), _reply(204, "No Content", ""))


def _logged(mk: def () raises thin -> _LoggingConnector) raises -> _Logged:
    return _Logged("http://127.0.0.1:9300", "us-east-1", "tier-bucket", "AKIDTREEPUT", "secretsecretsecret", mk)


def _sent(name: String) raises -> List[UInt8]:
    """The bytes the requests on the log `name` wrote, in order."""
    return Path(_log_path(name)).read_bytes()


def _head_of(sent: List[UInt8]) -> String:
    """The request line and headers of the first request in `sent`."""
    var text = String(unsafe_from_utf8=Span(sent))
    return String(text[byte = 0 : text.find("\r\n\r\n")])


def _header(head: String, name: String) -> String:
    """The value of the header `name` (lower case) in `head`, "" when it
    carries none."""
    var lines = head.split("\r\n")
    for i in range(1, len(lines)):
        var line = String(lines[i])
        var colon = line.find(":")
        if colon > 0 and String(line[byte=0:colon]).lower() == name:
            return String(String(line[byte = colon + 1 :]).strip())
    return String("")


def _holds(sent: List[UInt8], part: List[UInt8]) -> Bool:
    """Whether `part` is in `sent`, its bytes together."""
    var n = len(part)
    for start in range(len(sent) - n + 1):
        var same = True
        for i in range(n):
            if sent[start + i] != part[i]:
                same = False
                break
        if same:
            return True
    return False


def _pattern(n: Int, seed: Int) -> List[UInt8]:
    var out = List[UInt8](capacity=n)
    for i in range(n):
        out.append(UInt8((i * 7 + seed) % 251))
    return out^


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


def test_a_create_refused_keeps_its_answer() raises:
    """A 412 is a key that holds an object; a 500 keeps its status, which the
    put tries again. (What a create sends and stores is asserted on the fake
    S3 below.)"""
    var none = List[UInt8]()
    var sha = TreeDigest.of(Span(none))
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


def test_a_create_sends_its_key_its_bytes_and_their_sha256_only_if_none_is_there() raises:
    """A create is one PUT of the object's key in the bucket, path-style, with
    `If-None-Match: *` (S3 refuses it, 412, when the key holds an object),
    the SHA-256 the put names, in base64, in `x-amz-checksum-sha256`, and the
    object's bytes."""
    var bytes = _pattern(300, 1)
    var digest = sha256(Span(bytes))
    var named = TreeDigest.of(Span(bytes))
    var store = _logged(_mk_logged_put)
    var body = Body(bytes.copy())
    store.create("cas/p/one", UInt64(len(bytes)), body, named)
    var sent = _sent("put")
    var head = _head_of(sent)
    assert_true(head.startswith("PUT /tier-bucket/cas/p/one HTTP/1.1\r\n"), head)
    assert_equal(_header(head, "if-none-match"), "*")
    assert_equal(_header(head, "x-amz-checksum-sha256"), base64_encode(Span(digest)))
    assert_true(_holds(sent, bytes), "the request does not carry the object's bytes")


def test_a_remove_sends_one_delete_of_its_key() raises:
    """A remove is one DELETE of the key in the bucket, path-style, and
    nothing else."""
    var store = _logged(_mk_logged_delete)
    store.remove("cas/locks/a")
    var sent = _sent("delete")
    var text = String(unsafe_from_utf8=Span(sent))
    assert_true(text.startswith("DELETE /tier-bucket/cas/locks/a HTTP/1.1\r\n"), text)
    assert_equal(len(text.split(" HTTP/1.1\r\n")), 2)


def test_a_listing_reads_its_pages() raises:
    """A listing gives the full keys of its page and the token of the next,
    and the last page gives none."""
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
    test_a_create_refused_keeps_its_answer()
    test_a_create_sends_its_key_its_bytes_and_their_sha256_only_if_none_is_there()
    test_a_remove_sends_one_delete_of_its_key()
    test_a_listing_reads_its_pages()
    print("test_s3_store: PASS")
