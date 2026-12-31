# =============================================================================
# test_reserved.mojo: the keys the proxy keeps for itself are out of reach.
#
# The prefixes `_journal/`, `_tiering/` and `_entries/` (the Rust release's
# `RESERVED_PREFIXES`, crates/tierstore/src/journal.rs), through a started
# front over an in-memory store: each verb on a reserved key is 403
# AccessDenied and reaches no store, a copy is refused from and to one,
# DeleteObjects answers one with its own error, and a listing never shows
# one. The Rust release's tests of the same: server/reserved_tests.rs,
# server/ops/copy_tests.rs and server/delete_objects_tests.rs.
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true

from aws_core import Header, s3_checksum_crc32
from objectstore import Path, STORE_OP_LIST, SharedInMemoryConditionalStore
from tierstore_front import ENTRIES_PREFIX, JOURNAL_PREFIX, TIERING_PREFIX, is_reserved
from tierstore_front.testing import (
    BUCKET,
    Client,
    body_of,
    element_of,
    header,
    memory_endpoint,
    served,
    status_of,
)
from tierstore_upstream import bytes_of


def _uri(key: String) -> String:
    return String("/", BUCKET, "/", key)


def _prefixes() -> List[String]:
    var out = List[String]()
    out.append(String(JOURNAL_PREFIX))
    out.append(String(TIERING_PREFIX))
    out.append(String(ENTRIES_PREFIX))
    return out^


def _denied(answer: String) -> String:
    """The status, code and message of a refusal, on one line."""
    return String(status_of(answer), " ", element_of(answer, "Code"), " ", element_of(answer, "Message"))


comptime DENIED = "403 Forbidden AccessDenied Access Denied"


def test_the_reserved_prefixes_are_matched_byte_for_byte() raises:
    """A key is reserved when it starts with one of the three prefixes, and
    only then: no slash, a prefix further in the key, another case or a
    longer first segment is an ordinary key, and so is a key under `pins/`.
    Catches: a match that is too wide or too narrow."""
    assert_true(is_reserved("_journal/x"))
    assert_true(is_reserved("_tiering/"))
    assert_true(is_reserved("_entries/a/b"))
    assert_false(is_reserved("_journal"))
    assert_false(is_reserved("a/_journal/x"))
    assert_false(is_reserved("_Journal/x"))
    assert_false(is_reserved("_entriesx/y"))
    assert_false(is_reserved("pins/sha1/x"))
    assert_false(is_reserved(""))


def test_every_verb_on_a_reserved_key_is_access_denied_and_reaches_no_store() raises:
    """For a key under each reserved prefix, held by the store: GET, HEAD,
    PUT, DELETE, and each step of a multipart upload (create, part, complete,
    abort) are answered 403 AccessDenied; no call reaches the store, and the
    object is as it was. Catches: a reserved key read, overwritten or
    deleted by a client, or one sent upstream before it is refused."""
    var mem = SharedInMemoryConditionalStore()
    var endpoint = memory_endpoint(mem)
    var prefixes = _prefixes()
    for p in prefixes:
        _ = mem.put(Path.parse(p + "held"), bytes_of(4))
    var front = served("reserved-verbs", endpoint)
    var client = Client(front.port)
    var complete = String(
        '<CompleteMultipartUpload><Part><PartNumber>1</PartNumber><ETag>"e"</ETag></Part></CompleteMultipartUpload>'
    )
    for p in prefixes:
        var key = p + "held"
        assert_equal(_denied(client.send("GET", _uri(key))), DENIED, key)
        var head = client.send("HEAD", _uri(key))
        assert_equal(status_of(head), "403 Forbidden", key)
        assert_equal(body_of(head), "", key)
        assert_equal(_denied(client.send("PUT", _uri(key), body="over")), DENIED, key)
        assert_equal(_denied(client.send("DELETE", _uri(key))), DENIED, key)
        assert_equal(_denied(client.send("POST", _uri(key) + "?uploads")), DENIED, key)
        assert_equal(_denied(client.send("PUT", _uri(key) + "?partNumber=1&uploadId=u", body="part")), DENIED, key)
        assert_equal(_denied(client.send("POST", _uri(key) + "?uploadId=u", body=complete)), DENIED, key)
        assert_equal(_denied(client.send("DELETE", _uri(key) + "?uploadId=u")), DENIED, key)
        assert_equal(mem.get(Path.parse(key)), bytes_of(4), key)
    assert_equal(len(endpoint.call_log()), 0)
    front.stop()


def test_a_copy_from_or_to_a_reserved_key_is_refused_and_writes_nothing() raises:
    """A copy whose source is a reserved key, and one whose destination is,
    are answered 403 AccessDenied; the destination is not written and no
    call reaches the store. Catches: a reserved key read out by a copy, or
    written by one."""
    var mem = SharedInMemoryConditionalStore()
    var endpoint = memory_endpoint(mem)
    _ = mem.put(Path.parse("_journal/held"), bytes_of(4))
    _ = mem.put(Path.parse("data/held"), bytes_of(4))
    var front = served("reserved-copy", endpoint)
    var client = Client(front.port)
    var out = client.send("PUT", _uri("data/copied"), header("x-amz-copy-source", _uri("_journal/held")))
    assert_equal(_denied(out), DENIED)
    var into = client.send("PUT", _uri("_tiering/copied"), header("x-amz-copy-source", _uri("data/held")))
    assert_equal(_denied(into), DENIED)
    assert_equal(len(mem.list_with_delimiter(Path.parse("data/copied")).objects), 0)
    assert_equal(len(mem.list_with_delimiter(Path.parse("_tiering/")).objects), 0)
    assert_equal(len(endpoint.call_log()), 0)
    front.stop()


def test_delete_objects_answers_a_reserved_key_with_its_own_access_denied() raises:
    """A DeleteObjects of an ordinary key, a reserved one and another
    ordinary one is answered 200: the two ordinary keys are deleted and
    answered `Deleted`, the reserved one is answered its own AccessDenied
    and is still held. Catches: a batch delete that reaches a reserved key,
    or one that fails every key for one."""
    var mem = SharedInMemoryConditionalStore()
    _ = mem.put(Path.parse("data/a"), bytes_of(1))
    _ = mem.put(Path.parse("_entries/b"), bytes_of(1))
    _ = mem.put(Path.parse("data/c"), bytes_of(1))
    var front = served("reserved-batch", memory_endpoint(mem))
    var client = Client(front.port)
    var doc = String(
        "<Delete><Object><Key>data/a</Key></Object><Object><Key>_entries/b</Key></Object>"
        "<Object><Key>data/c</Key></Object></Delete>"
    )
    var r = client.send(
        "POST", String("/", BUCKET, "?delete"), header("x-amz-checksum-crc32", s3_checksum_crc32(Span(doc.as_bytes()))), doc
    )
    assert_equal(status_of(r), "200 OK")
    var body = body_of(r)
    assert_true("<Deleted><Key>data/a</Key></Deleted>" in body, body)
    assert_true("<Deleted><Key>data/c</Key></Deleted>" in body, body)
    assert_true("<Error><Key>_entries/b</Key><Code>AccessDenied</Code>" in body, body)
    assert_equal(len(mem.list_with_delimiter(Path.parse("data/")).objects), 0)
    assert_equal(mem.get(Path.parse("_entries/b")), bytes_of(1))
    front.stop()


def _keys(answer: String) -> String:
    """The keys and common prefixes of a listing, in its order, one a line."""
    var b = body_of(answer)
    var out = String()
    var at = 0
    while True:
        var k = b.find("<Key>", at).or_else(-1)
        var p = b.find("<CommonPrefixes><Prefix>", at).or_else(-1)
        if k < 0 and p < 0:
            return out^
        if k >= 0 and (p < 0 or k < p):
            var end = b.find("</Key>", k).or_else(-1)
            out += String(b[byte = k + 5 : end]) + "\n"
            at = end
        else:
            var end = b.find("</Prefix>", p).or_else(-1)
            out += "prefix " + String(b[byte = p + 24 : end]) + "\n"
            at = end


def test_a_listing_leaves_out_the_reserved_keys_and_a_reserved_prefix_lists_nothing() raises:
    """With keys under each reserved prefix among ordinary ones: a listing of
    the bucket shows only the ordinary keys; with a delimiter, no reserved
    prefix is a common prefix; a page of one key skips the reserved keys
    before it to reach one; a listing of a reserved prefix is empty and
    calls no store. Catches: a reserved key shown, or a page cut short by
    the keys it leaves out."""
    var mem = SharedInMemoryConditionalStore()
    var endpoint = memory_endpoint(mem)
    var names = String("_entries/e _journal/j _journalx _tiering/t data/1 data/2").split(" ")
    for i in range(len(names)):
        _ = mem.put(Path.parse(String(names[i])), bytes_of(1))
    var front = served("reserved-list", endpoint)
    var client = Client(front.port)
    var all = client.send("GET", String("/", BUCKET, "?list-type=2"))
    assert_equal(status_of(all), "200 OK")
    assert_equal(_keys(all), "_journalx\ndata/1\ndata/2\n")
    var folded = client.send("GET", String("/", BUCKET, "?delimiter=%2F&list-type=2"))
    assert_equal(_keys(folded), "_journalx\nprefix data/\n")
    var one = client.send("GET", String("/", BUCKET, "?list-type=2&max-keys=1"))
    assert_equal(_keys(one), "_journalx\n")
    assert_equal(element_of(one, "IsTruncated"), "true")
    var lists = endpoint.calls(STORE_OP_LIST)
    var reserved = client.send("GET", String("/", BUCKET, "?list-type=2&prefix=_journal%2F"))
    assert_equal(status_of(reserved), "200 OK")
    assert_equal(_keys(reserved), "")
    assert_equal(element_of(reserved, "KeyCount"), "0")
    assert_equal(endpoint.calls(STORE_OP_LIST), lists)
    front.stop()


def test_keys_that_only_look_reserved_are_ordinary_objects() raises:
    """A key with a reserved name but no slash, one with a reserved prefix
    further in, one of another case and one of a longer first segment are
    written and read back as any key. Catches: a front that refuses an
    ordinary key for its likeness to a reserved one."""
    var mem = SharedInMemoryConditionalStore()
    var front = served("reserved-alike", memory_endpoint(mem))
    var client = Client(front.port)
    var keys = String("_journal a/_journal/x _Journal/x _entriesx/y").split(" ")
    for i in range(len(keys)):
        var key = String(keys[i])
        assert_equal(status_of(client.send("PUT", _uri(key), body=key)), "200 OK", key)
        var got = client.send("GET", _uri(key))
        assert_equal(status_of(got), "200 OK", key)
        assert_equal(body_of(got), key)
    front.stop()


def main() raises:
    test_the_reserved_prefixes_are_matched_byte_for_byte()
    test_every_verb_on_a_reserved_key_is_access_denied_and_reaches_no_store()
    test_a_copy_from_or_to_a_reserved_key_is_refused_and_writes_nothing()
    test_delete_objects_answers_a_reserved_key_with_its_own_access_denied()
    test_a_listing_leaves_out_the_reserved_keys_and_a_reserved_prefix_lists_nothing()
    test_keys_that_only_look_reserved_are_ordinary_objects()
