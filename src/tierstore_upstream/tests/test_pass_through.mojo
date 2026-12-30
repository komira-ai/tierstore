# =============================================================================
# test_pass_through.mojo: the verbs the S3 front passes through to the
# upstream (upstream.mojo, "PASS-THROUGH"): a listing, a delete, a copy and a
# client's own multipart upload, each answered from the store, each sent on
# to the next endpoint after a connect that failed, and only the listing sent
# again after a stall, as the Rust release's store sends again only a GET or
# a HEAD (crates/objstore-s3/src/s3/mod.rs, `send`).
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true

from clock import ManualClock
from containers.slab import Slab
from objectstore import (
    CompletedPart,
    FaultStore,
    ListCursor,
    Path,
    PutOptions,
    STORE_ERR_MALFORMED,
    STORE_ERR_NOT_FOUND,
    STORE_ERR_STALLED,
    STORE_OP_ABORT_UPLOAD,
    STORE_OP_COMPLETE_UPLOAD,
    STORE_OP_COPY,
    STORE_OP_CREATE_UPLOAD,
    STORE_OP_DELETE,
    STORE_OP_LIST,
    STORE_OP_UPLOAD_PART,
    SharedInMemoryConditionalStore,
    StoreError,
    UploadId,
    WritePrecondition,
)
from tierstore_upstream import CutStore, Held, Upstream, UpstreamTuning, bytes_of

comptime Mem = SharedInMemoryConditionalStore
comptime Endpoint = FaultStore[CutStore[Mem]]
comptime Up = Upstream[Endpoint, ManualClock]
comptime T0 = UInt64(1_000_000_000_000)


def _endpoint(mem: Mem) -> Endpoint:
    return Endpoint(CutStore[Mem](mem.clone()))


def _up(e0: Endpoint, e1: Endpoint) raises -> Up:
    var eps = Slab[Endpoint]()
    eps.append(e0.clone())
    eps.append(e1.clone())
    return Up(eps^, ManualClock(start_ns=T0), UpstreamTuning(seed=5))


def _not_sent() -> StoreError:
    return StoreError.not_sent(String("connect refused (test)"))


def _stalled() -> StoreError:
    return StoreError.stalled(String("no answer in time (test)"))


def _keys(mut up: Up, prefix: String) raises -> String:
    """The keys of every page under `prefix`, two a page, joined by spaces."""
    var out = String()
    var start = Optional[ListCursor]()
    while True:
        var page = up.list_page(Path.parse(prefix), start, 2)
        for i in range(len(page.objects)):
            if out.byte_length() > 0:
                out += " "
            out += page.objects[i].location
        if not page.next:
            return out^
        start = page.next.copy()


def test_a_listing_is_read_from_the_store_page_by_page() raises:
    """Five keys under `a/`, two a page, and one outside it: the pages give
    the five in order, then end. Catches: a listing that loses or repeats a
    page, or that ignores its prefix."""
    var mem = Mem()
    var names = String("a/1 a/2 a/3 a/4 a/5 b/1").split(" ")
    for i in range(len(names)):
        _ = mem.put(Path.parse(String(names[i])), bytes_of(2))
    var e0 = _endpoint(mem)
    var e1 = _endpoint(mem)
    var up = _up(e0, e1)
    assert_equal(_keys(up, "a/"), "a/1 a/2 a/3 a/4 a/5")


def test_a_listing_is_sent_again_after_a_failed_connect_or_a_stall() raises:
    """A listing is a read: after a connect that failed, and after a stall,
    it is sent to the next endpoint and answered there. Catches: a listing
    that fails while another endpoint could answer it."""
    var mem = Mem()
    _ = mem.put(Path.parse("a/1"), bytes_of(2))
    var e0 = _endpoint(mem)
    var e1 = _endpoint(mem)
    var up = _up(e0, e1)
    e0.fail_next_with(STORE_OP_LIST, _not_sent())
    assert_equal(_keys(up, "a/"), "a/1")
    var f0 = _endpoint(mem)
    var f1 = _endpoint(mem)
    var reads = _up(f0, f1)
    f0.fail_next_with(STORE_OP_LIST, _stalled())
    assert_equal(_keys(reads, "a/"), "a/1")
    assert_equal(f0.calls(STORE_OP_LIST), Int64(1))
    assert_equal(f1.calls(STORE_OP_LIST), Int64(1))


def test_a_delete_is_sent_on_only_after_a_failed_connect() raises:
    """A delete whose connect failed is sent on and deletes; one that stalled
    is not sent again (it may have deleted) and its stall is the error; a key
    with no object deletes with no error. Catches: a delete sent twice, or one
    lost to a dead endpoint while another could take it."""
    var mem = Mem()
    _ = mem.put(Path.parse("a"), bytes_of(2))
    _ = mem.put(Path.parse("b"), bytes_of(2))
    var e0 = _endpoint(mem)
    var e1 = _endpoint(mem)
    var up = _up(e0, e1)
    e0.fail_next_with(STORE_OP_DELETE, _not_sent())
    up.delete(Path.parse("a"))
    assert_equal(e1.calls(STORE_OP_DELETE), Int64(1))
    assert_equal(len(mem.list_with_delimiter(Path.parse("a")).objects), 0)
    up.delete(Path.parse("never-written"))
    var f0 = _endpoint(mem)
    var f1 = _endpoint(mem)
    var once = _up(f0, f1)
    f0.fail_next_with(STORE_OP_DELETE, _stalled())
    var kind = UInt8(0)
    try:
        once.delete(Path.parse("b"))
    except e:
        kind = StoreError.kind_of(String(e))
    assert_equal(kind, STORE_ERR_STALLED)
    assert_equal(f1.calls(STORE_OP_DELETE), Int64(0))
    assert_equal(mem.head(Path.parse("b")).size, Int64(2))


def test_a_copy_lands_once_and_is_sent_on_only_after_a_failed_connect() raises:
    """A copy whose connect failed is sent on and makes the copy; one that
    stalled is not sent again, and a copy on a tag the source does not have
    is the store's refusal. Catches: a copy sent twice after a stall, or a
    condition on the source that is dropped on the way."""
    var mem = Mem()
    var source = mem.put(Path.parse("src"), bytes_of(4, 1))
    var e0 = _endpoint(mem)
    var e1 = _endpoint(mem)
    var up = _up(e0, e1)
    e0.fail_next_with(STORE_OP_COPY, _not_sent())
    var copied = up.copy_object(Path.parse("src"), source.etag, Path.parse("dst"))
    assert_equal(copied.size, Int64(4))
    assert_equal(mem.get(Path.parse("dst")), bytes_of(4, 1))
    assert_equal(e1.calls(STORE_OP_COPY), Int64(1))
    var refused = False
    try:
        _ = up.copy_object(Path.parse("src"), String('"not-its-tag"'), Path.parse("other"))
    except:
        refused = True
    assert_true(refused)
    var f0 = _endpoint(mem)
    var f1 = _endpoint(mem)
    var once = _up(f0, f1)
    f0.fail_next_with(STORE_OP_COPY, _stalled())
    var kind = UInt8(0)
    try:
        _ = once.copy_object(Path.parse("src"), String(""), Path.parse("dst2"))
    except e:
        kind = StoreError.kind_of(String(e))
    assert_equal(kind, STORE_ERR_STALLED)
    assert_equal(f1.calls(STORE_OP_COPY), Int64(0))


def test_a_clients_multipart_upload_passes_through_each_step() raises:
    """A client's upload of two parts, each step's connect failing once on
    the first endpoint: every step is sent on, and the object is the two
    parts in order. Catches: a step of a client's upload lost to a dead
    endpoint, or parts joined out of order."""
    var mem = Mem()
    var e0 = _endpoint(mem)
    var e1 = _endpoint(mem)
    var up = _up(e0, e1)
    var key = Path.parse("big")
    e0.fail_next_with(STORE_OP_CREATE_UPLOAD, _not_sent())
    var upload = up.create_upload(key, PutOptions())
    var parts = List[CompletedPart]()
    for n in range(1, 3):
        e0.fail_next_with(STORE_OP_UPLOAD_PART, _not_sent())
        var body = Held(bytes_of(3, n))
        var etag = up.upload_part(key, upload, n, 3, body)
        parts.append(CompletedPart(n, etag))
    e0.fail_next_with(STORE_OP_COMPLETE_UPLOAD, _not_sent())
    var meta = up.complete_upload(key, upload, parts, WritePrecondition.if_none_match_star())
    assert_equal(meta.size, Int64(6))
    var want = bytes_of(3, 1)
    want.extend(bytes_of(3, 2))
    assert_equal(mem.get(key), want)
    assert_equal(e1.calls(STORE_OP_CREATE_UPLOAD), Int64(1))
    assert_equal(e1.calls(STORE_OP_UPLOAD_PART), Int64(2))
    assert_equal(e1.calls(STORE_OP_COMPLETE_UPLOAD), Int64(1))


def test_a_part_of_another_length_than_declared_is_not_stored() raises:
    """A part whose body ends short of its length, or goes on past it, raises
    and is not stored; a negative length is refused before any send.
    Catches: a part cut short stored as if whole."""
    var mem = Mem()
    var e0 = _endpoint(mem)
    var e1 = _endpoint(mem)
    var up = _up(e0, e1)
    var key = Path.parse("big")
    var upload = up.create_upload(key, PutOptions())
    var short = Held(bytes_of(2))
    var said = String()
    try:
        _ = up.upload_part(key, upload, 1, 3, short)
    except e:
        said = String(e)
    assert_equal(said, "UpstreamError: the body ended after 2 of the 3 bytes declared")
    var long = Held(bytes_of(4))
    try:
        _ = up.upload_part(key, upload, 1, 3, long)
    except e:
        said = String(e)
    assert_equal(said, "UpstreamError: the body goes on past the 3 bytes declared")
    var calls = e0.calls(STORE_OP_UPLOAD_PART) + e1.calls(STORE_OP_UPLOAD_PART)
    var any = Held(bytes_of(1))
    var kind = UInt8(0)
    try:
        _ = up.upload_part(key, upload, 1, -1, any)
    except e:
        kind = StoreError.kind_of(String(e))
    assert_equal(kind, STORE_ERR_MALFORMED)
    assert_equal(e0.calls(STORE_OP_UPLOAD_PART) + e1.calls(STORE_OP_UPLOAD_PART), calls)
    var parts = List[CompletedPart]()
    var nothing = False
    try:
        _ = up.complete_upload(key, upload, parts, WritePrecondition.none())
    except:
        nothing = True
    assert_true(nothing)
    assert_equal(len(mem.list_with_delimiter(Path.parse("big")).objects), 0)


def test_a_clients_abort_is_sent_on_after_a_failed_connect_and_an_unknown_upload_is_the_error() raises:
    """An abort whose connect failed is sent on and ends the upload; an abort
    of an upload the store does not hold is the store's not-found, raised to
    the caller. Catches: an abort lost to a dead endpoint, or an unknown
    upload answered as aborted."""
    var mem = Mem()
    var e0 = _endpoint(mem)
    var e1 = _endpoint(mem)
    var up = _up(e0, e1)
    var key = Path.parse("big")
    var upload = up.create_upload(key, PutOptions())
    e0.fail_next_with(STORE_OP_ABORT_UPLOAD, _not_sent())
    up.abort_upload(key, upload)
    assert_equal(e1.calls(STORE_OP_ABORT_UPLOAD), Int64(1))
    var kind = UInt8(0)
    try:
        up.abort_upload(key, UploadId(String("no-such-upload")))
    except e:
        kind = StoreError.kind_of(String(e))
    assert_equal(kind, STORE_ERR_NOT_FOUND)
    assert_false(up.pending() > 0)


def main() raises:
    test_a_listing_is_read_from_the_store_page_by_page()
    test_a_listing_is_sent_again_after_a_failed_connect_or_a_stall()
    test_a_delete_is_sent_on_only_after_a_failed_connect()
    test_a_copy_lands_once_and_is_sent_on_only_after_a_failed_connect()
    test_a_clients_multipart_upload_passes_through_each_step()
    test_a_part_of_another_length_than_declared_is_not_stored()
    test_a_clients_abort_is_sent_on_after_a_failed_connect_and_an_unknown_upload_is_the_error()
