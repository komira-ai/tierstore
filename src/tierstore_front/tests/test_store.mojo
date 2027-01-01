# =============================================================================
# test_store.mojo: the front's store (store.mojo) and the length a request
# declares (handler.mojo), called directly, without a server.
# =============================================================================

from std.testing import assert_equal, assert_true

from clock import ManualClock
from containers.slab import Slab
from http_core.codec.types import HttpRequest
from objectstore import (
    CompletedPart,
    Path,
    STORE_ERR_MALFORMED,
    STORE_ERR_NOT_IMPLEMENTED,
    STORE_ERR_PERMISSION_DENIED,
    STORE_OP_DELETE_IF_MATCH,
    SharedInMemoryConditionalStore,
    StoreError,
    UploadId,
    WritePrecondition,
)
from objectstore.types import CoalescePolicy
from tierstore_front import NONE_DECLARED, FrontCounts, FrontStore, declared_length
from tierstore_front.testing import MemoryEndpoint, MemoryUpstream, element_of, header_of, memory_endpoint
from tierstore_upstream import Held, UpstreamTuning, bytes_of

comptime Store = FrontStore[MemoryEndpoint, ManualClock]


def _store(endpoint: MemoryEndpoint) raises -> Store:
    var endpoints = Slab[MemoryEndpoint]()
    endpoints.append(endpoint.clone())
    return Store(MemoryUpstream(endpoints^, ManualClock(), UpstreamTuning(seed=1)))


def _said(store: Store, verb: String) raises -> String:
    """What the buffered verb `verb` raises."""
    var path = Path.parse("data/a")
    try:
        if verb == "conditional_put":
            _ = store.conditional_put(path, bytes_of(1), WritePrecondition.none())
        elif verb == "compare_and_swap":
            _ = store.compare_and_swap(path, bytes_of(1), String('"e"'))
        elif verb == "put":
            _ = store.put(path, bytes_of(1))
        elif verb == "get_range":
            _ = store.get_range(path, 0, 1)
        elif verb == "get":
            _ = store.get(path)
        else:
            _ = store.list_with_delimiter(path)
    except e:
        return String(e)
    return String("<no error>")


def test_the_verbs_s3_server_does_not_call_are_refused_by_name() raises:
    """Each buffered verb and `list_with_delimiter` raises NOT_IMPLEMENTED
    naming itself, and the store's coalescing is komira's default. Catches:
    a verb that answers from a store the front does not pass through."""
    var store = _store(memory_endpoint(SharedInMemoryConditionalStore()))
    var verbs = String("conditional_put compare_and_swap put get_range get list_with_delimiter").split(" ")
    for i in range(len(verbs)):
        var said = _said(store, String(verbs[i]))
        assert_equal(StoreError.kind_of(said), STORE_ERR_NOT_IMPLEMENTED, said)
        assert_true(String(verbs[i], ": the S3 front serves the streamed verbs alone") in said, said)
    var policy = store.coalesce_policy()
    var default = CoalescePolicy.default()
    assert_equal(policy.max_gap_bytes, default.max_gap_bytes)
    assert_equal(policy.max_request_bytes, default.max_request_bytes)
    assert_equal(policy.max_concurrency, default.max_concurrency)


def test_a_write_takes_the_declared_length_once_and_is_refused_without_one() raises:
    """A PUT with a declared length lands with it; the length is taken by
    that write, so the next PUT and a part with none declared are refused
    MALFORMED, naming the request. Catches: a write of a stale length, or
    one sent upstream with no length to send it by."""
    var mem = SharedInMemoryConditionalStore()
    var store = _store(memory_endpoint(mem))
    var path = Path.parse("data/a")
    store.clone().declare(3)
    var body = Held(bytes_of(3))
    assert_equal(store.put_stream(path, WritePrecondition.none(), 1024, body).size, Int64(3))
    assert_equal(mem.get(path), bytes_of(3))
    var said = String()
    var again = Held(bytes_of(3))
    try:
        _ = store.put_stream(path, WritePrecondition.none(), 1024, again)
    except e:
        said = String(e)
    assert_equal(StoreError.kind_of(said), STORE_ERR_MALFORMED)
    assert_true("PUT data/a: the request states no length of its body" in said, said)
    var upload = store.create_upload(path)
    var part = Held(bytes_of(3))
    try:
        _ = store.upload_part(path, upload, 1, 1024, part)
    except e:
        said = String(e)
    assert_true("part 1 of data/a: the request states no length of its body" in said, said)
    store.declare(NONE_DECLARED)
    store.abort_upload(path, upload)


def test_a_conditional_delete_passes_through_and_is_refused_on_a_reserved_key() raises:
    """A delete on an entity tag reaches the store for an ordinary key and
    is refused PERMISSION_DENIED for a reserved one, before any call.
    Catches: the one verb s3_server may call that the front forgot to
    guard."""
    var mem = SharedInMemoryConditionalStore()
    var endpoint = memory_endpoint(mem)
    var store = _store(endpoint)
    var meta = mem.put(Path.parse("data/a"), bytes_of(2))
    store.delete_if_match(Path.parse("data/a"), meta.etag)
    assert_equal(len(mem.list_with_delimiter(Path.parse("data/")).objects), 0)
    var reserved = mem.put(Path.parse("_journal/a"), bytes_of(2))
    var kind = UInt8(0)
    try:
        store.delete_if_match(Path.parse("_journal/a"), reserved.etag)
    except e:
        kind = StoreError.kind_of(String(e))
    assert_equal(kind, STORE_ERR_PERMISSION_DENIED)
    assert_equal(endpoint.calls(STORE_OP_DELETE_IF_MATCH), Int64(1))


def _request(var names: List[String], var values: List[String]) -> HttpRequest:
    var req = HttpRequest()
    for i in range(len(names)):
        req.headers[names[i]] = values[i]
    return req^


def _length(name: String, value: String) -> Int64:
    var names = List[String]()
    names.append(name)
    var values = List[String]()
    values.append(value)
    return declared_length(_request(names^, values^))


def test_the_declared_length_is_the_datas_as_the_head_states_it() raises:
    """The decoded length of an aws-chunked body wins over its wire length;
    a plain body's is its Content-Length, in any case of the name; a head
    with none, an empty one, one that is not a decimal or one too long for
    a length declares none. Catches: an aws-chunked write sent upstream at
    its wire length."""
    var names = List[String]()
    names.append(String("Content-Length"))
    names.append(String("X-Amz-Decoded-Content-Length"))
    var values = List[String]()
    values.append(String("1043"))
    values.append(String("1000"))
    assert_equal(declared_length(_request(names^, values^)), Int64(1000))
    assert_equal(_length("content-length", "17"), Int64(17))
    assert_equal(_length("CONTENT-LENGTH", "0"), Int64(0))
    assert_equal(declared_length(HttpRequest()), NONE_DECLARED)
    assert_equal(_length("content-length", ""), NONE_DECLARED)
    assert_equal(_length("content-length", "12a"), NONE_DECLARED)
    assert_equal(_length("content-length", "-1"), NONE_DECLARED)
    assert_equal(_length("content-length", "1234567890123456789"), NONE_DECLARED)
    assert_equal(_length("content-length", "123456789012345678"), Int64(123456789012345678))


def test_a_multipart_upload_with_each_part_declared_lands_whole() raises:
    """An upload of two parts of 3 bytes, each with its length declared, is
    completed into one object of 6 bytes, the first part's bytes then the
    second's. Catches: a part sent upstream with the length of another, or a
    completion that does not reach the upstream."""
    var mem = SharedInMemoryConditionalStore()
    var store = _store(memory_endpoint(mem))
    var path = Path.parse("data/parts")
    var upload = store.create_upload(path)
    var parts = List[CompletedPart]()
    for n in range(1, 3):
        store.declare(3)
        var body = Held(bytes_of(3, n))
        parts.append(CompletedPart(n, store.upload_part(path, upload, n, 1024, body)))
    var meta = store.complete_upload(path, upload, parts, WritePrecondition.none())
    assert_equal(meta.size, Int64(6))
    var want = bytes_of(3, 1)
    want.extend(Span(bytes_of(3, 2)))
    assert_equal(mem.get(path), want)


def test_the_counts_of_a_front_compare_by_both_numbers_and_say_them() raises:
    """Two counts differ when either number does, and a count is written as
    its answers and its failed polls. Catches: a comparison of one number
    only, which would let a test of a join miss a failed poll."""
    assert_true(FrontCounts(1, 0) == FrontCounts(1, 0))
    assert_true(FrontCounts(1, 0) != FrontCounts(1, 1))
    assert_true(FrontCounts(1, 0) != FrontCounts(2, 0))
    assert_equal(String(FrontCounts(2, 3)), "answered 2, failed polls 3")


def test_the_readers_of_an_answer_say_none_for_what_it_lacks() raises:
    """The test client's readers of an answer give a header's value and an
    element's text, and `<none>` for a header or an element the answer does
    not have. Catches: a reader that answers another header's value for a
    missing one."""
    var answer = String("HTTP/1.1 200 OK\r\nX-Kept: here\r\n\r\n<Key>k</Key>")
    assert_equal(header_of(answer, "x-kept"), "here")
    assert_equal(header_of(answer, "x-gone"), "<none>")
    assert_equal(element_of(answer, "Key"), "k")
    assert_equal(element_of(answer, "Gone"), "<none>")


def main() raises:
    test_the_verbs_s3_server_does_not_call_are_refused_by_name()
    test_a_write_takes_the_declared_length_once_and_is_refused_without_one()
    test_a_conditional_delete_passes_through_and_is_refused_on_a_reserved_key()
    test_the_declared_length_is_the_datas_as_the_head_states_it()
    test_a_multipart_upload_with_each_part_declared_lands_whole()
    test_the_counts_of_a_front_compare_by_both_numbers_and_say_them()
    test_the_readers_of_an_answer_say_none_for_what_it_lacks()
