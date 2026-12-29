# =============================================================================
# test_abort_retry.mojo: the abort of a multipart upload that failed, the
# list of failed aborts and the passes that send them again (cleanup.mojo,
# upstream.mojo).
#
# The cases follow the Rust release's crates/objstore-s3/tests/s3_cleanup.rs:
#   a_failed_upload_gives_its_error_before_its_abort_is_answered (the abort
#   runs after the write raised, not in it),
#   an_abort_that_fails_is_kept_and_sent_again_when_the_store_answers,
#   an_abort_that_fails_again_stays_kept,
#   a_write_that_completes_leaves_nothing_to_clean_up,
# and the unit tests of crates/objstore-s3/src/s3/cleanup.rs:
#   with_every_place_taken_no_task_is_spawned (its abort and pass parts),
#   a_pass_stops_at_its_first_failure_and_drops_an_upload_out_of_tries,
#   the_failed_aborts_stay_at_their_bound_and_drop_the_oldest,
#   an_upload_tried_every_time_is_left_to_the_lifecycle_rule,
#   passes_wait_a_growing_capped_jittered_delay_after_a_failure,
#   the_jitter_keeps_half_to_all_of_a_wait,
# with the pass's deadline on a clock the store moves, and an abort that finds
# its upload gone. Not ported: the cases outside a runtime and with the store
# gone (there is no runtime here: the upstream holds its work).
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true

from clock import ManualClock
from containers.slab import Slab
from objectstore import (
    FaultStore,
    Path,
    STORE_ERR_NOT_FOUND,
    STORE_OP_ABORT_UPLOAD,
    STORE_OP_UPLOAD_PART,
    SharedInMemoryConditionalStore,
    StoreError,
    WritePrecondition,
)
from tierstore_upstream import (
    ABORT_TRIES,
    CLEANUPS_AT_ONCE,
    CUT_PUT_LOOK_AFTER_NS,
    CutStore,
    FAILED_ABORTS_KEPT,
    FailedAborts,
    Failing,
    Held,
    MIN_PART_BYTES,
    RETRY_CAP_NS,
    RETRY_FIRST_NS,
    Upload,
    Upstream,
    UpstreamTuning,
    bytes_of,
    jitter_permille,
    next_wait,
)

comptime Mem = SharedInMemoryConditionalStore
comptime Endpoint = FaultStore[CutStore[Mem]]
comptime Up = Upstream[Endpoint, ManualClock]
comptime T0 = UInt64(1_000_000_000_000)


def _up(clock: ManualClock, e0: Endpoint) raises -> Up:
    """An upstream whose writes past 4 bytes are multipart uploads."""
    var tuning = UpstreamTuning(seed=31)
    tuning.single_put_max = 4
    var eps = Slab[Endpoint]()
    eps.append(e0.clone())
    return Up(eps^, clock.copy(), tuning)


def _failed_upload(mut up: Up, key: String) raises:
    """A multipart write of 10 bytes whose body fails after 6: it raises the
    body's error."""
    var body = Failing(bytes_of(6))
    var message = String()
    try:
        _ = up.write(Path.parse(key), 10, WritePrecondition.none(), body)
    except e:
        message = String(e)
    assert_equal(message, "the client went away")


def _answer(mut up: Up) raises:
    """A request the store answers ("not found")."""
    var kind = UInt8(0)
    try:
        _ = up.head(Path.parse("missing"))
    except e:
        kind = StoreError.kind_of(String(e))
    assert_equal(kind, STORE_ERR_NOT_FOUND)


def _abort_keys(e: Endpoint) -> String:
    """The keys of the aborts the endpoint took, in order."""
    var log = e.call_log()
    var out = String()
    for i in range(len(log)):
        if log[i].op == STORE_OP_ABORT_UPLOAD:
            out += log[i].key
    return out^


def _counts(up: Up) -> String:
    var c = up.cleanups()
    return String("skipped=", c.looks_skipped, " kept=", c.failed_aborts, " dropped=", c.aborts_dropped)


def test_a_failed_upload_gives_its_error_and_hands_its_abort_over() raises:
    """A multipart upload whose body fails raises the body's error with its
    abort not yet sent; the abort is queued and `run_pending` sends it, and
    nothing is kept. Catches: a failed upload that holds its caller until the
    abort is answered, or one whose upload is left open."""
    var mem = Mem()
    var clock = ManualClock(start_ns=T0)
    var e0 = Endpoint(CutStore[Mem](mem.clone()))
    var up = _up(clock, e0)
    _failed_upload(up, "big")
    assert_equal(e0.calls(STORE_OP_ABORT_UPLOAD), Int64(0))
    assert_equal(up.pending(), 1)
    assert_equal(up.run_pending(), 1)
    assert_equal(_abort_keys(e0), "big")
    assert_equal(_counts(up), "skipped=0 kept=0 dropped=0")
    assert_equal(up.pending(), 0)


def test_an_abort_that_fails_is_kept_and_sent_again_when_the_store_answers() raises:
    """An abort the store fails is kept (the gauge is 1), and is sent again, and
    done, when the store next answers a request, whatever that answer is (a
    "not found" here); the list is then empty. Catches: a failed abort that
    is only logged and leaves the upload to the lifecycle rule, and a list
    that is never sent again."""
    var mem = Mem()
    var clock = ManualClock(start_ns=T0)
    var e0 = Endpoint(CutStore[Mem](mem.clone()))
    var up = _up(clock, e0)
    _failed_upload(up, "big")
    e0.fail_next(STORE_OP_ABORT_UPLOAD, 1)
    _ = up.run_pending()
    assert_equal(_counts(up), "skipped=0 kept=1 dropped=0")
    assert_equal(up.pending(), 0)
    _answer(up)
    assert_equal(up.pending(), 1)
    assert_equal(up.run_pending(), 1)
    assert_equal(_abort_keys(e0), "bigbig")
    assert_equal(_counts(up), "skipped=0 kept=0 dropped=0")


def test_an_abort_that_fails_again_stays_kept_and_the_next_pass_waits() raises:
    """An abort that fails again when it is sent again stays on the list, and
    the next pass waits (an answer before its time begins none); a write that
    completes is not held up by the list; once the wait is over an answer
    begins the pass that empties it. Catches: a failed retry that drops the
    upload, or one that loops on a store that fails it."""
    var mem = Mem()
    var clock = ManualClock(start_ns=T0)
    var e0 = Endpoint(CutStore[Mem](mem.clone()))
    var up = _up(clock, e0)
    _failed_upload(up, "big")
    e0.fail_next(STORE_OP_ABORT_UPLOAD, 2)
    _ = up.run_pending()
    _answer(up)
    assert_equal(up.run_pending(), 1)
    assert_equal(_counts(up), "skipped=0 kept=1 dropped=0")
    _answer(up)
    assert_equal(up.pending(), 0)
    var small = Held(bytes_of(3))
    _ = up.write(Path.parse("small"), 3, WritePrecondition.none(), small)
    assert_equal(mem.get(Path.parse("small")), bytes_of(3))
    assert_equal(up.pending(), 0)
    clock.advance_ns(RETRY_FIRST_NS)
    _answer(up)
    assert_equal(up.run_pending(), 1)
    assert_equal(_abort_keys(e0), "bigbigbig")
    assert_equal(_counts(up), "skipped=0 kept=0 dropped=0")


def test_a_pass_stops_at_its_first_failure_and_drops_an_upload_out_of_tries() raises:
    """Over two kept aborts, a pass stops at the first that fails (one abort
    sent, that upload put back at the end); once its wait is over the next pass
    sends both, the other first, and empties the list; an upload whose abort
    fails its last try is dropped and counted. Catches: a pass that goes on
    sending to a store that has just refused an abort, that loses the upload
    it failed, or that keeps an upload for ever."""
    var mem = Mem()
    var clock = ManualClock(start_ns=T0)
    var e0 = Endpoint(CutStore[Mem](mem.clone()))
    var up = _up(clock, e0)
    _failed_upload(up, "a")
    _failed_upload(up, "b")
    e0.fail_next(STORE_OP_ABORT_UPLOAD, 3)
    _ = up.run_pending()
    assert_equal(_counts(up), "skipped=0 kept=2 dropped=0")
    _answer(up)
    _ = up.run_pending()
    assert_equal(_abort_keys(e0), "aba")
    assert_equal(_counts(up), "skipped=0 kept=2 dropped=0")
    clock.advance_ns(RETRY_CAP_NS)
    _answer(up)
    _ = up.run_pending()
    assert_equal(_abort_keys(e0), "ababa")
    assert_equal(_counts(up), "skipped=0 kept=0 dropped=0")

    _failed_upload(up, "c")
    e0.fail_next(STORE_OP_ABORT_UPLOAD, Int(ABORT_TRIES))
    _ = up.run_pending()
    for _ in range(Int(ABORT_TRIES) - 1):
        assert_equal(_counts(up), "skipped=0 kept=1 dropped=0")
        clock.advance_ns(RETRY_CAP_NS)
        _answer(up)
        _ = up.run_pending()
    assert_equal(_counts(up), "skipped=0 kept=0 dropped=1")
    assert_equal(_abort_keys(e0), "ababacccccccc")


def test_with_every_place_taken_an_abort_goes_to_the_list() raises:
    """With every place of the work after failed writes taken (16 looks wait
    their time), the abort of one more failed upload is kept on the list at
    once, and an answer begins no pass; once the places are free an answer
    begins the pass that aborts it. Catches: a task for each failed write,
    however many fail, or a pass marked begun with no place for it, which
    would never run."""
    var mem = Mem()
    var clock = ManualClock(start_ns=T0)
    var e0 = Endpoint(CutStore[Mem](mem.clone()))
    var up = _up(clock, e0)
    for i in range(CLEANUPS_AT_ONCE):
        var body = Failing(List[UInt8]())
        try:
            _ = up.write(Path.parse(String("cut", i)), 3, WritePrecondition.none(), body)
        except:
            pass
    assert_equal(up.pending(), CLEANUPS_AT_ONCE)
    _failed_upload(up, "big")
    assert_equal(up.pending(), CLEANUPS_AT_ONCE)
    assert_equal(_counts(up), "skipped=0 kept=1 dropped=0")
    _answer(up)
    assert_equal(up.pending(), CLEANUPS_AT_ONCE)
    clock.advance_ns(CUT_PUT_LOOK_AFTER_NS)
    assert_equal(up.run_pending(), CLEANUPS_AT_ONCE)
    assert_equal(e0.calls(STORE_OP_ABORT_UPLOAD), Int64(0))
    _answer(up)
    assert_equal(up.run_pending(), 1)
    assert_equal(_abort_keys(e0), "big")
    assert_equal(_counts(up), "skipped=0 kept=0 dropped=0")


def test_a_write_that_completes_leaves_nothing_to_clean_up() raises:
    """A write of 3 bytes more than a part of 5 MiB goes whole through the
    upstream: two parts, its completion, nothing queued, no abort and nothing
    kept. Catches: an abort sent after a write that succeeded, or parts cut
    at the wrong place."""
    var mem = Mem()
    var clock = ManualClock(start_ns=T0)
    var e0 = Endpoint(CutStore[Mem](mem.clone()))
    var tuning = UpstreamTuning(seed=32)
    tuning.single_put_max = 4
    tuning.part_bytes = MIN_PART_BYTES
    var eps = Slab[Endpoint]()
    eps.append(e0.clone())
    var up = Up(eps^, clock.copy(), tuning)
    var n = Int(MIN_PART_BYTES) + 3
    var body = Held(bytes_of(n))
    _ = up.write(Path.parse("big"), Int64(n), WritePrecondition.if_none_match_star(), body)
    assert_true(mem.get(Path.parse("big")) == bytes_of(n))
    assert_equal(e0.calls(STORE_OP_UPLOAD_PART), Int64(2))
    assert_equal(e0.calls(STORE_OP_ABORT_UPLOAD), Int64(0))
    assert_equal(up.pending(), 0)
    assert_equal(_counts(up), "skipped=0 kept=0 dropped=0")


def test_an_abort_of_an_upload_already_gone_is_done() raises:
    """An abort the store answers "not found" (the upload completed after all,
    or was aborted already) needs nothing more: it is not kept. Catches: an
    upload kept for ever because the store no longer knows it."""
    var mem = Mem()
    var clock = ManualClock(start_ns=T0)
    var e0 = Endpoint(CutStore[Mem](mem.clone()))
    var up = _up(clock, e0)
    _failed_upload(up, "big")
    e0.fail_next_with(STORE_OP_ABORT_UPLOAD, StoreError.not_found(String("NoSuchUpload (test)")))
    _ = up.run_pending()
    assert_equal(_counts(up), "skipped=0 kept=0 dropped=0")


def test_a_pass_ends_at_its_deadline() raises:
    """A pass whose aborts take past its deadline (10 s) sends no more: the
    abort after the deadline stays on the list, and the next pass waits.
    Catches: a pass that holds its place for as long as the list is long."""
    var mem = Mem()
    var clock = ManualClock(start_ns=T0)
    var e0 = Endpoint(CutStore[Mem](mem.clone()))
    var up = _up(clock, e0)
    _failed_upload(up, "a")
    _failed_upload(up, "b")
    e0.fail_next(STORE_OP_ABORT_UPLOAD, 2)
    _ = up.run_pending()
    e0.inner().tick(clock, STORE_OP_ABORT_UPLOAD, UInt64(11_000_000_000))
    _answer(up)
    _ = up.run_pending()
    assert_equal(_abort_keys(e0), "aba")
    assert_equal(_counts(up), "skipped=0 kept=1 dropped=0")
    _answer(up)
    assert_equal(up.pending(), 0)


def _upload(n: Int, tries: UInt32) raises -> Upload:
    return Upload(Path.parse(String("k", n)), String("u", n), tries)


def _ids(kept: FailedAborts) -> String:
    var out = String()
    for i in range(len(kept.list)):
        out += kept.list[i].id
    return out^


def test_the_failed_aborts_stay_at_their_bound_and_drop_the_oldest() raises:
    """The list never holds more than its bound: past it, the oldest is
    dropped and counted, the newest kept; a bound below 1 is taken as 1.
    Catches: a list of failed aborts that grows without bound while the
    store fails them."""
    var kept = FailedAborts(3)
    for n in range(5):
        kept.keep(_upload(n, 1))
    assert_equal(_ids(kept), "u2u3u4")
    assert_equal(kept.dropped, UInt64(2))
    var full = FailedAborts(FAILED_ABORTS_KEPT)
    for n in range(FAILED_ABORTS_KEPT + 7):
        full.keep(_upload(n, 1))
    assert_equal(len(full), FAILED_ABORTS_KEPT)
    assert_equal(full.dropped, UInt64(7))
    assert_equal(full.list[0].id, "u7")
    var one = FailedAborts(0)
    one.keep(_upload(0, 1))
    one.keep(_upload(1, 1))
    assert_equal(_ids(one), "u1")
    assert_equal(one.dropped, UInt64(1))


def test_an_upload_tried_every_time_is_left_to_the_lifecycle_rule() raises:
    """An upload tried `ABORT_TRIES` times is dropped and counted, and one
    tried once less is kept. Catches: an upload kept for ever, or dropped a
    try early."""
    var kept = FailedAborts(4)
    kept.keep(_upload(0, ABORT_TRIES - 1))
    kept.keep(_upload(1, ABORT_TRIES))
    assert_equal(_ids(kept), "u0")
    assert_equal(kept.dropped, UInt64(1))


def test_passes_wait_a_growing_capped_jittered_delay_after_a_failure() raises:
    """No wait before the first failure; 1 s, then doubling, at most 60 s, each
    cut by the jitter given; a pass that empties the list starts them again;
    and no pass begins while one runs, before its wait is over, or with
    nothing to abort. Catches: passes that hammer a store that fails, or a
    wait that never ends."""
    var now = T0
    var kept = FailedAborts(8)
    assert_false(kept.begin(now))
    kept.keep(_upload(0, 1))
    assert_true(kept.begin(now))
    assert_false(kept.begin(now))
    kept.end(now, Optional[Upload](_upload(0, 2)), 1000)
    assert_equal(kept.wait_ns, RETRY_FIRST_NS)
    assert_false(kept.begin(now + RETRY_FIRST_NS - 1))
    assert_true(kept.begin(now + RETRY_FIRST_NS))
    kept.end(now, Optional[Upload](_upload(0, 3)), 500)
    assert_equal(kept.wait_ns, 2 * RETRY_FIRST_NS)
    assert_equal(kept.not_before.value(), now + RETRY_FIRST_NS)
    var wait = kept.wait_ns
    for _ in range(10):
        wait = next_wait(wait)
    assert_equal(wait, RETRY_CAP_NS)
    assert_equal(next_wait(0), RETRY_FIRST_NS)
    assert_true(kept.begin(now + RETRY_FIRST_NS))
    kept.list.clear()
    kept.end(now, Optional[Upload](), 1000)
    assert_equal(kept.wait_ns, UInt64(0))
    assert_false(Bool(kept.not_before))


def test_the_jitter_keeps_half_to_all_of_a_wait() raises:
    """The jitter is between half and all of a wait, and it differs from one
    pass to the next. Catches: stores that failed together asking again
    together."""
    var low = UInt64(1000)
    var high = UInt64(0)
    for n in range(256):
        var j = jitter_permille(17, UInt64(n))
        assert_true(j >= 500 and j < 1000)
        low = min(low, j)
        high = max(high, j)
    assert_true(high - low > 250)


def main() raises:
    test_a_failed_upload_gives_its_error_and_hands_its_abort_over()
    test_an_abort_that_fails_is_kept_and_sent_again_when_the_store_answers()
    test_an_abort_that_fails_again_stays_kept_and_the_next_pass_waits()
    test_a_pass_stops_at_its_first_failure_and_drops_an_upload_out_of_tries()
    test_with_every_place_taken_an_abort_goes_to_the_list()
    test_a_write_that_completes_leaves_nothing_to_clean_up()
    test_an_abort_of_an_upload_already_gone_is_done()
    test_a_pass_ends_at_its_deadline()
    test_the_failed_aborts_stay_at_their_bound_and_drop_the_oldest()
    test_an_upload_tried_every_time_is_left_to_the_lifecycle_rule()
    test_passes_wait_a_growing_capped_jittered_delay_after_a_failure()
    test_the_jitter_keeps_half_to_all_of_a_wait()
    print("test_abort_retry: PASS")
