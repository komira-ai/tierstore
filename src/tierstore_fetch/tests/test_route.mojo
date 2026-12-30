# =============================================================================
# test_route.mojo: which source of a location serves a part (route.mojo): the
# first choice, where a retry goes (the alternative) and when a demand part
# may be hedged, and what `DeviceBook` remembers of the devices.
#
# The cases are the Rust release's crates/tierstore-fetch/tests/route.rs, one
# for one, with the same expected values. No Rust test is left out. The Rust
# `Routing` view is three functions here (`first_choice`, `alternative`,
# `hedge_target`), and an index that is none reads as -1 in the asserts.
# =============================================================================

from std.testing import assert_equal, assert_true

from tierstore_fetch import (
    ByteRange,
    DRIVE_DOWN,
    DRIVE_DRAIN,
    DRIVE_FAILED,
    DRIVE_INDEXING,
    DRIVE_OUT,
    DRIVE_STALLED,
    DRIVE_SUSPECT,
    DRIVE_UP,
    DeviceBook,
    DeviceInfo,
    DeviceRef,
    DriveSignals,
    Location,
    Source,
    alternative,
    first_choice,
    hedge_target,
)
from tierstore_fetch.testing import MIB, cold, degraded, drive, generation, hot, hot_clean, hot_dev, location

comptime LEN = UInt64(64) * MIB
comptime DEGRADED_MAX = UInt64(4) * MIB


def _s1(var a: Source) raises -> List[Source]:
    var out = List[Source]()
    out.append(a^)
    return out^


def _s2(var a: Source, var b: Source) raises -> List[Source]:
    var out = _s1(a^)
    out.append(b^)
    return out^


def _s3(var a: Source, var b: Source, var c: Source) raises -> List[Source]:
    var out = _s2(a^, b^)
    out.append(c^)
    return out^


def _s4(var a: Source, var b: Source, var c: Source, var d: Source) raises -> List[Source]:
    var out = _s3(a^, b^, c^)
    out.append(d^)
    return out^


def _loc(var sources: List[Source]) raises -> Location:
    return location(generation(1), LEN, sources^)


def _none(i: Optional[Int]) raises -> Int:
    return i.value() if i else -1


def _first(l: Location, excluded: List[Int], book: DeviceBook, now: UInt64, offset: UInt64) raises -> Int:
    return _none(first_choice(l, excluded, book, now, offset))


def _alternative(l: Location, excluded: List[Int], book: DeviceBook, offset: UInt64, failed: DeviceRef) raises -> Int:
    return _none(alternative(l, excluded, book, 0, offset, failed))


def _hedge(l: Location, excluded: List[Int], book: DeviceBook, now: UInt64, len: UInt64, current: Int) raises -> Int:
    return _none(hedge_target(l, excluded, book, now, 0, len, l.sources[current].copy(), DEGRADED_MAX))


def _cold_with_degraded() raises -> Location:
    var shards: List[DeviceRef] = [drive(2, 1), drive(3, 1)]
    return _loc(_s2(cold(1, 1, 0, LEN), degraded(5, shards, 0, LEN)))


def _idle_sources() raises -> DeviceBook:
    var book = DeviceBook()
    book.signals(drive(2, 1), DriveSignals.drive_queue_of(0))
    book.signals(drive(3, 1), DriveSignals.drive_queue_of(0))
    return book^


def _opt(v: Optional[UInt32]) raises -> String:
    return String(v.value()) if v else String("-")


def _info(i: DeviceInfo) raises -> String:
    var state = String(i.state.value()) if i.state else String("-")
    return "wait " + _opt(i.queue_wait_ms) + " queue " + _opt(i.drive_queue) + " state " + state + " busy " + String(i.busy_until)


def test_a_copy_on_a_device_in_a_non_serving_state_loses_to_a_healthy_copy() raises:
    """A copy on a stalled, failed, down, suspect, out or indexing device loses
    to a healthy copy even when it is first in the location. Catches: an
    unhealthy copy chosen over a healthy one."""
    var l = _loc(_s2(hot(1, LEN), hot(2, LEN)))
    var states: List[UInt8] = [DRIVE_STALLED, DRIVE_FAILED, DRIVE_DOWN, DRIVE_SUSPECT, DRIVE_OUT, DRIVE_INDEXING]
    var chosen = List[Int]()
    for i in range(len(states)):
        var book = DeviceBook()
        book.signals(hot_dev(1), DriveSignals.state(states[i]))
        chosen.append(_first(l, List[Int](), book, 0, 0))
    assert_equal(chosen, [1, 1, 1, 1, 1, 1])


def test_up_and_drain_and_unknown_devices_are_healthy() raises:
    """A device that is up or drain, or one nothing is known of, keeps its
    place: the first copy of the location is chosen. Catches: a state (up,
    drain, unknown) treated as unhealthy."""
    var l = _loc(_s2(hot(1, LEN), hot(2, LEN)))
    var states: List[UInt8] = [DRIVE_UP, DRIVE_DRAIN]
    var chosen = List[Int]()
    for i in range(len(states)):
        var book = DeviceBook()
        book.signals(hot_dev(1), DriveSignals.state(states[i]))
        chosen.append(_first(l, List[Int](), book, 0, 0))
    chosen.append(_first(l, List[Int](), DeviceBook(), 0, 0))
    assert_equal(chosen, [0, 0, 0])


def test_a_device_that_answered_503_is_skipped_until_its_busy_deadline() raises:
    """A device that answered 503 is unhealthy until its busy deadline; at the
    deadline it is healthy again. Catches: a decrease state treated as
    healthy, or one that lasts past its deadline."""
    var l = _loc(_s2(hot(1, LEN), hot(2, LEN)))
    var book = DeviceBook()
    book.busy(hot_dev(1), 100)
    var chosen: List[Int] = [
        _first(l, List[Int](), book, 0, 0),
        _first(l, List[Int](), book, 99, 0),
        _first(l, List[Int](), book, 100, 0),
    ]
    assert_equal(chosen, [1, 1, 0])


def test_health_outranks_the_tier() raises:
    """Health outranks the tier: a promoted copy on a stalled device loses to a
    healthy cold copy. Catches: tiers ranked above health."""
    var l = _loc(_s2(hot_clean(1, LEN), cold(2, 1, 0, LEN)))
    var book = DeviceBook()
    book.signals(hot_dev(1), DriveSignals.state(DRIVE_STALLED))
    assert_equal(_first(l, List[Int](), book, 0, 0), 1)


def test_the_tiers_are_promoted_then_hot_then_cold_then_degraded() raises:
    """Among healthy copies the promoted copy comes before hot, hot before
    cold, cold before degraded; each excluded in turn leaves the next.
    Catches: tiers out of order (promoted copy, hot, cold, degraded)."""
    var shards: List[DeviceRef] = [drive(1, 1), drive(2, 1)]
    var l = _loc(_s4(degraded(5, shards, 0, LEN), cold(2, 1, 0, LEN), hot(3, LEN), hot_clean(4, LEN)))
    var book = DeviceBook()
    var chosen: List[Int] = [
        _first(l, List[Int](), book, 0, 0),
        _first(l, [3], book, 0, 0),
        _first(l, [3, 2], book, 0, 0),
        _first(l, [3, 2, 1], book, 0, 0),
        _first(l, [3, 2, 1, 0], book, 0, 0),
    ]
    assert_equal(chosen, [3, 2, 1, 0, -1])


def test_a_cold_shard_on_a_stalled_drive_goes_to_the_degraded_source() raises:
    """A cold shard on a stalled drive goes to the degraded source (the
    reconstructor). Catches: a stalled cold drive still chosen over a
    degraded read."""
    var shards: List[DeviceRef] = [drive(2, 1), drive(3, 1)]
    var l = _loc(_s2(cold(1, 1, 0, LEN), degraded(5, shards, 0, LEN)))
    var book = DeviceBook()
    book.signals(drive(1, 1), DriveSignals.state(DRIVE_STALLED))
    assert_equal(_first(l, List[Int](), book, 0, 0), 1)


def test_among_equals_the_lowest_queue_wait_wins_then_the_location_order() raises:
    """Among equals the lowest advertised queue wait wins, a device that
    advertised none counts as idle, and equal waits fall back to the
    location's order. Catches: the queue wait or the location order ignored
    among equals."""
    var l = _loc(_s3(hot(1, LEN), hot(2, LEN), hot(3, LEN)))
    var book = DeviceBook()
    book.signals(hot_dev(1), DriveSignals.queue_wait(30))
    book.signals(hot_dev(2), DriveSignals.queue_wait(10))
    book.signals(hot_dev(3), DriveSignals.queue_wait(10))
    var unknown = DeviceBook()
    unknown.signals(hot_dev(1), DriveSignals.queue_wait(5))
    var chosen: List[Int] = [_first(l, List[Int](), book, 0, 0), _first(l, List[Int](), unknown, 0, 0)]
    assert_equal(chosen, [1, 1])


def test_the_tier_outranks_the_queue_wait() raises:
    """The tier outranks the queue wait: an idle cold copy does not beat a busy
    hot copy. Catches: a queue wait ranked above the tier."""
    var l = _loc(_s2(cold(1, 1, 0, LEN), hot(2, LEN)))
    var book = DeviceBook()
    book.signals(hot_dev(2), DriveSignals.queue_wait(500))
    assert_equal(_first(l, List[Int](), book, 0, 0), 1)


def test_a_source_is_chosen_only_for_offsets_its_extent_covers() raises:
    """A source whose extent does not hold the offset is skipped (the sources
    of a chain object, one per block); an offset no extent holds has no
    source; an extent that runs to the end of the address space holds every
    later offset. Catches: a source chosen for a byte its extent does not
    cover."""
    var book = DeviceBook()
    var chain = _loc(_s2(cold(1, 1, 0, 100), cold(1, 2, 100, 100)))
    var chosen: List[Int] = [
        _first(chain, List[Int](), book, 0, 0),
        _first(chain, List[Int](), book, 0, 99),
        _first(chain, List[Int](), book, 0, 100),
        _first(chain, List[Int](), book, 0, 199),
        _first(chain, List[Int](), book, 0, 200),
    ]
    assert_equal(chosen, [0, 0, 1, 1, -1])

    var open_ended_source = hot(1, 0)
    open_ended_source.extent = ByteRange(10, UInt64.MAX)
    var open_ended = _loc(_s1(open_ended_source^))
    var later: List[Int] = [
        _first(open_ended, List[Int](), book, 0, 9),
        _first(open_ended, List[Int](), book, 0, 10),
        _first(open_ended, List[Int](), book, 0, UInt64.MAX - 1),
    ]
    assert_equal(later, [-1, 0, 0])


def test_no_source_is_chosen_from_an_empty_or_fully_excluded_location() raises:
    """A location without sources, and one whose sources are all excluded, have
    no first choice. Catches: a source invented for an empty location, or an
    excluded one chosen."""
    var book = DeviceBook()
    var two = _loc(_s2(hot(1, LEN), hot(2, LEN)))
    var chosen: List[Int] = [
        _first(_loc(List[Source]()), List[Int](), book, 0, 0),
        _first(two, [0, 1], book, 0, 0),
    ]
    assert_equal(chosen, [-1, -1])


def test_an_excluded_copy_is_skipped_even_when_it_is_the_best() raises:
    """An excluded copy is never chosen even when it is the best one. Catches:
    an excluded source chosen."""
    var l = _loc(_s2(hot_clean(1, LEN), hot(2, LEN)))
    assert_equal(_first(l, [0], DeviceBook(), 0, 0), 1)


def test_a_retry_goes_to_the_best_source_on_another_device() raises:
    """A retry goes to a source on another device, by the same order as the
    first choice. Catches: a retry sent to the failed device while another
    exists."""
    var l = _loc(_s3(hot(1, LEN), cold(2, 1, 0, LEN), hot(3, LEN)))
    assert_equal(_alternative(l, List[Int](), DeviceBook(), 0, hot_dev(1)), 2)


def test_a_retry_with_no_other_device_goes_to_the_same_source_again() raises:
    """With no other device to go to, a retry takes the first choice again: the
    failed device on a fresh connection. Catches: no retry target when only
    one source exists."""
    var l = _loc(_s1(hot(1, LEN)))
    assert_equal(_alternative(l, List[Int](), DeviceBook(), 0, hot_dev(1)), 0)


def test_a_retry_skips_excluded_and_non_covering_sources_of_other_devices() raises:
    """A retry does not pick an excluded source on another device, nor one that
    does not cover the offset: it falls back to the failed device's own
    source. Catches: a retry sent to an excluded source or to one that does
    not hold the offset."""
    var book = DeviceBook()
    var excluded = _loc(_s2(hot(1, LEN), hot(2, LEN)))
    var chain = _loc(_s2(cold(1, 1, 0, 100), cold(2, 2, 100, 100)))
    var chosen: List[Int] = [
        _alternative(excluded, [1], book, 0, hot_dev(1)),
        _alternative(chain, List[Int](), book, 0, drive(1, 1)),
    ]
    assert_equal(chosen, [0, 0])


def test_a_retry_with_every_source_excluded_has_no_target() raises:
    """A retry with nothing left to read from has no target. Catches: a retry
    that picks an excluded source when nothing is left."""
    var l = _loc(_s1(hot(1, LEN)))
    assert_equal(_alternative(l, [0], DeviceBook(), 0, hot_dev(1)), -1)


def test_no_hedge_while_the_current_device_is_in_a_decrease_state() raises:
    """No hedge is made while the current device is in a decrease state; at the
    busy deadline the hedge is allowed again. Catches: a hedge during a
    decrease state."""
    var l = _loc(_s2(hot(1, LEN), hot(2, LEN)))
    var book = DeviceBook()
    book.busy(hot_dev(1), 100)
    var chosen: List[Int] = [
        _hedge(l, List[Int](), book, 50, MIB, 0),
        _hedge(l, List[Int](), book, 100, MIB, 0),
    ]
    assert_equal(chosen, [-1, 1])


def test_a_hot_hedge_goes_to_a_copy_with_a_queue_wait_not_longer_than_the_current() raises:
    """A hot hedge goes to a copy whose queue wait is not longer than the
    current device's (equal is allowed) and to none whose wait is longer.
    Catches: a hedge to a busier copy, or none to an equally idle one."""
    var l = _loc(_s2(hot(1, LEN), hot(2, LEN)))
    var current: List[UInt32] = [10, 10, 10, 0]
    var other: List[UInt32] = [10, 11, 9, 1]
    var chosen = List[Int]()
    for i in range(len(current)):
        var book = DeviceBook()
        book.signals(hot_dev(1), DriveSignals.queue_wait(current[i]))
        book.signals(hot_dev(2), DriveSignals.queue_wait(other[i]))
        chosen.append(_hedge(l, List[Int](), book, 0, MIB, 0))
    assert_equal(chosen, [1, -1, 1, -1])


def test_a_hot_hedge_goes_to_the_best_of_the_fit_copies() raises:
    """Of several hot copies fit to hedge to, the best by the first-choice
    order is chosen: the shortest wait, and at equal waits a promoted copy
    before a plain hot one. Catches: a hedge to a fit copy that is not the
    best one."""
    var l = _loc(_s3(hot(1, LEN), hot(2, LEN), hot(3, LEN)))
    var book = DeviceBook()
    book.signals(hot_dev(1), DriveSignals.queue_wait(20))
    book.signals(hot_dev(2), DriveSignals.queue_wait(15))
    book.signals(hot_dev(3), DriveSignals.queue_wait(5))
    var with_clean = _loc(_s3(hot(1, LEN), hot(2, LEN), hot_clean(3, LEN)))
    var chosen: List[Int] = [
        _hedge(l, List[Int](), book, 0, MIB, 0),
        _hedge(with_clean, List[Int](), DeviceBook(), 0, MIB, 0),
    ]
    assert_equal(chosen, [2, 2])


def test_a_promoted_copy_being_read_can_be_hedged_to_a_hot_copy() raises:
    """A promoted copy being read can be hedged to a hot copy. Catches: a
    promoted current copy treated as not hot, so its hedge is refused."""
    var l = _loc(_s2(hot_clean(1, LEN), hot(2, LEN)))
    assert_equal(_hedge(l, List[Int](), DeviceBook(), 0, MIB, 0), 1)


def test_a_hedge_never_goes_to_an_unhealthy_excluded_or_non_covering_copy() raises:
    """A hedge never goes to an unhealthy copy, an excluded copy, a copy on a
    device in a decrease state, or one whose extent does not hold the
    offset. Catches: a hedge to an unhealthy, excluded, busy or non-covering
    copy."""
    var l = _loc(_s2(hot(1, LEN), hot(2, LEN)))
    var stalled = DeviceBook()
    stalled.signals(hot_dev(2), DriveSignals.state(DRIVE_STALLED))
    var busy = DeviceBook()
    busy.busy(hot_dev(2), 10)
    var far = hot(2, LEN)
    far.extent = ByteRange(100, 100)
    var elsewhere = _loc(_s2(hot(1, LEN), far^))
    var none = DeviceBook()
    var chosen: List[Int] = [
        _hedge(l, List[Int](), stalled, 0, MIB, 0),
        _hedge(l, List[Int](), busy, 5, MIB, 0),
        _hedge(l, [1], none, 0, MIB, 0),
        _hedge(elsewhere, List[Int](), none, 0, MIB, 0),
    ]
    assert_equal(chosen, [-1, -1, -1, -1])


def test_a_hot_read_is_not_hedged_to_cold_and_a_cold_read_is_not_hedged_to_hot() raises:
    """A cold source is never a hedge target of a hot read, and a hot copy is
    not offered as a hedge to a cold read. Catches: a hedge to a cold
    source, or of a cold read to a hot copy."""
    var book = DeviceBook()
    var hot_then_cold = _loc(_s3(hot(1, LEN), cold(2, 1, 0, LEN), cold(3, 1, 0, LEN)))
    var cold_then_hot = _loc(_s2(cold(2, 1, 0, LEN), hot(1, LEN)))
    var chosen: List[Int] = [
        _hedge(hot_then_cold, List[Int](), book, 0, MIB, 0),
        _hedge(cold_then_hot, List[Int](), book, 0, MIB, 0),
    ]
    assert_equal(chosen, [-1, -1])


def test_a_short_cold_read_is_hedged_to_a_degraded_read_when_every_source_drive_is_idle() raises:
    """A cold read of at most the degraded maximum is hedged to a degraded read
    when every source drive advertises an empty queue; one byte over the
    maximum is not. Catches: a long range hedged to a degraded read, or a
    short one refused."""
    var l = _cold_with_degraded()
    var book = _idle_sources()
    var chosen: List[Int] = [
        _hedge(l, List[Int](), book, 0, DEGRADED_MAX, 0),
        _hedge(l, List[Int](), book, 0, DEGRADED_MAX + 1, 0),
        _hedge(l, List[Int](), book, 0, 1, 0),
    ]
    assert_equal(chosen, [1, -1, 1])


def test_a_degraded_hedge_needs_every_source_drive_to_advertise_an_empty_queue() raises:
    """A degraded hedge needs every source drive to advertise an empty queue: a
    queued request on one, or a drive that has said nothing, forbids it.
    Catches: a degraded hedge to source drives that are not known to be
    idle."""
    var l = _cold_with_degraded()
    var one_queued = DeviceBook()
    one_queued.signals(drive(2, 1), DriveSignals.drive_queue_of(0))
    one_queued.signals(drive(3, 1), DriveSignals.drive_queue_of(1))
    var one_unknown = DeviceBook()
    one_unknown.signals(drive(2, 1), DriveSignals.drive_queue_of(0))
    var unknown = DeviceBook()
    var chosen: List[Int] = [
        _hedge(l, List[Int](), one_queued, 0, MIB, 0),
        _hedge(l, List[Int](), one_unknown, 0, MIB, 0),
        _hedge(l, List[Int](), unknown, 0, MIB, 0),
    ]
    assert_equal(chosen, [-1, -1, -1])


def test_a_degraded_hedge_is_not_made_to_an_unhealthy_excluded_or_the_same_device() raises:
    """A degraded hedge is not made when the reconstructor's device is
    unhealthy, when the source is excluded, or when it would be the device
    already being read. Catches: a hedge to an unhealthy, excluded or
    current device."""
    var l = _cold_with_degraded()
    var stalled = _idle_sources()
    stalled.signals(hot_dev(5), DriveSignals.state(DRIVE_STALLED))
    var shards: List[DeviceRef] = [drive(2, 1), drive(3, 1)]
    var same = degraded(5, shards, 0, LEN)
    same.device = drive(1, 1)
    var same_device = _loc(_s2(cold(1, 1, 0, LEN), same^))
    var chosen: List[Int] = [
        _hedge(l, List[Int](), stalled, 0, MIB, 0),
        _hedge(l, [1], _idle_sources(), 0, MIB, 0),
        _hedge(same_device, List[Int](), _idle_sources(), 0, MIB, 0),
    ]
    assert_equal(chosen, [-1, -1, -1])


def test_a_degraded_hedge_is_offered_only_to_a_cold_read() raises:
    """A degraded read is offered as a hedge only to a cold read, not to a hot
    read. Catches: a hot read hedged to a degraded read."""
    var shards: List[DeviceRef] = [drive(2, 1), drive(3, 1)]
    var hot_read = _loc(_s2(hot(1, LEN), degraded(5, shards, 0, LEN)))
    assert_equal(_hedge(hot_read, List[Int](), _idle_sources(), 0, MIB, 0), -1)


def test_signals_keep_the_fields_a_later_answer_leaves_out() raises:
    """A later answer that leaves a field out keeps the earlier value of that
    field; a field it carries replaces the old one. Catches: signals that
    overwrite what an answer left out."""
    var book = DeviceBook()
    var d = hot_dev(1)
    book.signals(
        d,
        DriveSignals(Optional[UInt32](5), Optional[UInt32](9), Optional[UInt32](2), Optional[UInt8](DRIVE_UP)),
    )
    book.signals(d, DriveSignals.drive_queue_of(7))
    var after_queue = _info(book.get(d))
    book.signals(d, DriveSignals.state(DRIVE_DRAIN))
    book.signals(d, DriveSignals.queue_wait(1))
    assert_equal(after_queue, "wait 5 queue 7 state 0 busy 0")
    assert_equal(_info(book.get(d)), "wait 1 queue 7 state 6 busy 0")


def test_an_unheard_device_reads_as_the_empty_record() raises:
    """A device nothing is known of reads as the empty record, and a device's
    signals do not leak to another. Catches: signals of one device read for
    another."""
    var book = DeviceBook()
    book.signals(hot_dev(1), DriveSignals.queue_wait(5))
    var empty = _info(DeviceInfo.unheard())
    assert_equal(empty, "wait - queue - state - busy 0")
    assert_equal(_info(book.get(hot_dev(2))), empty)
    assert_equal(_info(book.get(drive(1, 1))), empty)


def test_a_busy_deadline_never_moves_backward() raises:
    """A later busy deadline replaces an earlier one; an earlier one does not
    shorten it. Catches: a busy deadline that moves backward."""
    var book = DeviceBook()
    var d = hot_dev(1)
    book.busy(d, 100)
    book.busy(d, 50)
    var after_earlier = book.get(d).busy_until
    book.busy(d, 200)
    assert_equal(after_earlier, UInt64(100))
    assert_equal(book.get(d).busy_until, UInt64(200))


def test_healthy_follows_the_device_state() raises:
    """A device is healthy exactly in the states up and drain (and when none is
    known), and not in the others. Catches: a state treated as healthy that
    is not, or the reverse."""
    var states: List[UInt8] = [
        DRIVE_UP,
        DRIVE_DRAIN,
        DRIVE_INDEXING,
        DRIVE_STALLED,
        DRIVE_SUSPECT,
        DRIVE_DOWN,
        DRIVE_FAILED,
        DRIVE_OUT,
    ]
    var healthy = List[Int]()
    for i in range(len(states)):
        var book = DeviceBook()
        book.signals(hot_dev(1), DriveSignals.state(states[i]))
        healthy.append(1 if book.healthy(hot_dev(1), 0) else 0)
    assert_equal(healthy, [1, 1, 0, 0, 0, 0, 0, 0])
    assert_true(DeviceBook().healthy(hot_dev(1), 0))


def test_a_device_is_healthy_and_not_decreasing_at_its_busy_deadline() raises:
    """At the busy deadline the device is healthy and no longer decreasing; one
    millisecond before it is neither. A device that never answered 503 is
    never decreasing. Catches: a busy deadline off by one."""
    var book = DeviceBook()
    var d = hot_dev(1)
    book.busy(d, 100)
    assert_true(not book.healthy(d, 99))
    assert_true(book.decreasing(d, 99))
    assert_true(book.healthy(d, 100))
    assert_true(not book.decreasing(d, 100))
    assert_true(book.healthy(d, 101))
    assert_true(not book.decreasing(d, 101))
    assert_true(book.healthy(hot_dev(2), 0))
    assert_true(not book.decreasing(hot_dev(2), 0))


def test_a_bad_state_keeps_a_device_unhealthy_after_its_busy_deadline() raises:
    """A device in a bad state that is also past its busy deadline is still
    unhealthy: the state and the deadline are both required. Catches: a busy
    deadline that clears a bad state."""
    var book = DeviceBook()
    var d = hot_dev(1)
    book.busy(d, 10)
    book.signals(d, DriveSignals.state(DRIVE_DOWN))
    assert_true(not book.healthy(d, 50))
    assert_true(not book.decreasing(d, 50))


def main() raises:
    test_a_copy_on_a_device_in_a_non_serving_state_loses_to_a_healthy_copy()
    print("test_a_copy_on_a_device_in_a_non_serving_state_loses_to_a_healthy_copy: PASS")
    test_up_and_drain_and_unknown_devices_are_healthy()
    print("test_up_and_drain_and_unknown_devices_are_healthy: PASS")
    test_a_device_that_answered_503_is_skipped_until_its_busy_deadline()
    print("test_a_device_that_answered_503_is_skipped_until_its_busy_deadline: PASS")
    test_health_outranks_the_tier()
    print("test_health_outranks_the_tier: PASS")
    test_the_tiers_are_promoted_then_hot_then_cold_then_degraded()
    print("test_the_tiers_are_promoted_then_hot_then_cold_then_degraded: PASS")
    test_a_cold_shard_on_a_stalled_drive_goes_to_the_degraded_source()
    print("test_a_cold_shard_on_a_stalled_drive_goes_to_the_degraded_source: PASS")
    test_among_equals_the_lowest_queue_wait_wins_then_the_location_order()
    print("test_among_equals_the_lowest_queue_wait_wins_then_the_location_order: PASS")
    test_the_tier_outranks_the_queue_wait()
    print("test_the_tier_outranks_the_queue_wait: PASS")
    test_a_source_is_chosen_only_for_offsets_its_extent_covers()
    print("test_a_source_is_chosen_only_for_offsets_its_extent_covers: PASS")
    test_no_source_is_chosen_from_an_empty_or_fully_excluded_location()
    print("test_no_source_is_chosen_from_an_empty_or_fully_excluded_location: PASS")
    test_an_excluded_copy_is_skipped_even_when_it_is_the_best()
    print("test_an_excluded_copy_is_skipped_even_when_it_is_the_best: PASS")
    test_a_retry_goes_to_the_best_source_on_another_device()
    print("test_a_retry_goes_to_the_best_source_on_another_device: PASS")
    test_a_retry_with_no_other_device_goes_to_the_same_source_again()
    print("test_a_retry_with_no_other_device_goes_to_the_same_source_again: PASS")
    test_a_retry_skips_excluded_and_non_covering_sources_of_other_devices()
    print("test_a_retry_skips_excluded_and_non_covering_sources_of_other_devices: PASS")
    test_a_retry_with_every_source_excluded_has_no_target()
    print("test_a_retry_with_every_source_excluded_has_no_target: PASS")
    test_no_hedge_while_the_current_device_is_in_a_decrease_state()
    print("test_no_hedge_while_the_current_device_is_in_a_decrease_state: PASS")
    test_a_hot_hedge_goes_to_a_copy_with_a_queue_wait_not_longer_than_the_current()
    print("test_a_hot_hedge_goes_to_a_copy_with_a_queue_wait_not_longer_than_the_current: PASS")
    test_a_hot_hedge_goes_to_the_best_of_the_fit_copies()
    print("test_a_hot_hedge_goes_to_the_best_of_the_fit_copies: PASS")
    test_a_promoted_copy_being_read_can_be_hedged_to_a_hot_copy()
    print("test_a_promoted_copy_being_read_can_be_hedged_to_a_hot_copy: PASS")
    test_a_hedge_never_goes_to_an_unhealthy_excluded_or_non_covering_copy()
    print("test_a_hedge_never_goes_to_an_unhealthy_excluded_or_non_covering_copy: PASS")
    test_a_hot_read_is_not_hedged_to_cold_and_a_cold_read_is_not_hedged_to_hot()
    print("test_a_hot_read_is_not_hedged_to_cold_and_a_cold_read_is_not_hedged_to_hot: PASS")
    test_a_short_cold_read_is_hedged_to_a_degraded_read_when_every_source_drive_is_idle()
    print("test_a_short_cold_read_is_hedged_to_a_degraded_read_when_every_source_drive_is_idle: PASS")
    test_a_degraded_hedge_needs_every_source_drive_to_advertise_an_empty_queue()
    print("test_a_degraded_hedge_needs_every_source_drive_to_advertise_an_empty_queue: PASS")
    test_a_degraded_hedge_is_not_made_to_an_unhealthy_excluded_or_the_same_device()
    print("test_a_degraded_hedge_is_not_made_to_an_unhealthy_excluded_or_the_same_device: PASS")
    test_a_degraded_hedge_is_offered_only_to_a_cold_read()
    print("test_a_degraded_hedge_is_offered_only_to_a_cold_read: PASS")
    test_signals_keep_the_fields_a_later_answer_leaves_out()
    print("test_signals_keep_the_fields_a_later_answer_leaves_out: PASS")
    test_an_unheard_device_reads_as_the_empty_record()
    print("test_an_unheard_device_reads_as_the_empty_record: PASS")
    test_a_busy_deadline_never_moves_backward()
    print("test_a_busy_deadline_never_moves_backward: PASS")
    test_healthy_follows_the_device_state()
    print("test_healthy_follows_the_device_state: PASS")
    test_a_device_is_healthy_and_not_decreasing_at_its_busy_deadline()
    print("test_a_device_is_healthy_and_not_decreasing_at_its_busy_deadline: PASS")
    test_a_bad_state_keeps_a_device_unhealthy_after_its_busy_deadline()
    print("test_a_bad_state_keeps_a_device_unhealthy_after_its_busy_deadline: PASS")
