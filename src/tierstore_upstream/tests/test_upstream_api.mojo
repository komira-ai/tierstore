# =============================================================================
# test_upstream_api.mojo: the edges of the upstream's interface
# (upstream.mojo, fate.mojo, bodies.mojo, testing.mojo): what it refuses when
# it is made, the part sizes of a multipart write (the Rust release's
# part_sizes_keep_s3s_rules_at_the_boundaries, crates/objstore-s3/src/s3/
# multipart.rs), how each store error is read, a body that is not the length
# it declared, the failover of the verbs of a multipart write, one probe per
# endpoint, and the calls the test store passes through.
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true

from clock import ManualClock
from containers.slab import Slab
from objectstore import (
    FaultStore,
    Path,
    STORE_ERR_MALFORMED,
    STORE_ERR_NOT_SENT,
    STORE_ERR_TOO_LARGE,
    STORE_ERR_TRANSPORT,
    STORE_OP_ABORT_UPLOAD,
    STORE_OP_COMPLETE_UPLOAD,
    STORE_OP_CREATE_UPLOAD,
    STORE_OP_HEAD,
    STORE_OP_PUT,
    STORE_OP_UPLOAD_PART,
    SharedInMemoryConditionalStore,
    StoreError,
    WritePrecondition,
)
from tierstore_upstream import (
    CHUNK_BYTES,
    CUT_PUT_LOOK_AFTER_NS,
    CutStore,
    ENDPOINT_ATTEMPTS,
    FATE_ANSWERED,
    FATE_CUT,
    FATE_REFUSED,
    FATE_STALLED,
    FATE_UNSENT,
    FIRST_ASIDE_NS,
    Failing,
    Held,
    MAX_PARTS,
    MAX_PART_BYTES,
    PART_BYTES,
    PROBE_HOLD_NS,
    SINGLE_PUT_MAX,
    Upstream,
    UpstreamTuning,
    bytes_of,
    fate_of,
    part_size_of,
)

comptime Mem = SharedInMemoryConditionalStore
comptime Endpoint = FaultStore[CutStore[Mem]]
comptime Up = Upstream[Endpoint, ManualClock]
comptime T0 = UInt64(1_000_000_000_000)
comptime MIB = Int64(1 << 20)
comptime GIB = Int64(1 << 30)


def _endpoint(mem: Mem) -> Endpoint:
    return Endpoint(CutStore[Mem](mem.clone()))


def _small_puts(seed: UInt64) -> UpstreamTuning:
    """Writes past 4 bytes are multipart uploads."""
    var tuning = UpstreamTuning(seed=seed)
    tuning.single_put_max = 4
    return tuning^


def _up(clock: ManualClock, tuning: UpstreamTuning, e0: Endpoint) raises -> Up:
    var eps = Slab[Endpoint]()
    eps.append(e0.clone())
    return Up(eps^, clock.copy(), tuning)


def _up(clock: ManualClock, tuning: UpstreamTuning, e0: Endpoint, e1: Endpoint) raises -> Up:
    var eps = Slab[Endpoint]()
    eps.append(e0.clone())
    eps.append(e1.clone())
    return Up(eps^, clock.copy(), tuning)


def _refusal(var eps: Slab[Endpoint], tuning: UpstreamTuning) -> String:
    try:
        _ = Up(eps^, ManualClock(), tuning)
    except e:
        return String(e)
    return String()


def test_an_upstream_refuses_no_endpoint_and_settings_below_one() raises:
    """An upstream of no endpoint, of fewer than one send per request or of
    pieces below one byte is refused, each with its text; the defaults are the
    Rust release's. Catches: an upstream with nothing to send to, or one that
    never sends."""
    var mem = Mem()
    assert_equal(_refusal(Slab[Endpoint](), UpstreamTuning(seed=1)), "UpstreamError: an upstream has at least one endpoint")
    var none = UpstreamTuning(seed=1)
    none.endpoint_attempts = 0
    var eps = Slab[Endpoint]()
    eps.append(_endpoint(mem))
    assert_equal(_refusal(eps^, none), "UpstreamError: endpoint_attempts is 0; at least 1")
    var empty = UpstreamTuning(seed=1)
    empty.chunk_bytes = 0
    var more = Slab[Endpoint]()
    more.append(_endpoint(mem))
    assert_equal(_refusal(more^, empty), "UpstreamError: chunk_bytes is 0; at least 1")

    var tuning = UpstreamTuning(seed=1)
    assert_equal(tuning.endpoint_attempts, ENDPOINT_ATTEMPTS)
    assert_equal(tuning.endpoint_attempts, 3)
    assert_equal(tuning.single_put_max, SINGLE_PUT_MAX)
    assert_equal(tuning.single_put_max, 5 * GIB)
    assert_equal(tuning.part_bytes, PART_BYTES)
    assert_equal(tuning.part_bytes, 16 * MIB)
    assert_equal(tuning.chunk_bytes, CHUNK_BYTES)
    assert_equal(tuning.cut_put_look_after_ns, CUT_PUT_LOOK_AFTER_NS)
    assert_equal(tuning.probe_hold_ns, PROBE_HOLD_NS)
    assert_equal(PROBE_HOLD_NS, UInt64(62_000_000_000))


def test_part_sizes_keep_s3s_rules_at_the_boundaries() raises:
    """16 MiB parts up to 10,000 of them, then the least whole number of MiB
    that fits the object in 10,000 parts, up to 5 GiB; none past that; a base
    below 5 MiB is taken as 5 MiB. Catches: a part size that breaks S3's
    rules at the edges, or an overflow near the largest length."""
    assert_equal(part_size_of(1, PART_BYTES).value(), PART_BYTES)
    assert_equal(part_size_of(PART_BYTES + 1, PART_BYTES).value(), PART_BYTES)
    var most_at_16_mib = PART_BYTES * MAX_PARTS
    assert_equal(part_size_of(most_at_16_mib, PART_BYTES).value(), PART_BYTES)
    assert_equal(part_size_of(most_at_16_mib + 1, PART_BYTES).value(), PART_BYTES + MIB)
    assert_equal(part_size_of(5 * GIB + 1, PART_BYTES).value(), PART_BYTES)
    var most = MAX_PART_BYTES * MAX_PARTS
    assert_equal(part_size_of(most, PART_BYTES).value(), MAX_PART_BYTES)
    assert_false(Bool(part_size_of(most + 1, PART_BYTES)))
    assert_false(Bool(part_size_of(Int64.MAX, PART_BYTES)))
    assert_equal(part_size_of(10, 1).value(), 5 * MIB)
    assert_equal(part_size_of(10, 6 * GIB).value(), MAX_PART_BYTES)


def test_each_store_error_has_its_fate() raises:
    """An answer of any status is an answer; NOT_SENT never reached a store;
    STALLED had no answer in time; TRANSPORT and an error that names no store
    kind (a body's) were cut; a refusal before sending is refused. Catches: a
    stall taken for an answer, which would send a write twice, or an answer
    taken for a failed connect, which would set a live endpoint aside."""
    assert_equal(fate_of(String(StoreError.not_found(String("k")).to_error())), FATE_ANSWERED)
    assert_equal(fate_of(String(StoreError.precondition(String("k")).to_error())), FATE_ANSWERED)
    assert_equal(fate_of(String(StoreError.throttled(String("k")).to_error())), FATE_ANSWERED)
    assert_equal(fate_of(String(StoreError.already_exists(String("k")).to_error())), FATE_ANSWERED)
    assert_equal(fate_of(String(StoreError.not_sent(String("k")).to_error())), FATE_UNSENT)
    assert_equal(fate_of(String(StoreError.stalled(String("k")).to_error())), FATE_STALLED)
    assert_equal(fate_of(String(StoreError.transport(String("k")).to_error())), FATE_CUT)
    assert_equal(fate_of("the client went away"), FATE_CUT)
    assert_equal(fate_of(String(StoreError.malformed(String("k")).to_error())), FATE_REFUSED)
    assert_equal(fate_of(String(StoreError.invalid_key(String("k")).to_error())), FATE_REFUSED)
    assert_equal(fate_of(String(StoreError.not_implemented(String("k")).to_error())), FATE_REFUSED)


def _write_message(mut up: Up, key: String, declared: Int, var data: List[UInt8]) -> String:
    var body = Held(data^)
    try:
        _ = up.write(Path.parse(key), Int64(declared), WritePrecondition.none(), body)
    except e:
        return String(e)
    return String()


def test_a_body_shorter_or_longer_than_declared_is_refused_and_keeps_nothing() raises:
    """A body that ends short of the length it declared, or goes on past it,
    raises with the numbers, as a single PUT and as a multipart upload, and no
    object is made. Catches: an object written short of its length, or one
    that drops the tail of its body."""
    var mem = Mem()
    var clock = ManualClock(start_ns=T0)
    var e0 = _endpoint(mem)
    var up = _up(clock, UpstreamTuning(seed=2), e0)
    assert_equal(_write_message(up, "short", 8, bytes_of(5)), "UpstreamError: the body ended after 5 of the 8 bytes declared")
    assert_equal(_write_message(up, "long", 8, bytes_of(9)), "UpstreamError: the body goes on past the 8 bytes declared")
    assert_equal(_write_message(up, "exact", 8, bytes_of(8)), "")
    var multi = _up(clock, _small_puts(2), e0)
    assert_equal(_write_message(multi, "mshort", 8, bytes_of(5)), "UpstreamError: the body ended after 5 of the 8 bytes declared")
    for key in ["short", "long", "mshort"]:
        var missing = False
        try:
            _ = mem.head(Path.parse(key))
        except:
            missing = True
        assert_true(missing)
    assert_equal(mem.get(Path.parse("exact")), bytes_of(8))


def _write_kind(mut up: Up, length: Int64) -> UInt8:
    var body = Held(bytes_of(3))
    try:
        _ = up.write(Path.parse("k"), length, WritePrecondition.none(), body)
    except e:
        return StoreError.kind_of(String(e))
    return UInt8(0)


def test_a_negative_or_unfittable_length_is_refused_before_anything_is_sent() raises:
    """A negative length is MALFORMED and a length no 10,000 parts of 5 GiB hold
    is TOO_LARGE, both before any request. Catches: a request sent with a
    length the store would refuse, or an upload opened that cannot be
    completed."""
    var mem = Mem()
    var clock = ManualClock(start_ns=T0)
    var e0 = _endpoint(mem)
    var up = _up(clock, UpstreamTuning(seed=3), e0)
    assert_equal(_write_kind(up, -1), STORE_ERR_MALFORMED)
    assert_equal(_write_kind(up, Int64.MAX), STORE_ERR_TOO_LARGE)
    assert_equal(e0.calls(STORE_OP_PUT) + e0.calls(STORE_OP_CREATE_UPLOAD), Int64(0))


def _not_sent() -> StoreError:
    return StoreError.not_sent(String("connect refused (test)"))


def test_the_verbs_of_a_multipart_write_are_sent_on_after_a_failed_connect() raises:
    """The create, a part (whose body was not read), the completion and the
    abort of a multipart write are each sent again after a send that never
    reached the store, and the write lands whole. Catches: a multipart write
    lost to one refused connection."""
    var mem = Mem()
    var clock = ManualClock(start_ns=T0)
    var e0 = _endpoint(mem)
    var e1 = _endpoint(mem)
    var up = _up(clock, _small_puts(4), e0, e1)
    e0.fail_next_with(STORE_OP_CREATE_UPLOAD, _not_sent())
    e1.fail_next_with(STORE_OP_UPLOAD_PART, _not_sent())
    e1.fail_next_with(STORE_OP_COMPLETE_UPLOAD, _not_sent())
    var body = Held(bytes_of(10))
    _ = up.write(Path.parse("big"), 10, WritePrecondition.none(), body)
    assert_equal(mem.get(Path.parse("big")), bytes_of(10))
    assert_equal(e1.calls(STORE_OP_CREATE_UPLOAD), Int64(1))
    assert_equal(e1.calls(STORE_OP_UPLOAD_PART), Int64(2))
    assert_equal(e1.calls(STORE_OP_COMPLETE_UPLOAD), Int64(2))

    var failing = Failing(bytes_of(2))
    try:
        _ = up.write(Path.parse("gone"), 10, WritePrecondition.none(), failing)
    except:
        pass
    e1.fail_next_with(STORE_OP_ABORT_UPLOAD, _not_sent())
    assert_equal(up.run_pending(), 1)
    assert_equal(e1.calls(STORE_OP_ABORT_UPLOAD), Int64(2))
    assert_equal(up.cleanups().failed_aborts, UInt64(0))


def test_a_completion_that_fails_hands_its_abort_over() raises:
    """A multipart write whose completion fails raises that error and hands the
    abort of its upload over. Catches: an upload left open by a completion
    that failed."""
    var mem = Mem()
    var clock = ManualClock(start_ns=T0)
    var e0 = _endpoint(mem)
    var up = _up(clock, _small_puts(5), e0)
    e0.fail_next(STORE_OP_COMPLETE_UPLOAD, 1)
    var body = Held(bytes_of(10))
    var kind = UInt8(0)
    try:
        _ = up.write(Path.parse("big"), 10, WritePrecondition.none(), body)
    except e:
        kind = StoreError.kind_of(String(e))
    assert_equal(kind, STORE_ERR_TRANSPORT)
    assert_equal(up.pending(), 1)
    assert_equal(up.run_pending(), 1)
    assert_equal(e0.calls(STORE_OP_ABORT_UPLOAD), Int64(1))


def test_a_create_that_never_reached_the_store_leaves_nothing_to_abort() raises:
    """A multipart write whose create never reached the store (three sends to
    the one endpoint) raises NOT_SENT and leaves no abort to send. Catches: an
    abort queued for an upload that was never opened."""
    var mem = Mem()
    var clock = ManualClock(start_ns=T0)
    var e0 = _endpoint(mem)
    var up = _up(clock, _small_puts(6), e0)
    for _ in range(3):
        e0.fail_next_with(STORE_OP_CREATE_UPLOAD, _not_sent())
    var body = Held(bytes_of(10))
    var kind = UInt8(0)
    try:
        _ = up.write(Path.parse("big"), 10, WritePrecondition.none(), body)
    except e:
        kind = StoreError.kind_of(String(e))
    assert_equal(kind, STORE_ERR_NOT_SENT)
    assert_equal(e0.calls(STORE_OP_CREATE_UPLOAD), Int64(3))
    assert_equal(up.pending(), 0)


def test_one_probe_is_due_per_endpoint_however_often_it_is_named() raises:
    """An endpoint whose probe is named again (its hold ran out before the probe
    ran) has one probe due, not two. Catches: probes that pile up while
    `run_pending` is late."""
    var mem = Mem()
    var clock = ManualClock(start_ns=T0)
    var e0 = _endpoint(mem)
    var e1 = _endpoint(mem)
    var up = _up(clock, UpstreamTuning(seed=7), e0, e1)
    _ = mem.put(Path.parse("k"), bytes_of(4))
    e0.fail_next_with(STORE_OP_HEAD, _not_sent())
    _ = up.head(Path.parse("k"))
    assert_equal(up.pending(), 0)
    clock.advance_ns(FIRST_ASIDE_NS)
    _ = up.head(Path.parse("k"))
    assert_equal(up.pending(), 1)
    clock.advance_ns(PROBE_HOLD_NS)
    _ = up.head(Path.parse("k"))
    assert_equal(up.pending(), 1)
    assert_equal(up.run_pending(), 1)
    assert_equal(e0.calls(STORE_OP_HEAD), Int64(2))


def test_the_test_store_passes_every_other_call_through() raises:
    """The calls of the test store that no plan touches reach the store it wraps
    unchanged. Catches: a test store that answers for itself, so a test
    passes against a store that is not there."""
    var mem = Mem()
    var store = CutStore[Mem](mem.clone())
    var a = Path.parse("dir/a")
    var made = store.conditional_put(a, bytes_of(3), WritePrecondition.if_none_match_star())
    var swapped = store.compare_and_swap(a, bytes_of(4), made.etag)
    _ = store.put(Path.parse("dir/b"), bytes_of(5))
    assert_equal(store.get(a), bytes_of(4))
    assert_equal(len(store.get_range(a, 1, 2)), 2)
    assert_equal(len(store.list_with_delimiter(Path.parse("dir/")).objects), 2)
    assert_equal(len(store.list_page(Path.parse("dir/"), None, 10).objects), 2)
    _ = store.copy_object(a, swapped.etag, Path.parse("dir/c"))
    assert_equal(mem.get(Path.parse("dir/c")), bytes_of(4))
    store.delete(Path.parse("dir/c"))
    assert_equal(len(mem.list_page(Path.parse("dir/"), None, 10).objects), 2)
    assert_equal(store.coalesce_policy().max_gap_bytes, mem.coalesce_policy().max_gap_bytes)


def main() raises:
    test_an_upstream_refuses_no_endpoint_and_settings_below_one()
    test_part_sizes_keep_s3s_rules_at_the_boundaries()
    test_each_store_error_has_its_fate()
    test_a_body_shorter_or_longer_than_declared_is_refused_and_keeps_nothing()
    test_a_negative_or_unfittable_length_is_refused_before_anything_is_sent()
    test_the_verbs_of_a_multipart_write_are_sent_on_after_a_failed_connect()
    test_a_completion_that_fails_hands_its_abort_over()
    test_a_create_that_never_reached_the_store_leaves_nothing_to_abort()
    test_one_probe_is_due_per_endpoint_however_often_it_is_named()
    test_the_test_store_passes_every_other_call_through()
    print("test_upstream_api: PASS")
