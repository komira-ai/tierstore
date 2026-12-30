# =============================================================================
# test_cut_put.mojo: the look after a single PUT that got no answer, and the
# repair before a create-only PUT (cut_put.mojo, upstream.mojo).
#
# The cases follow the Rust release's crates/objstore-s3/tests/s3_cut_put.rs:
#   a_put_cut_before_its_first_byte_leaves_no_object,
#   a_create_only_put_removes_first_the_short_object_its_store_left_unlooked,
#   a_repair_that_fails_is_made_again_by_the_next_create_only_put,
#   a_create_only_put_leaves_a_short_object_another_put_made,
#   a_plain_put_cut_part_way_removes_the_short_object_it_made,
#   a_put_cut_over_an_object_there_before_leaves_it,
#   a_short_object_of_another_put_is_left,
#   a_look_that_cannot_delete_counts_a_failure,
#   a_cut_put_the_store_kept_nothing_of_counts_nothing,
#   a_put_the_store_answered_is_not_looked_after,
#   every_put_carries_a_token_of_its_own,
#   a_put_names_its_type_so_the_store_keeps_nothing_of_it_cut_short (as the
#     `Content-Type` each single PUT names:
#     every_single_put_names_the_octet_stream_type,
#     a_cut_put_and_the_create_only_put_after_its_repair_name_the_type,
#     a_put_sent_on_to_the_next_endpoint_names_the_type and
#     a_multipart_upload_names_no_type; CutStore records the type a PUT
#     names and does not model the store's sniff of a PUT that names none),
# the cases of crates/objstore-s3/tests/s3_cleanup.rs that are about the look
# (a_put_that_never_reached_the_store_is_not_looked_after; the look's own
# deadline), the unit tests of crates/objstore-s3/src/s3/cut_put.rs
# (only_the_puts_own_object_of_another_length_is_removed,
# the_record_of_cut_puts_is_taken_once_by_key_and_keeps_the_newest,
# each_put_has_a_token_of_its_own) and the bound on the looks of cleanup.rs
# (with_every_place_taken_no_task_is_spawned, its look part). Not ported: the
# digest case (a_put_that_names_its_digests_...: a write of this upstream
# names no digest, as the Rust store's `put_stream` names none; komira's
# objectstore_s3 sends the SHA-256 of the body of every single PutObject
# itself, as `x-amz-checksum-sha256`) and the content-bound write (a later
# step's).
#
# The store under the endpoint is tierstore_upstream's CutStore with
# `keep_cuts`: it keeps a PUT that got no whole body as SeaweedFS does.
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true

from clock import ManualClock
from containers.slab import Slab
from objectstore import (
    FaultStore,
    Path,
    PutOptions,
    STORE_ERR_ALREADY_EXISTS,
    STORE_ERR_NOT_FOUND,
    STORE_OP_CREATE_UPLOAD,
    STORE_OP_DELETE_IF_MATCH,
    STORE_OP_HEAD,
    STORE_OP_PUT,
    SharedInMemoryConditionalStore,
    StoreError,
    UserMetadata,
    WritePrecondition,
)
from tierstore_upstream import (
    CLEANUPS_AT_ONCE,
    CUTS_KEPT,
    CUT_PUT_LOOK_AFTER_NS,
    Cut,
    CutRecord,
    CutStore,
    Failing,
    Held,
    LOOK_ABSENT,
    LOOK_FAILED,
    LOOK_LEFT,
    LOOK_NOTHING,
    LOOK_REMOVED,
    Seen,
    TOKEN_META,
    Upstream,
    UpstreamTuning,
    bytes_of,
    judge,
    write_token,
)

comptime Mem = SharedInMemoryConditionalStore
comptime Endpoint = FaultStore[CutStore[Mem]]
comptime Up = Upstream[Endpoint, ManualClock]
comptime T0 = UInt64(1_000_000_000_000)
comptime SEED = UInt64(21)


def _up(clock: ManualClock, e0: Endpoint, seed: UInt64 = SEED) raises -> Up:
    var eps = Slab[Endpoint]()
    eps.append(e0.clone())
    return Up(eps^, clock.copy(), UpstreamTuning(seed=seed))


def _keeping(mem: Mem) -> Endpoint:
    """An endpoint whose store keeps cut PUTs."""
    var e = Endpoint(CutStore[Mem](mem.clone()))
    e.inner().keep_cuts(True)
    return e^


def _create() -> WritePrecondition:
    return WritePrecondition.if_none_match_star()


def _cut_write(mut up: Up, key: String, declared: Int, sent: Int, precond: WritePrecondition) raises:
    """A write of `declared` bytes whose body gives `sent` and then fails; it
    must raise the body's error."""
    var body = Failing(bytes_of(sent, 1))
    var message = String()
    try:
        _ = up.write(Path.parse(key), Int64(declared), precond, body)
    except e:
        message = String(e)
    assert_equal(message, "the client went away")


def _whole_write(mut up: Up, key: String, n: Int, precond: WritePrecondition) raises:
    var body = Held(bytes_of(n))
    _ = up.write(Path.parse(key), Int64(n), precond, body)


def _write_kind(mut up: Up, key: String, n: Int, precond: WritePrecondition) raises -> UInt8:
    try:
        _whole_write(up, key, n, precond)
    except e:
        return StoreError.kind_of(String(e))
    return UInt8(0)


def _size(mem: Mem, key: String) raises -> Int64:
    """The size of the object `key`, or -1 for none (read through a CutStore,
    which raises the miss as NOT_FOUND)."""
    try:
        return CutStore[Mem](mem.clone()).head(Path.parse(key)).size
    except e:
        assert_equal(StoreError.kind_of(String(e)), STORE_ERR_NOT_FOUND)
        return Int64(-1)


def _look_now(mut up: Up, mut clock: ManualClock) -> Int:
    clock.advance_ns(CUT_PUT_LOOK_AFTER_NS)
    return up.run_pending()


def _counts(up: Up) -> String:
    var c = up.cut_puts()
    return String("removed=", c.removed, " left=", c.left, " failed=", c.failed)


def test_a_put_cut_before_its_first_byte_leaves_no_object() raises:
    """A create-only PUT whose body fails before its first byte, on a store that
    keeps it as an object of 0 bytes, leaves no object under the key once the
    look has run, the look counts one removal, and a whole create-only PUT of
    the key then makes the object. The look waits its time and runs in
    `run_pending`, not in the write. Catches: a failed put that leaves the
    0-byte object a create-only writer is refused by for ever."""
    var mem = Mem()
    var clock = ManualClock(start_ns=T0)
    var e0 = _keeping(mem)
    var up = _up(clock, e0)
    _cut_write(up, "k", 10, 0, _create())
    assert_equal(_size(mem, "k"), Int64(0))
    assert_equal(up.pending(), 1)
    assert_equal(up.run_pending(), 0)
    assert_equal(_size(mem, "k"), Int64(0))
    clock.advance_ns(CUT_PUT_LOOK_AFTER_NS - 1)
    assert_equal(up.run_pending(), 0)
    clock.advance_ns(1)
    assert_equal(up.run_pending(), 1)
    assert_equal(_size(mem, "k"), Int64(-1))
    assert_equal(_counts(up), "removed=1 left=0 failed=0")
    _whole_write(up, "k", 10, _create())
    assert_equal(mem.get(Path.parse("k")), bytes_of(10))


def test_a_stalled_put_is_looked_after_too() raises:
    """A PUT that stalled after the store read part of it (the store keeps
    those bytes) is looked after as a cut body is: the short object is
    removed. Catches: a look made only after a body error."""
    var mem = Mem()
    var clock = ManualClock(start_ns=T0)
    var e0 = _keeping(mem)
    var up = _up(clock, e0)
    e0.inner().cut_next_put(4, StoreError.stalled(String("no answer (test)")))
    var body = Held(bytes_of(10))
    var failed = False
    try:
        _ = up.write(Path.parse("k"), 10, WritePrecondition.none(), body)
    except:
        failed = True
    assert_true(failed)
    assert_equal(_size(mem, "k"), Int64(4))
    assert_equal(_look_now(up, clock), 1)
    assert_equal(_size(mem, "k"), Int64(-1))
    assert_equal(_counts(up), "removed=1 left=0 failed=0")


def test_a_create_only_put_removes_first_the_short_object_its_store_left_unlooked() raises:
    """A cut PUT whose look failed (its HEAD failed) left a 0-byte object; the
    next create-only PUT of the key deletes that object first, counts it
    removed, and makes the whole object; the record is used once, so a
    create-only PUT after that sends no HEAD and is refused, as the key holds
    an object. Catches: a short object the look missed, which refuses every
    create-only PUT of its key."""
    var mem = Mem()
    var clock = ManualClock(start_ns=T0)
    var e0 = _keeping(mem)
    var up = _up(clock, e0)
    _cut_write(up, "k", 10, 0, _create())
    e0.fail_next(STORE_OP_HEAD, 1)
    assert_equal(_look_now(up, clock), 1)
    assert_equal(_counts(up), "removed=0 left=0 failed=1")
    assert_equal(_size(mem, "k"), Int64(0))
    var heads = e0.calls(STORE_OP_HEAD)
    _whole_write(up, "k", 10, _create())
    assert_equal(e0.calls(STORE_OP_HEAD), heads + 1)
    assert_equal(_counts(up), "removed=1 left=0 failed=1")
    assert_equal(mem.get(Path.parse("k")), bytes_of(10))
    assert_equal(_write_kind(up, "k", 10, _create()), STORE_ERR_ALREADY_EXISTS)
    assert_equal(e0.calls(STORE_OP_HEAD), heads + 1)


def test_a_repair_that_fails_is_made_again_by_the_next_create_only_put() raises:
    """A repair before a create-only PUT that cannot be made keeps the record
    for the next one: the repair's HEAD failed, then its DELETE failed, each
    leave the short object, count a failure, and let the PUT go to the store,
    which refuses it as the key holds an object; the create-only PUT after
    them removes the object and makes the whole one. Catches: a record
    dropped by a repair that failed, so the short object is never removed."""
    var mem = Mem()
    var clock = ManualClock(start_ns=T0)
    var e0 = _keeping(mem)
    var up = _up(clock, e0)
    _cut_write(up, "k", 10, 0, _create())
    e0.fail_next(STORE_OP_HEAD, 1)
    _ = _look_now(up, clock)
    e0.fail_next(STORE_OP_HEAD, 1)
    assert_equal(_write_kind(up, "k", 10, _create()), STORE_ERR_ALREADY_EXISTS)
    assert_equal(_counts(up), "removed=0 left=0 failed=2")
    e0.fail_next(STORE_OP_DELETE_IF_MATCH, 1)
    assert_equal(_write_kind(up, "k", 10, _create()), STORE_ERR_ALREADY_EXISTS)
    assert_equal(_counts(up), "removed=0 left=0 failed=3")
    assert_equal(_size(mem, "k"), Int64(0))
    _whole_write(up, "k", 10, _create())
    assert_equal(_counts(up), "removed=1 left=0 failed=3")
    assert_equal(mem.get(Path.parse("k")), bytes_of(10))


def test_a_create_only_put_leaves_a_short_object_another_put_made() raises:
    """Another upstream's cut PUT left 0 bytes; this upstream's create-only PUT
    cut over it (refused by the store, its look failed) has a record of the
    key, and its whole create-only PUT then looks, finds another PUT's token,
    deletes nothing, and is refused as the key holds an object. Catches: a
    repair that deletes any object of the wrong length, another writer's
    included."""
    var mem = Mem()
    var clock = ManualClock(start_ns=T0)
    var other_end = _keeping(mem)
    var other = _up(clock, other_end, seed=99)
    _cut_write(other, "k", 10, 0, _create())
    var e0 = _keeping(mem)
    var up = _up(clock, e0)
    _cut_write(up, "k", 10, 0, _create())
    e0.fail_next(STORE_OP_HEAD, 1)
    _ = _look_now(up, clock)
    assert_equal(_write_kind(up, "k", 10, _create()), STORE_ERR_ALREADY_EXISTS)
    assert_equal(e0.calls(STORE_OP_DELETE_IF_MATCH), Int64(0))
    assert_equal(_size(mem, "k"), Int64(0))
    assert_equal(_counts(up), "removed=0 left=0 failed=1")


def test_a_plain_put_cut_part_way_removes_the_short_object_it_made() raises:
    """A plain PUT cut after some bytes, which the store keeps short over the
    object the key held, is removed: the object left is the PUT's own.
    Catches: a look that leaves a short object because the key held one
    before."""
    var mem = Mem()
    _ = mem.put(Path.parse("k"), bytes_of(10))
    var clock = ManualClock(start_ns=T0)
    var e0 = _keeping(mem)
    var up = _up(clock, e0)
    _cut_write(up, "k", 10, 4, WritePrecondition.none())
    assert_equal(_size(mem, "k"), Int64(4))
    assert_equal(_look_now(up, clock), 1)
    assert_equal(_size(mem, "k"), Int64(-1))
    assert_equal(_counts(up), "removed=1 left=0 failed=0")


def test_a_put_cut_over_an_object_there_before_leaves_it() raises:
    """A create-only PUT cut short over a key that already held an object of
    another length (the store refuses the PUT, and the client never hears it)
    leaves that object as it was, and counts it as left; one over an object of
    the length declared counts nothing. Catches: a look that deletes any
    object of the wrong length, the one there before the put included."""
    var mem = Mem()
    _ = mem.put(Path.parse("short"), bytes_of(6))
    _ = mem.put(Path.parse("same"), bytes_of(10))
    var clock = ManualClock(start_ns=T0)
    var e0 = _keeping(mem)
    var up = _up(clock, e0)
    _cut_write(up, "short", 10, 3, _create())
    _cut_write(up, "same", 10, 3, _create())
    assert_equal(_look_now(up, clock), 2)
    assert_equal(_size(mem, "short"), Int64(6))
    assert_equal(_size(mem, "same"), Int64(10))
    assert_equal(_counts(up), "removed=0 left=1 failed=0")


def test_a_short_object_of_another_put_is_left() raises:
    """A 0-byte object that carries no token of this upstream's PUT (as a
    release before the look writes) is left as it is by a create-only PUT cut
    short over it, and counted as left. Catches: a look that trusts the length
    alone."""
    var mem = Mem()
    _ = mem.put(Path.parse("k"), List[UInt8]())
    var clock = ManualClock(start_ns=T0)
    var e0 = _keeping(mem)
    var up = _up(clock, e0)
    _cut_write(up, "k", 10, 0, _create())
    assert_equal(_look_now(up, clock), 1)
    assert_equal(_size(mem, "k"), Int64(0))
    assert_equal(_counts(up), "removed=0 left=1 failed=0")


def test_a_look_that_cannot_delete_counts_a_failure() raises:
    """A look whose DELETE fails leaves the object and counts a failure; a cut
    PUT the store kept nothing of counts nothing. Catches: a failed delete
    counted as a removal."""
    var mem = Mem()
    var clock = ManualClock(start_ns=T0)
    var e0 = _keeping(mem)
    var up = _up(clock, e0)
    _cut_write(up, "k", 10, 0, _create())
    e0.fail_next(STORE_OP_DELETE_IF_MATCH, 1)
    assert_equal(_look_now(up, clock), 1)
    assert_equal(_size(mem, "k"), Int64(0))
    assert_equal(_counts(up), "removed=0 left=0 failed=1")


def test_a_delete_that_finds_the_object_gone_or_replaced_is_not_a_failure() raises:
    """A look whose DELETE finds the object written over since the HEAD (a
    precondition answer) or gone (not found) counts nothing, neither a removal
    nor a failure, and drops the record: the short object is not there any
    more. Catches: a replaced object counted as removed, or a record kept for
    a key that was settled."""
    var mem = Mem()
    var clock = ManualClock(start_ns=T0)
    var e0 = _keeping(mem)
    var up = _up(clock, e0)
    _cut_write(up, "k", 10, 0, _create())
    _cut_write(up, "j", 10, 0, _create())
    e0.fail_next_on(STORE_OP_DELETE_IF_MATCH, "k", StoreError.precondition(String("replaced (test)")))
    e0.fail_next_on(STORE_OP_DELETE_IF_MATCH, "j", StoreError.not_found(String("gone (test)")))
    assert_equal(_look_now(up, clock), 2)
    assert_equal(_counts(up), "removed=0 left=0 failed=0")
    var heads = e0.calls(STORE_OP_HEAD)
    assert_equal(_write_kind(up, "k", 10, _create()), STORE_ERR_ALREADY_EXISTS)
    assert_equal(e0.calls(STORE_OP_HEAD), heads)


def test_a_cut_put_the_store_kept_nothing_of_counts_nothing() raises:
    """A PUT cut short on a store that takes a request only whole is looked
    after once and counts nothing: the HEAD finds no object. The record stays,
    so the next create-only PUT looks once more. Catches: a look that counts
    an absent object, or forgets a PUT the store may still make an object
    of."""
    var mem = Mem()
    var clock = ManualClock(start_ns=T0)
    var e0 = Endpoint(CutStore[Mem](mem.clone()))
    var up = _up(clock, e0)
    _cut_write(up, "k", 10, 2, _create())
    assert_equal(_look_now(up, clock), 1)
    assert_equal(e0.calls(STORE_OP_HEAD), Int64(1))
    assert_equal(_size(mem, "k"), Int64(-1))
    assert_equal(_counts(up), "removed=0 left=0 failed=0")
    _whole_write(up, "k", 10, _create())
    assert_equal(e0.calls(STORE_OP_HEAD), Int64(2))
    assert_equal(_counts(up), "removed=0 left=0 failed=0")


def test_a_put_the_store_answered_is_not_looked_after() raises:
    """A PUT the store answered (a create-only PUT refused because the key holds
    an object) is not looked after: nothing is queued and no HEAD follows.
    Catches: a look after every failed PUT, whatever the store said."""
    var mem = Mem()
    _ = mem.put(Path.parse("k"), bytes_of(3))
    var clock = ManualClock(start_ns=T0)
    var e0 = _keeping(mem)
    var up = _up(clock, e0)
    assert_equal(_write_kind(up, "k", 10, _create()), STORE_ERR_ALREADY_EXISTS)
    assert_equal(up.pending(), 0)
    assert_equal(_look_now(up, clock), 0)
    assert_equal(e0.calls(STORE_OP_HEAD), Int64(0))


def test_a_put_that_never_reached_the_store_is_not_looked_after() raises:
    """A PUT that never reached a store (every connect refused, three sends to
    the one endpoint) is not looked after: nothing is queued or counted.
    Catches: a look sent after a request the store never saw, which can find
    nothing of it and only costs a request to a store that is down."""
    var mem = Mem()
    var clock = ManualClock(start_ns=T0)
    var e0 = _keeping(mem)
    var up = _up(clock, e0)
    for _ in range(3):
        e0.fail_next_with(STORE_OP_PUT, StoreError.not_sent(String("connect refused (test)")))
    var failed = False
    try:
        _whole_write(up, "k", 10, _create())
    except:
        failed = True
    assert_true(failed)
    assert_equal(e0.calls(STORE_OP_PUT), Int64(3))
    assert_equal(up.pending(), 0)
    assert_equal(_counts(up), "removed=0 left=0 failed=0")


def test_every_put_carries_a_token_of_its_own() raises:
    """Every single PUT names itself with a token of 32 hex digits, which the
    object keeps as its user metadata `write-token`, and two PUTs carry
    different ones: the tokens `write_token` gives for the upstream's seed, in
    order. Catches: a look that cannot tell its own object from another's."""
    var mem = Mem()
    var clock = ManualClock(start_ns=T0)
    var e0 = Endpoint(CutStore[Mem](mem.clone()))
    var up = _up(clock, e0)
    _whole_write(up, "a", 3, WritePrecondition.none())
    _whole_write(up, "b", 3, WritePrecondition.none())
    var ta = mem.head(Path.parse("a")).user_metadata.get(TOKEN_META).value()
    var tb = mem.head(Path.parse("b")).user_metadata.get(TOKEN_META).value()
    assert_equal(ta, write_token(SEED, 0))
    assert_equal(tb, write_token(SEED, 1))
    assert_true(ta != tb)
    assert_true(_is_hex32(ta) and _is_hex32(tb))


comptime OCTETS = "[application/octet-stream]"
"""One write that named `Content-Type: application/octet-stream`, as `_types`
writes it."""


def _types(e: Endpoint, op: UInt8) -> String:
    """The `Content-Type` each write of kind `op` that reached the store under
    `e` named, in order, each in brackets: "[]" for one that named none, ""
    for no write."""
    var named = e.inner().content_types(op)
    var out = String()
    for i in range(len(named)):
        out += String("[", named[i], "]")
    return out^


def test_every_single_put_names_the_octet_stream_type() raises:
    """A plain single PUT and a create-only one each name `Content-Type:
    application/octet-stream`, as the Rust store's PUT does, and so does a
    write of exactly `single_put_max` bytes. Catches: a PUT without a type,
    whose body cut before its first byte SeaweedFS keeps as an object of 0
    bytes."""
    var mem = Mem()
    var clock = ManualClock(start_ns=T0)
    var e0 = Endpoint(CutStore[Mem](mem.clone()))
    var tuning = UpstreamTuning(seed=SEED)
    tuning.single_put_max = 6
    var eps = Slab[Endpoint]()
    eps.append(e0.clone())
    var up = Up(eps^, clock.copy(), tuning)
    _whole_write(up, "plain", 3, WritePrecondition.none())
    _whole_write(up, "new", 3, _create())
    _whole_write(up, "edge", 6, _create())
    assert_equal(_types(e0, STORE_OP_PUT), String(OCTETS) * 3)
    assert_equal(mem.get(Path.parse("edge")), bytes_of(6))


def test_a_cut_put_and_the_create_only_put_after_its_repair_name_the_type() raises:
    """A create-only PUT whose body failed named the type, and so does the
    create-only PUT of its key sent after the repair (the HEAD and the DELETE
    of the 0-byte object the look missed). Catches: the type set on one path
    of the single PUT and not the other."""
    var mem = Mem()
    var clock = ManualClock(start_ns=T0)
    var e0 = _keeping(mem)
    var up = _up(clock, e0)
    _cut_write(up, "k", 10, 0, _create())
    e0.fail_next(STORE_OP_HEAD, 1)
    assert_equal(_look_now(up, clock), 1)
    assert_equal(_types(e0, STORE_OP_PUT), String(OCTETS))
    _whole_write(up, "k", 10, _create())
    assert_equal(_counts(up), "removed=1 left=0 failed=1")
    assert_equal(_types(e0, STORE_OP_PUT), String(OCTETS) * 2)
    assert_equal(mem.get(Path.parse("k")), bytes_of(10))


def test_a_put_sent_on_to_the_next_endpoint_names_the_type() raises:
    """A PUT whose first send never reached a store is sent to the next
    endpoint with the type. Catches: options rebuilt for a send again without
    the type."""
    var mem = Mem()
    var clock = ManualClock(start_ns=T0)
    var e0 = Endpoint(CutStore[Mem](mem.clone()))
    var e1 = Endpoint(CutStore[Mem](mem.clone()))
    var eps = Slab[Endpoint]()
    eps.append(e0.clone())
    eps.append(e1.clone())
    var up = Up(eps^, clock.copy(), UpstreamTuning(seed=SEED))
    e0.fail_next_with(STORE_OP_PUT, StoreError.not_sent(String("connect refused (test)")))
    _whole_write(up, "k", 4, _create())
    assert_equal(_types(e0, STORE_OP_PUT), "")
    assert_equal(_types(e1, STORE_OP_PUT), String(OCTETS))


def test_a_multipart_upload_names_no_type() raises:
    """A write one byte past `single_put_max` is a multipart upload, whose
    CreateMultipartUpload names no type, as the Rust store's does: no single
    PUT is sent. Catches: the bound between the two writes moved."""
    var mem = Mem()
    var clock = ManualClock(start_ns=T0)
    var e0 = Endpoint(CutStore[Mem](mem.clone()))
    var tuning = UpstreamTuning(seed=SEED)
    tuning.single_put_max = 6
    var eps = Slab[Endpoint]()
    eps.append(e0.clone())
    var up = Up(eps^, clock.copy(), tuning)
    _whole_write(up, "big", 7, _create())
    assert_equal(_types(e0, STORE_OP_CREATE_UPLOAD), "[]")
    assert_equal(_types(e0, STORE_OP_PUT), "")
    assert_equal(mem.get(Path.parse("big")), bytes_of(7))


def test_a_look_past_its_deadline_deletes_nothing() raises:
    """A look whose HEAD took past the look's deadline (10 s) does not send its
    DELETE: the object stays, and the look counts a failure. Catches: a look
    that holds a place past its deadline."""
    var mem = Mem()
    var clock = ManualClock(start_ns=T0)
    var e0 = _keeping(mem)
    var up = _up(clock, e0)
    _cut_write(up, "k", 10, 0, _create())
    e0.inner().tick(clock, STORE_OP_HEAD, UInt64(11_000_000_000))
    assert_equal(_look_now(up, clock), 1)
    assert_equal(e0.calls(STORE_OP_DELETE_IF_MATCH), Int64(0))
    assert_equal(_size(mem, "k"), Int64(0))
    assert_equal(_counts(up), "removed=0 left=0 failed=1")


def test_with_every_place_taken_a_look_is_not_made_and_is_counted() raises:
    """With every place of the work after failed writes taken, the look after
    one more cut PUT is not made and is counted skipped; nothing past the
    places is queued. Catches: a task for each failed write, however many
    fail."""
    var mem = Mem()
    var clock = ManualClock(start_ns=T0)
    var e0 = _keeping(mem)
    var up = _up(clock, e0)
    for i in range(CLEANUPS_AT_ONCE + 1):
        _cut_write(up, String("k", i), 10, 0, _create())
    assert_equal(up.pending(), CLEANUPS_AT_ONCE)
    assert_equal(up.cleanups().looks_skipped, UInt64(1))
    assert_equal(_look_now(up, clock), CLEANUPS_AT_ONCE)
    assert_equal(_counts(up), String("removed=", CLEANUPS_AT_ONCE, " left=0 failed=0"))
    assert_equal(_size(mem, String("k", CLEANUPS_AT_ONCE)), Int64(0))


def _is_hex32(token: String) -> Bool:
    """Whether `token` is 32 lower-case hex digits."""
    var bytes = token.as_bytes()
    if len(bytes) != 32:
        return False
    for i in range(len(bytes)):
        var c = bytes[i]
        if not ((c >= UInt8(ord("0")) and c <= UInt8(ord("9"))) or (c >= UInt8(ord("a")) and c <= UInt8(ord("f")))):
            return False
    return True


def _seen(size: Int, etag: Optional[String], token: Optional[String]) -> Optional[Seen]:
    """What a HEAD saw: an object of `size` bytes (-1: the answer gave no
    length)."""
    var length = Optional[Int64]()
    if size >= 0:
        length = Optional[Int64](Int64(size))
    return Optional[Seen](Seen(length, etag, token))


def test_only_the_puts_own_object_of_another_length_is_removed() raises:
    """Every judgement: nothing for no object and for one of the declared
    length (the PUT's own or not); the PUT's own object of another length is
    removed on its tag, or is a failure without one; any other object of
    another length, or of no stated length, is left. Catches: a judgement
    that removes another writer's object or misses the PUT's own."""
    var ours = String("aa")
    var tag = Optional[String](String('"t"'))
    var none = Optional[String]()
    assert_equal(judge(None, 10, ours).outcome, LOOK_ABSENT)
    assert_equal(judge(_seen(10, tag, Optional[String](ours)), 10, ours).outcome, LOOK_NOTHING)
    assert_equal(judge(_seen(10, tag, none), 10, ours).outcome, LOOK_NOTHING)
    var short = judge(_seen(0, tag, Optional[String](ours)), 10, ours)
    assert_equal(short.outcome, LOOK_REMOVED)
    assert_equal(short.remove.value(), '"t"')
    assert_equal(judge(_seen(0, none, Optional[String](ours)), 10, ours).outcome, LOOK_FAILED)
    assert_equal(judge(_seen(0, tag, none), 10, ours).outcome, LOOK_LEFT)
    assert_equal(judge(_seen(4, tag, Optional[String](String("bb"))), 10, ours).outcome, LOOK_LEFT)
    assert_equal(judge(_seen(-1, tag, none), 10, ours).outcome, LOOK_LEFT)
    assert_false(Bool(judge(_seen(0, tag, none), 10, ours).remove))


def _cut(key: String, token: String) raises -> Cut:
    return Cut(Path.parse(key), Int64(10), token)


def _tokens(cuts: List[Cut]) -> String:
    var out = String()
    for i in range(len(cuts)):
        out += cuts[i].token
    return out^


def test_the_record_of_cut_puts_is_taken_once_by_key_and_keeps_the_newest() raises:
    """The records of a key are taken together and once, the other keys' stay,
    a forgotten record is not taken, a restored record is taken again, and
    past `CUTS_KEPT` the oldest record is the one dropped. Catches: a record
    used twice, one lost for another key, or one that grows without bound."""
    var record = CutRecord()
    record.remember(_cut("a", "1"))
    record.remember(_cut("b", "2"))
    record.remember(_cut("a", "3"))
    record.remember(_cut("c", "4"))
    record.forget(_cut("c", "4"))
    var a = record.take(Path.parse("a"))
    assert_equal(_tokens(a), "13")
    assert_equal(len(record.take(Path.parse("a"))), 0)
    assert_equal(len(record.take(Path.parse("c"))), 0)
    record.restore(a^)
    assert_equal(_tokens(record.take(Path.parse("a"))), "13")
    assert_equal(_tokens(record.take(Path.parse("b"))), "2")
    assert_true(_cut("a", "1") != _cut("a", "2"))

    for n in range(CUTS_KEPT + 1):
        record.remember(_cut(String("k", n), "t"))
    assert_equal(len(record), CUTS_KEPT)
    assert_equal(len(record.take(Path.parse("k0"))), 0)
    assert_equal(len(record.take(Path.parse(String("k", CUTS_KEPT)))), 1)
    assert_equal(len(record), CUTS_KEPT - 1)


def test_tokens_are_32_hex_digits_and_never_repeat() raises:
    """Tokens are 32 lower-case hex digits; the tokens of one seed never
    repeat, and two seeds give different tokens. Catches: two PUTs that carry
    one token, so a look deletes an object another PUT made whole."""
    var seen = List[String]()
    for n in range(64):
        var token = write_token(7, UInt64(n))
        assert_true(_is_hex32(token))
        for i in range(len(seen)):
            assert_true(seen[i] != token)
        seen.append(token)
    assert_true(write_token(7, 0) != write_token(8, 0))
    assert_equal(write_token(0, 0), "e220a8397b1dcdaf910a2dec89025cc1")


def main() raises:
    test_a_put_cut_before_its_first_byte_leaves_no_object()
    test_a_stalled_put_is_looked_after_too()
    test_a_create_only_put_removes_first_the_short_object_its_store_left_unlooked()
    test_a_repair_that_fails_is_made_again_by_the_next_create_only_put()
    test_a_create_only_put_leaves_a_short_object_another_put_made()
    test_a_plain_put_cut_part_way_removes_the_short_object_it_made()
    test_a_put_cut_over_an_object_there_before_leaves_it()
    test_a_short_object_of_another_put_is_left()
    test_a_look_that_cannot_delete_counts_a_failure()
    test_a_delete_that_finds_the_object_gone_or_replaced_is_not_a_failure()
    test_a_cut_put_the_store_kept_nothing_of_counts_nothing()
    test_a_put_the_store_answered_is_not_looked_after()
    test_a_put_that_never_reached_the_store_is_not_looked_after()
    test_every_put_carries_a_token_of_its_own()
    test_every_single_put_names_the_octet_stream_type()
    test_a_cut_put_and_the_create_only_put_after_its_repair_name_the_type()
    test_a_put_sent_on_to_the_next_endpoint_names_the_type()
    test_a_multipart_upload_names_no_type()
    test_a_look_past_its_deadline_deletes_nothing()
    test_with_every_place_taken_a_look_is_not_made_and_is_counted()
    test_only_the_puts_own_object_of_another_length_is_removed()
    test_the_record_of_cut_puts_is_taken_once_by_key_and_keeps_the_newest()
    test_tokens_are_32_hex_digits_and_never_repeat()
    print("test_cut_put: PASS")
