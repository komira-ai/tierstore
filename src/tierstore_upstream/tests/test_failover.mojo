# =============================================================================
# test_failover.mojo: how a request goes to the endpoints of an upstream
# (upstream.mojo, health.mojo), on endpoints that fail as the tests plan.
#
# The cases follow the Rust release's endpoint tests
# (crates/objstore-s3/src/s3/health/wire_tests.rs and the failover cases of
# crates/objstore-s3/tests/s3_rotating.rs):
#   an_endpoint_that_refuses_the_connection_is_set_aside,
#   a_stalled_write_is_not_sent_again_and_a_stalled_head_is,
#   the_last_endpoint_in_turn_is_never_set_aside_and_its_stall_is_the_error,
#   a_probe_with_no_answer_sets_the_endpoint_aside_longer_and_an_answered_one_brings_it_back,
# and the bound on the sends (`endpoint_attempts`), the rule that a request
# whose body or sink was touched is not sent again, and a conditional delete
# sent on after a failed connect. Not ported: the connection slots and the
# request classes (komira's objectstore_s3 has its own pool), the stalls of
# two requests at once (one thread here) and TLS.
#
# Each endpoint is komira's FaultStore (fails a call before it reaches the
# store) over tierstore_upstream's CutStore (fails it after), over one shared
# in-memory store: the front doors of one bucket.
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true

from clock import ManualClock
from containers.slab import Slab
from objectstore import (
    FaultStore,
    GetRange,
    Path,
    STORE_ERR_NOT_FOUND,
    STORE_ERR_NOT_SENT,
    STORE_ERR_STALLED,
    STORE_OP_DELETE_IF_MATCH,
    STORE_OP_GET,
    STORE_OP_HEAD,
    STORE_OP_PUT,
    SharedInMemoryConditionalStore,
    StoreError,
    WritePrecondition,
)
from tierstore_upstream import (
    FIRST_ASIDE_NS,
    Collected,
    CutStore,
    Held,
    PROBE_KEY,
    Upstream,
    UpstreamTuning,
    bytes_of,
)

comptime Mem = SharedInMemoryConditionalStore
comptime Endpoint = FaultStore[CutStore[Mem]]
comptime Up = Upstream[Endpoint, ManualClock]
comptime T0 = UInt64(1_000_000_000_000)


def _endpoint(mem: Mem) -> Endpoint:
    return Endpoint(CutStore[Mem](mem.clone()))


def _up(clock: ManualClock, tuning: UpstreamTuning, e0: Endpoint) raises -> Up:
    var eps = Slab[Endpoint]()
    eps.append(e0.clone())
    return Up(eps^, clock.copy(), tuning)


def _up(clock: ManualClock, tuning: UpstreamTuning, e0: Endpoint, e1: Endpoint) raises -> Up:
    var eps = Slab[Endpoint]()
    eps.append(e0.clone())
    eps.append(e1.clone())
    return Up(eps^, clock.copy(), tuning)


def _up(clock: ManualClock, tuning: UpstreamTuning, e0: Endpoint, e1: Endpoint, e2: Endpoint) raises -> Up:
    var eps = Slab[Endpoint]()
    eps.append(e0.clone())
    eps.append(e1.clone())
    eps.append(e2.clone())
    return Up(eps^, clock.copy(), tuning)


def _flags(aside: List[Bool]) -> String:
    var out = String()
    for i in range(len(aside)):
        out += "a" if aside[i] else "-"
    return out^


def _not_sent() -> StoreError:
    return StoreError.not_sent(String("connect refused (test)"))


def _stalled() -> StoreError:
    return StoreError.stalled(String("no answer in time (test)"))


def _write(mut up: Up, key: String, n: Int) raises:
    var body = Held(bytes_of(n))
    _ = up.write(Path.parse(key), Int64(n), WritePrecondition.none(), body)


def _head_kind(mut up: Up, key: String) raises -> UInt8:
    try:
        _ = up.head(Path.parse(key))
    except e:
        return StoreError.kind_of(String(e))
    return UInt8(0)


def test_an_endpoint_that_refuses_the_connection_is_set_aside() raises:
    """An endpoint whose connection is refused is set aside and the write lands
    on the next; the writes after it go to the others alone: five writes, five
    objects, each written once. Catches: a failed connect that fails the
    request, or an endpoint that refused tried again by every request."""
    var mem = Mem()
    var clock = ManualClock(start_ns=T0)
    var e0 = _endpoint(mem)
    var e1 = _endpoint(mem)
    var e2 = _endpoint(mem)
    var up = _up(clock, UpstreamTuning(seed=3), e0, e1, e2)
    e0.fail_next_with(STORE_OP_PUT, _not_sent())
    for i in range(5):
        _write(up, String("k", i), 8)
    for i in range(5):
        assert_equal(mem.head(Path.parse(String("k", i))).size, Int64(8))
    assert_equal(e0.calls(STORE_OP_PUT), Int64(1))
    assert_equal(e1.calls(STORE_OP_PUT) + e2.calls(STORE_OP_PUT), Int64(5))
    assert_equal(_flags(up.set_aside()), "a--")
    assert_equal(up.pending(), 0)


def test_a_stalled_write_is_not_sent_again_and_a_stalled_head_is() raises:
    """A write whose endpoint stalls is not sent again (it may have landed) but
    sets the endpoint aside, so the next write goes to the other endpoint and
    lands there; a HEAD that stalls is sent on to the next endpoint and
    answered. Catches: a write sent twice after a stall, or a read that fails
    when another endpoint could answer it."""
    var mem = Mem()
    var clock = ManualClock(start_ns=T0)
    var e0 = _endpoint(mem)
    var e1 = _endpoint(mem)
    var up = _up(clock, UpstreamTuning(seed=3), e0, e1)
    e0.inner().cut_next_put(0, _stalled())
    var kind = UInt8(0)
    try:
        _write(up, "k", 8)
    except e:
        kind = StoreError.kind_of(String(e))
    assert_equal(kind, STORE_ERR_STALLED)
    assert_equal(e1.calls(STORE_OP_PUT), Int64(0))
    assert_equal(_flags(up.set_aside()), "a-")
    _write(up, "k", 8)
    assert_equal(e1.calls(STORE_OP_PUT), Int64(1))
    assert_equal(mem.head(Path.parse("k")).size, Int64(8))

    var f0 = _endpoint(mem)
    var f1 = _endpoint(mem)
    var reads = _up(clock, UpstreamTuning(seed=4), f0, f1)
    f0.fail_next_with(STORE_OP_HEAD, _stalled())
    assert_equal(reads.head(Path.parse("k")).size, Int64(8))
    assert_equal(f0.calls(STORE_OP_HEAD), Int64(1))
    assert_equal(f1.calls(STORE_OP_HEAD), Int64(1))
    assert_equal(_flags(reads.set_aside()), "a-")


def test_the_last_endpoint_in_turn_is_never_set_aside_and_its_stall_is_the_error() raises:
    """With two silent endpoints the first is set aside and the read is sent on
    to the second, whose stall is then the read's error; the second stays in
    turn and takes the next read. With one silent endpoint the stall is the
    error and the endpoint is never set aside. Catches: every endpoint set
    aside, or a stall of the last endpoint sent again for ever."""
    var mem = Mem()
    var clock = ManualClock(start_ns=T0)
    var e0 = _endpoint(mem)
    var e1 = _endpoint(mem)
    var up = _up(clock, UpstreamTuning(seed=5), e0, e1)
    e0.fail_next_with(STORE_OP_HEAD, _stalled())
    e1.fail_next_with(STORE_OP_HEAD, _stalled())
    assert_equal(_head_kind(up, "k"), STORE_ERR_STALLED)
    assert_equal(_flags(up.set_aside()), "a-")
    assert_equal(_head_kind(up, "k"), STORE_ERR_NOT_FOUND)
    assert_equal(e1.calls(STORE_OP_HEAD), Int64(2))

    var only = _endpoint(mem)
    var one = _up(clock, UpstreamTuning(seed=5), only)
    only.fail_next_with(STORE_OP_HEAD, _stalled())
    assert_equal(_head_kind(one, "k"), STORE_ERR_STALLED)
    assert_equal(only.calls(STORE_OP_HEAD), Int64(1))
    assert_equal(_flags(one.set_aside()), "-")


def test_a_request_is_sent_at_most_endpoint_attempts_times() raises:
    """A request that never reached a store is sent on to the next endpoint,
    at most `endpoint_attempts` times in all, and the last failure is the
    error; with one attempt it is sent once. Catches: a request sent round a
    dead cluster for ever, or a bound that is off by one."""
    var mem = Mem()
    var clock = ManualClock(start_ns=T0)
    var e0 = _endpoint(mem)
    var e1 = _endpoint(mem)
    var e2 = _endpoint(mem)
    var up = _up(clock, UpstreamTuning(seed=6), e0, e1, e2)
    for _ in range(3):
        e0.fail_next_with(STORE_OP_HEAD, _not_sent())
        e1.fail_next_with(STORE_OP_HEAD, _not_sent())
        e2.fail_next_with(STORE_OP_HEAD, _not_sent())
    assert_equal(_head_kind(up, "k"), STORE_ERR_NOT_SENT)
    assert_equal(e0.calls(STORE_OP_HEAD) + e1.calls(STORE_OP_HEAD) + e2.calls(STORE_OP_HEAD), Int64(3))

    var tuning = UpstreamTuning(seed=6)
    tuning.endpoint_attempts = 1
    var g0 = _endpoint(mem)
    var g1 = _endpoint(mem)
    var once = _up(clock, tuning, g0, g1)
    g0.fail_next_with(STORE_OP_HEAD, _not_sent())
    assert_equal(_head_kind(once, "k"), STORE_ERR_NOT_SENT)
    assert_equal(g1.calls(STORE_OP_HEAD), Int64(0))


def test_a_write_whose_body_was_read_is_not_sent_again() raises:
    """A PUT that took bytes of its body before its send failed is not sent
    again, even when the failure says the store never saw it, and nothing is
    looked after; one that took none is sent on and lands whole. Catches: a
    body read twice, which would write the object short of its first bytes."""
    var mem = Mem()
    var clock = ManualClock(start_ns=T0)
    var e0 = _endpoint(mem)
    var e1 = _endpoint(mem)
    var up = _up(clock, UpstreamTuning(seed=7), e0, e1)
    e0.inner().cut_next_put(3, _not_sent())
    var kind = UInt8(0)
    try:
        _write(up, "k", 8)
    except e:
        kind = StoreError.kind_of(String(e))
    assert_equal(kind, STORE_ERR_NOT_SENT)
    assert_equal(e1.calls(STORE_OP_PUT), Int64(0))
    assert_equal(up.pending(), 0)
    var missing = False
    try:
        _ = mem.head(Path.parse("k"))
    except:
        missing = True
    assert_true(missing)

    var g0 = _endpoint(mem)
    var g1 = _endpoint(mem)
    var again = _up(clock, UpstreamTuning(seed=7), g0, g1)
    g0.inner().cut_next_put(0, _not_sent())
    _write(again, "j", 8)
    assert_equal(mem.get(Path.parse("j")), bytes_of(8))
    assert_equal(g0.calls(STORE_OP_PUT), Int64(1))
    assert_equal(g1.calls(STORE_OP_PUT), Int64(1))


def test_a_read_whose_sink_had_bytes_is_not_sent_again() raises:
    """A read that stalled after it gave its sink bytes raises the stall and
    is not sent again (the sink would get them twice); one that stalled before
    any byte is sent on and the sink gets the object whole, once. Catches: a
    read sent again after part of it was given, which repeats bytes."""
    var mem = Mem()
    _ = mem.put(Path.parse("obj"), bytes_of(10))
    var clock = ManualClock(start_ns=T0)
    var e0 = _endpoint(mem)
    var e1 = _endpoint(mem)
    var up = _up(clock, UpstreamTuning(seed=8), e0, e1)
    e0.inner().stall_next_get(4)
    var sink = Collected()
    var kind = UInt8(0)
    try:
        _ = up.get_stream(Path.parse("obj"), None, sink)
    except e:
        kind = StoreError.kind_of(String(e))
    assert_equal(kind, STORE_ERR_STALLED)
    assert_equal(len(sink.bytes), 4)
    assert_equal(e1.calls(STORE_OP_GET), Int64(0))

    var g0 = _endpoint(mem)
    var g1 = _endpoint(mem)
    var again = _up(clock, UpstreamTuning(seed=8), g0, g1)
    g0.inner().stall_next_get(0)
    var whole = Collected()
    var meta = again.get_stream(Path.parse("obj"), GetRange.bounded(2, 6), whole)
    var all = bytes_of(10)
    var want = List[UInt8]()
    for i in range(2, 6):
        want.append(all[i])
    assert_equal(whole.bytes, want)
    assert_equal(meta.size, Int64(10))
    assert_equal(g1.calls(STORE_OP_GET), Int64(1))


def test_a_conditional_delete_is_sent_on_only_after_a_failed_connect() raises:
    """A conditional delete whose connect failed is sent on and deletes the
    object; one that stalled is not sent again (it may have deleted), and its
    stall is the error. Catches: a delete sent twice, or one lost to a dead
    endpoint while another could take it."""
    var mem = Mem()
    var meta = mem.put(Path.parse("a"), bytes_of(3))
    _ = mem.put(Path.parse("b"), bytes_of(3))
    var clock = ManualClock(start_ns=T0)
    var e0 = _endpoint(mem)
    var e1 = _endpoint(mem)
    var e2 = _endpoint(mem)
    var up = _up(clock, UpstreamTuning(seed=9), e0, e1, e2)
    e0.fail_next_with(STORE_OP_DELETE_IF_MATCH, _not_sent())
    up.delete_if_match(Path.parse("a"), meta.etag)
    assert_equal(e1.calls(STORE_OP_DELETE_IF_MATCH), Int64(1))
    e2.fail_next_with(STORE_OP_DELETE_IF_MATCH, _stalled())
    var kind = UInt8(0)
    try:
        up.delete_if_match(Path.parse("b"), mem.head(Path.parse("b")).etag)
    except e:
        kind = StoreError.kind_of(String(e))
    assert_equal(kind, STORE_ERR_STALLED)
    assert_equal(e1.calls(STORE_OP_DELETE_IF_MATCH), Int64(1))
    assert_equal(mem.head(Path.parse("b")).size, Int64(3))


def test_a_probe_with_no_answer_sets_the_endpoint_aside_longer_and_an_answered_one_brings_it_back() raises:
    """When the time aside is up, the next request names a probe of the
    endpoint and is itself served by another; the probe runs in
    `run_pending`, not in the request; a probe with no answer sets the
    endpoint aside for longer; once a probe is answered (a "not found" is an
    answer) the endpoint is back in turn and takes requests again. Catches: an
    endpoint aside for good, one back in turn with no probe, or a probe run
    inside a caller's request."""
    var mem = Mem()
    var clock = ManualClock(start_ns=T0)
    var e0 = _endpoint(mem)
    var e1 = _endpoint(mem)
    var up = _up(clock, UpstreamTuning(seed=10), e0, e1)
    e0.fail_next_with(STORE_OP_HEAD, _not_sent())
    assert_equal(_head_kind(up, "k"), STORE_ERR_NOT_FOUND)
    assert_equal(_flags(up.set_aside()), "a-")
    assert_equal(up.pending(), 0)
    clock.advance_ns(FIRST_ASIDE_NS)
    assert_equal(_head_kind(up, "k"), STORE_ERR_NOT_FOUND)
    assert_equal(e0.calls(STORE_OP_HEAD), Int64(1))
    assert_equal(up.pending(), 1)
    e0.fail_next_with(STORE_OP_HEAD, _not_sent())
    assert_equal(up.run_pending(), 1)
    assert_equal(e0.calls_on(STORE_OP_HEAD, PROBE_KEY), Int64(1))
    assert_equal(_flags(up.set_aside()), "a-")
    clock.advance_ns(FIRST_ASIDE_NS)
    assert_equal(_head_kind(up, "k"), STORE_ERR_NOT_FOUND)
    assert_equal(up.pending(), 0)
    clock.advance_ns(2 * FIRST_ASIDE_NS)
    assert_equal(_head_kind(up, "k"), STORE_ERR_NOT_FOUND)
    assert_equal(up.run_pending(), 1)
    assert_equal(e0.calls_on(STORE_OP_HEAD, PROBE_KEY), Int64(2))
    assert_equal(_flags(up.set_aside()), "--")
    var before = e0.calls_on(STORE_OP_HEAD, "k")
    for _ in range(4):
        _ = _head_kind(up, "k")
    assert_equal(e0.calls_on(STORE_OP_HEAD, "k") - before, Int64(2))


def main() raises:
    test_an_endpoint_that_refuses_the_connection_is_set_aside()
    test_a_stalled_write_is_not_sent_again_and_a_stalled_head_is()
    test_the_last_endpoint_in_turn_is_never_set_aside_and_its_stall_is_the_error()
    test_a_request_is_sent_at_most_endpoint_attempts_times()
    test_a_write_whose_body_was_read_is_not_sent_again()
    test_a_read_whose_sink_had_bytes_is_not_sent_again()
    test_a_conditional_delete_is_sent_on_only_after_a_failed_connect()
    test_a_probe_with_no_answer_sets_the_endpoint_aside_longer_and_an_answered_one_brings_it_back()
    print("test_failover: PASS")
