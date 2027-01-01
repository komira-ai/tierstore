# =============================================================================
# test_fill.mojo: the fill's span: a range of a pack is filled into its
# entry, hashed, and read back from the `.pack` file; a second ask of it
# does not reach the store.
# =============================================================================

from std.testing import assert_equal, assert_true

from tierstore_fill import FillError
from tierstore_fill.testing import Rig, file_bytes
from tierstore_upstream import bytes_of
from tstr_codec import TreeDigest


def _slice(bytes: List[UInt8], offset: Int, size: Int) -> List[UInt8]:
    var out = List[UInt8](capacity=size)
    for i in range(offset, offset + size):
        out.append(bytes[i])
    return out^


def test_a_span_fills_hashes_and_reads_back_its_bytes() raises:
    """A file in the middle of a pack of three cells and a bit is filled, and
    the path the client names holds its bytes at the offset it names.
    Catches: a range written at another offset of the `.pack`, and a span
    given before its bytes are in the file."""
    var rig = Rig("fill_span")
    var pack = bytes_of(3 * 1048576 + 12345, 3)
    rig.put("packs/p1", pack)
    var client = rig.client()
    var want = _slice(pack, 1_500_000, 1_000_000)
    var held = client.span(TreeDigest.of(Span(want)), 1_000_000, "packs/p1", 1_500_000)
    assert_equal(held.offset, UInt64(1_500_000))
    assert_equal(_slice(file_bytes(held.path), Int(held.offset), 1_000_000), want)
    rig.stop()


def test_a_second_span_of_the_same_range_does_not_reach_the_store() raises:
    """The same file asked twice is filled once: the second ask is answered
    from the cells present, with no HEAD and no GET. Catches: a fill that
    asks the store again for cells it holds, and one that opens the entry a
    second time (which its lock refuses)."""
    var rig = Rig("fill_twice")
    var pack = bytes_of(2 * 1048576, 5)
    rig.put("packs/p2", pack)
    var client = rig.client()
    var want = _slice(pack, 100, 1_500_000)
    var digest = TreeDigest.of(Span(want))
    var first = client.span(digest, 1_500_000, "packs/p2", 100)
    var heads = rig.heads()
    var gets = rig.gets()
    var got = rig.got()
    assert_true(heads > 0 and gets > 0)
    var second = client.span(digest, 1_500_000, "packs/p2", 100)
    assert_equal(second.path, first.path)
    assert_equal(rig.heads(), heads)
    assert_equal(rig.gets(), gets)
    assert_equal(rig.got(), got)
    rig.stop()


def test_a_whole_object_is_a_span_at_offset_zero() raises:
    """An object `cas/l/<hex>` that is not in a pack is filled whole, by the
    same call. Catches: a span of a key that is not a pack."""
    var rig = Rig("fill_whole")
    var object = bytes_of(70_000, 9)
    rig.put("cas/l/0001", object)
    var client = rig.client()
    var held = client.span(TreeDigest.of(Span(object)), 70_000, "cas/l/0001", 0)
    assert_equal(held.offset, UInt64(0))
    assert_equal(_slice(file_bytes(held.path), 0, 70_000), object)
    rig.stop()


def test_a_file_of_no_bytes_needs_no_fill() raises:
    """A file of size 0 is the digest of nothing and reaches no store.
    Catches: an ask of an empty range, which the engine has no cells for."""
    var rig = Rig("fill_empty")
    var client = rig.client()
    var empty = List[UInt8]()
    var held = client.span(TreeDigest.of(Span(empty)), 0, "packs/none", 0)
    assert_equal(held.offset, UInt64(0))
    assert_equal(rig.heads(), 0)
    var refused = String()
    try:
        _ = client.span(TreeDigest.of(Span(bytes_of(3))), 0, "packs/none", 0)
    except e:
        refused = String(e)
    assert_true(refused.startswith("FillError: `packs/none`: the 0 bytes at 0 hash to "))
    rig.stop()


def test_a_wrong_digest_is_refused_and_the_right_one_then_served() raises:
    """Bytes that do not hash to the file's digest are not given: the call
    raises, naming both digests. The same range with its own digest is then
    served. Catches: a span given without the SHA-256 check."""
    var rig = Rig("fill_digest")
    var pack = bytes_of(1_200_000, 1)
    rig.put("packs/p3", pack)
    var client = rig.client()
    var want = _slice(pack, 0, 1_200_000)
    var right = TreeDigest.of(Span(want))
    var wrong = TreeDigest.of(Span(bytes_of(5)))
    var said = String()
    try:
        _ = client.span(wrong, 1_200_000, "packs/p3", 0)
    except e:
        said = String(e)
    assert_equal(
        said,
        String("FillError: `packs/p3`: the 1200000 bytes at 0 hash to ", right, ", not the file's ", wrong),
    )
    var held = client.span(right, 1_200_000, "packs/p3", 0)
    assert_equal(_slice(file_bytes(held.path), 0, 1_200_000), want)
    rig.stop()


def test_a_missing_object_is_a_miss_that_fetch_tells_from_other_failures() raises:
    """An object the store does not have is `not in the upstream`, and a
    `fetch` of it raises a `FillError` that says it is a miss; a range past
    the end of an object that exists is a failure that is not a miss.
    Catches: a miss told as a failure (a 5xx for a `NoSuchKey`), and a
    failure told as a miss."""
    var rig = Rig("fill_miss")
    rig.put("packs/small", bytes_of(1000))
    var client = rig.client()
    var said = String()
    try:
        _ = client.span(TreeDigest.of(Span(bytes_of(10))), 10, "packs/gone", 0)
    except e:
        said = String(e)
    assert_equal(said, "FillError: `packs/gone` is not in the upstream")
    var miss = Optional[FillError]()
    try:
        _ = client.fetch("packs/gone", 0, 10)
    except e:
        miss = Optional[FillError](e^)
    assert_true(miss.value().is_miss())
    assert_equal(miss.value().message, "FillError: `packs/gone` is not in the upstream")
    var past = String()
    try:
        _ = client.span(TreeDigest.of(Span(bytes_of(10))), 600, "packs/small", 700)
    except e:
        past = String(e)
    assert_equal(
        past, "FillError: `packs/small`: the range of 600 bytes at 700 is past the end of the object (1000 bytes)"
    )
    rig.stop()


def test_fetch_cuts_a_length_past_the_end_to_the_object() raises:
    """`fetch` names the `.pack` path, the offset and the length cut at the
    end of the object, and the object's size; a range that starts at or past
    the end is of no bytes. Catches: a length that is not cut, and a range
    past the end that is a failure."""
    var rig = Rig("fill_fetch")
    var object = bytes_of(2_500_000, 2)
    rig.put("obj/a", object)
    var client = rig.client()
    var got = client.fetch("obj/a", 2_000_000, 10_000_000)
    assert_equal(got.offset, UInt64(2_000_000))
    assert_equal(got.length, UInt64(500_000))
    assert_equal(got.object_size, UInt64(2_500_000))
    assert_equal(_slice(file_bytes(got.path), 2_000_000, 500_000), _slice(object, 2_000_000, 500_000))
    var within = client.fetch("obj/a", 10, 20)
    assert_equal(within.length, UInt64(20))
    assert_equal(_slice(file_bytes(within.path), 10, 20), _slice(object, 10, 20))
    var at_end = client.fetch("obj/a", 2_500_000, 10)
    assert_equal(at_end.length, UInt64(0))
    assert_equal(at_end.object_size, UInt64(2_500_000))
    var beyond = client.fetch("obj/a", 9_000_000, 10)
    assert_equal(beyond.length, UInt64(0))
    rig.stop()


def test_a_call_after_stop_is_refused() raises:
    """A client whose service was stopped is answered `the fill service is
    stopped`, of the kind a caller tells from a miss. Catches: a call that
    waits for a service that is gone."""
    var rig = Rig("fill_stopped")
    rig.put("obj/b", bytes_of(100))
    var client = rig.client()
    rig.stop()
    var stopped = Optional[FillError]()
    try:
        _ = client.fetch("obj/b", 0, 10)
    except e:
        stopped = Optional[FillError](e^)
    assert_equal(stopped.value().message, "FillError: the fill service is stopped")
    assert_true(not stopped.value().is_miss())


def main() raises:
    test_a_span_fills_hashes_and_reads_back_its_bytes()
    test_a_second_span_of_the_same_range_does_not_reach_the_store()
    test_a_whole_object_is_a_span_at_offset_zero()
    test_a_file_of_no_bytes_needs_no_fill()
    test_a_wrong_digest_is_refused_and_the_right_one_then_served()
    test_a_missing_object_is_a_miss_that_fetch_tells_from_other_failures()
    test_fetch_cuts_a_length_past_the_end_to_the_object()
    test_a_call_after_stop_is_refused()
