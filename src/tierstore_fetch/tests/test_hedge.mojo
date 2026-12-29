# =============================================================================
# test_hedge.mojo: the hedging of demand parts (design 4.6 and 10.6), through
# the engine's `wait` on a rig whose clock moves only when a test moves it.
#
# A port of crates/tierstore-fetch/tests/hedge.rs, one test for one test (16
# of 16; none left out). Rust's `rig.until(pred)` is `rig.run()` and then the
# predicate asserted; `clock.advance(ms)` is `rig.advance(ms)`; a joined
# `wait` is a ticket read after `run()`.
# =============================================================================

from std.testing import assert_equal, assert_true

from tierstore_cache import CellRun

from tierstore_fetch import (
    ClientId,
    Class,
    DeviceRef,
    DriveSignals,
    EngineConfig,
    GET_DEMAND_SUB,
    GET_GRID_PART,
    GET_HEDGE,
    GET_RETRY,
    Location,
    Rank,
    Source,
    TIMER_BACKOFF,
    TIMER_FIRST_BYTE,
    TIMER_HEDGE,
    TIMER_STALL,
    UpstreamError,
    WaitId,
    WaitOutcome,
)
from tierstore_fetch.testing import (
    MIB,
    Pack,
    Rig,
    Script,
    TestGate,
    cold,
    degraded,
    drive,
    generation,
    hot,
    hot_dev,
    location,
)

comptime CLIENT = ClientId(1)


def _replicas(size: UInt64) raises -> Location:
    """Two hot replicas (nodes 1 and 2) of a pack of `size` bytes."""
    var sources = List[Source]()
    sources.append(hot(1, size))
    sources.append(hot(2, size))
    return location(generation(1), size, sources^)


def _one_copy(node: UInt8, size: UInt64) raises -> Location:
    var sources = List[Source]()
    sources.append(hot(node, size))
    return location(generation(1), size, sources^)


def _queue_wait(ms: UInt32) raises -> DriveSignals:
    return DriveSignals.queue_wait(ms)


def _drive_queue(n: UInt32) raises -> DriveSignals:
    return DriveSignals.drive_queue_of(n)


def _unavailable(pack: Pack, node: UInt8) raises -> Script:
    return Script.fail(UpstreamError.unavailable(pack.key(), hot_dev(node), 5_000, DriveSignals.none()))


def _demand_cell(first: UInt32) raises -> List[CellRun]:
    var runs = List[CellRun]()
    runs.append(CellRun(first, 1))
    return runs^


def _two_replicas_pack(rig: Rig, size: UInt64) raises -> Pack:
    """One pack of `size` bytes on two hot replicas, in `rig`'s upstream."""
    var pack = Pack.new("hot/pack", size, 5)
    rig.upstream.add(pack, _replicas(size))
    return pack^


def _is_ready(rig: Rig, id: WaitId) raises:
    var got = rig.outcome(id)
    assert_true(Bool(got), "the wait has no outcome")
    assert_true(got.value() == WaitOutcome.ready(), "the wait did not end Ready")


def _pass_trigger_then_first_byte_timeout(mut rig: Rig) raises:
    """Once the first GET of a demand part is waiting and its hedge trigger is
    armed: passes the trigger (30 ms), checks the engine has handled it, then
    passes the 2 s pre-first-byte timeout, so a part that was not hedged goes
    on by its stall retry."""
    rig.run()
    assert_equal(rig.stats().armed(TIMER_HEDGE), 1)
    assert_equal(rig.stats().armed(TIMER_FIRST_BYTE), 1)
    rig.advance(30)
    assert_equal(rig.stats().armed(TIMER_HEDGE), 0)
    rig.advance(1_970)


def _first_cell_with_silent_first_choice(mut rig: Rig, pack: Pack) raises -> WaitOutcome:
    """A demand for the first cell of `pack` whose first choice (node 1) never
    answers, ended by the stall retry unless the engine hedges."""
    rig.upstream.script(hot_dev(1), Script.no_answer())
    var id = rig.wait(pack, pack.range(0, MIB), CLIENT)
    _pass_trigger_then_first_byte_timeout(rig)
    var got = rig.outcome(id)
    assert_true(Bool(got), "the wait has no outcome")
    return got.value()


def _gets_devices(rig: Rig) raises -> List[DeviceRef]:
    var out = List[DeviceRef]()
    var gets = rig.upstream.gets()
    for i in range(len(gets)):
        out.append(gets[i].source.device)
    return out^


def test_a_demand_with_no_first_byte_is_hedged_to_the_other_hot_replica_at_the_trigger() raises:
    """A demand part with no first byte is hedged to the other hot replica once
    the 30 ms trigger has passed (not at 29 ms), and the waiter is served from
    the hedge's bytes; no stall retry runs.
    Catches: a hedge that fires before the trigger, one that never fires, or a
    part that goes on by the stall retry instead."""
    var rig = Rig(8, EngineConfig())
    var pack = _two_replicas_pack(rig, 4 * MIB)
    rig.upstream.script(hot_dev(1), Script.no_answer())
    var id = rig.wait(pack, pack.range(0, MIB), CLIENT)
    rig.run()
    assert_equal(rig.stats().armed(TIMER_HEDGE), 1)
    assert_equal(rig.stats().armed(TIMER_FIRST_BYTE), 1)
    rig.advance(29)
    var before = rig.stats()
    assert_equal(before.gets(GET_HEDGE), 0)
    assert_equal(before.armed(TIMER_HEDGE), 1)
    rig.advance(1)
    assert_equal(rig.stats().gets(GET_HEDGE), 1)
    _is_ready(rig, id)
    var stats = rig.stats()
    assert_equal(stats.gets(GET_HEDGE), 1)
    assert_equal(stats.gets(GET_DEMAND_SUB), 1)
    assert_equal(stats.gets(GET_RETRY), 0)
    var gets = rig.upstream.gets()
    var devices = _gets_devices(rig)
    assert_equal(len(devices), 2)
    assert_true(devices[0] == hot_dev(1))
    assert_true(devices[1] == hot_dev(2))
    assert_true(gets[0].range == gets[1].range)
    assert_true(rig.entry_bytes(pack, 0, MIB) == pack.slice(0, MIB))


def test_a_first_byte_before_the_trigger_cancels_the_hedge() raises:
    """A first byte that arrives before the trigger means the part is being
    served: nothing is hedged when the trigger passes, and the part goes on by
    the stall retry once its body stops.
    Catches: a hedge of a part that has a first byte, or a stall that is not
    retried."""
    var rig = Rig(8, EngineConfig())
    var pack = _two_replicas_pack(rig, 4 * MIB)
    rig.upstream.script(hot_dev(1), Script.stall_after(Int(MIB) // 2))
    var id = rig.wait(pack, pack.range(0, MIB), CLIENT)
    rig.run()
    var armed = rig.stats()
    assert_equal(armed.armed(TIMER_HEDGE), 1)
    assert_equal(armed.armed(TIMER_STALL), 1)
    assert_equal(armed.bytes_fetched, MIB // 2)
    rig.advance(30)
    assert_equal(rig.stats().armed(TIMER_HEDGE), 0)
    rig.advance(470)
    _is_ready(rig, id)
    var stats = rig.stats()
    assert_equal(stats.gets(GET_HEDGE), 0)
    assert_equal(stats.gets(GET_RETRY), 1)
    assert_equal(stats.stall_retries, 1)
    assert_equal(stats.bytes_wasted, MIB // 2)


def test_a_prepare_part_is_never_hedged() raises:
    """A part fetched for `prepare` is never hedged: no hedge trigger is
    armed, and no hedge GET is made when the clock goes far past 30 ms; it goes
    on by the stall retry.
    Catches: a hedge of a prepare part."""
    var rig = Rig(8, EngineConfig())
    var pack = _two_replicas_pack(rig, 4 * MIB)
    rig.upstream.script(hot_dev(1), Script.no_answer())
    rig.ensure(pack, _demand_cell(0), Class.PREPARE, CLIENT, Rank(0))
    rig.run()
    assert_equal(rig.stats().total_gets(), 1)
    assert_equal(rig.stats().armed(TIMER_FIRST_BYTE), 1)
    assert_equal(rig.stats().armed(TIMER_HEDGE), 0)
    rig.advance(30)
    rig.advance(1_970)
    var stats = rig.stats()
    assert_equal(stats.cells_published, 1)
    assert_equal(stats.gets(GET_HEDGE), 0)
    assert_equal(stats.gets(GET_RETRY), 1)
    assert_equal(stats.stall_retries, 1)
    assert_equal(len(rig.upstream.gets()), 2)
    assert_true(rig.entry_bytes(pack, 0, MIB) == pack.slice(0, MIB))


def test_a_demand_with_only_one_copy_is_never_hedged() raises:
    """A demand part of a pack with one copy has no alternative to hedge to:
    nothing is hedged and the stall retry asks the same copy again.
    Catches: a hedge with no other copy, or a retry that goes elsewhere."""
    var rig = Rig(8, EngineConfig())
    var pack = Pack.new("hot/single", 4 * MIB, 6)
    rig.upstream.add(pack, _one_copy(1, 4 * MIB))
    var outcome = _first_cell_with_silent_first_choice(rig, pack)
    assert_true(outcome == WaitOutcome.ready())
    var stats = rig.stats()
    assert_equal(stats.gets(GET_HEDGE), 0)
    assert_equal(stats.gets(GET_RETRY), 1)
    var devices = _gets_devices(rig)
    assert_equal(len(devices), 2)
    assert_true(devices[0] == hot_dev(1))
    assert_true(devices[1] == hot_dev(1))


def test_a_hot_alternative_with_a_longer_advertised_queue_wait_is_not_used() raises:
    """A hot replica that advertises a longer queue wait than the stalled
    device is not a hedge target (the hedge goes only to a copy not more loaded
    than the current one).
    Catches: a hedge to a more loaded replica."""
    var rig = Rig(8, EngineConfig())
    var pack = _two_replicas_pack(rig, 4 * MIB)
    rig.engine.observe_signals(hot_dev(2), _queue_wait(50))
    var outcome = _first_cell_with_silent_first_choice(rig, pack)
    assert_true(outcome == WaitOutcome.ready())
    var stats = rig.stats()
    assert_equal(stats.gets(GET_HEDGE), 0)
    assert_equal(stats.gets(GET_RETRY), 1)


def test_a_hot_alternative_with_a_shorter_advertised_queue_wait_than_the_stalled_device_is_used() raises:
    """Once the stalled device's advertised queue wait has grown past the other
    replica's, the other replica is a hedge target.
    Catches: a hedge that ignores a lighter replica, or one that compares the
    wrong waits."""
    var rig = Rig(8, EngineConfig())
    var pack = _two_replicas_pack(rig, 4 * MIB)
    rig.upstream.script(hot_dev(1), Script.no_answer())
    var id = rig.wait(pack, pack.range(0, MIB), CLIENT)
    rig.run()
    assert_equal(rig.stats().armed(TIMER_HEDGE), 1)
    assert_equal(rig.stats().armed(TIMER_FIRST_BYTE), 1)
    rig.engine.observe_signals(hot_dev(1), _queue_wait(100))
    rig.engine.observe_signals(hot_dev(2), _queue_wait(40))
    rig.advance(30)
    assert_equal(rig.stats().armed(TIMER_HEDGE), 0)
    rig.advance(1_970)
    _is_ready(rig, id)
    var stats = rig.stats()
    assert_equal(stats.gets(GET_HEDGE), 1)
    assert_equal(stats.gets(GET_RETRY), 0)


def test_a_hot_alternative_more_loaded_than_the_stalled_device_is_not_used_when_both_advertise_a_wait() raises:
    """A replica more loaded than the stalled device stays unused even when
    both advertise a wait.
    Catches: a hedge to the more loaded of two replicas that both advertise a
    wait."""
    var rig = Rig(8, EngineConfig())
    var pack = _two_replicas_pack(rig, 4 * MIB)
    rig.upstream.script(hot_dev(1), Script.no_answer())
    var id = rig.wait(pack, pack.range(0, MIB), CLIENT)
    rig.run()
    assert_equal(rig.stats().armed(TIMER_HEDGE), 1)
    assert_equal(rig.stats().armed(TIMER_FIRST_BYTE), 1)
    rig.engine.observe_signals(hot_dev(1), _queue_wait(100))
    rig.engine.observe_signals(hot_dev(2), _queue_wait(200))
    rig.advance(30)
    assert_equal(rig.stats().armed(TIMER_HEDGE), 0)
    rig.advance(1_970)
    _is_ready(rig, id)
    var stats = rig.stats()
    assert_equal(stats.gets(GET_HEDGE), 0)
    assert_equal(stats.gets(GET_RETRY), 1)


def _one_device_answers_503_while_a_part_is_silent(mut rig: Rig, busy_node: UInt8) raises -> WaitOutcome:
    """Pack `a` (both replicas) is silent on node 1 while pack `b`, which only
    `busy_node` holds, is answered 503 by it; the hedge of `a` finds one of its
    two devices in a decrease state and does not happen. Returns `a`'s wait
    outcome."""
    var a = Pack.new("hot/a", MIB, 1)
    var b = Pack.new("hot/b", MIB, 2)
    rig.upstream.add(a, _replicas(MIB))
    rig.upstream.add(b, _one_copy(busy_node, MIB))
    rig.upstream.script(hot_dev(1), Script.no_answer())
    rig.upstream.script(hot_dev(busy_node), _unavailable(b, busy_node))
    var id = rig.wait(a, a.range(0, MIB), CLIENT)
    rig.run()
    assert_equal(rig.stats().armed(TIMER_FIRST_BYTE), 1)
    rig.ensure(b, _demand_cell(0), Class.DEMAND, CLIENT, Rank(0))
    rig.run()
    assert_equal(rig.stats().armed(TIMER_BACKOFF), 1)
    assert_equal(rig.stats().armed(TIMER_HEDGE), 2)
    rig.advance(30)
    assert_equal(rig.stats().armed(TIMER_HEDGE), 0)
    rig.advance(1_970)
    var got = rig.outcome(id)
    assert_true(Bool(got), "the wait has no outcome")
    return got.value()


def test_a_demand_whose_device_answered_503_in_the_busy_window_is_not_hedged() raises:
    """A demand whose current device answered 503 within the busy window is not
    hedged (the device is in a decrease state), even though the other replica
    is idle.
    Catches: a hedge from a device in a decrease state."""
    var rig = Rig(8, EngineConfig())
    var outcome = _one_device_answers_503_while_a_part_is_silent(rig, 1)
    assert_true(outcome == WaitOutcome.ready())
    var stats = rig.stats()
    assert_equal(stats.gets(GET_HEDGE), 0)
    assert_equal(stats.stall_retries, 1)


def test_a_hot_alternative_that_answered_503_in_the_busy_window_is_not_a_hedge_target() raises:
    """A hedge never goes to a replica that answered 503 within the busy
    window.
    Catches: a hedge to a device in a decrease state."""
    var rig = Rig(8, EngineConfig())
    var outcome = _one_device_answers_503_while_a_part_is_silent(rig, 2)
    assert_true(outcome == WaitOutcome.ready())
    var stats = rig.stats()
    assert_equal(stats.gets(GET_HEDGE), 0)
    assert_equal(stats.stall_retries, 1)


def test_two_stalled_demand_parts_at_once_make_exactly_one_hedge_get() raises:
    """Two demand parts on two packs stall at once on node 1: only one hedge
    GET is made (one hedge permit per node); the other part goes on by its
    stall retry; both waits end Ready.
    Catches: more than one hedge in flight per node, or a part left unserved
    when the permit is taken."""
    var rig = Rig(8, EngineConfig())
    var a = Pack.new("hot/a", MIB, 1)
    var b = Pack.new("hot/b", MIB, 2)
    rig.upstream.add(a, _replicas(MIB))
    rig.upstream.add(b, _replicas(MIB))
    rig.upstream.script(hot_dev(1), Script.no_answer())
    rig.upstream.script(hot_dev(1), Script.no_answer())
    var gate = TestGate()
    for _ in range(3):
        rig.upstream.script(hot_dev(2), Script.gated(gate))
    var ia = rig.wait(a, a.range(0, MIB), CLIENT)
    var ib = rig.wait(b, b.range(0, MIB), CLIENT)
    rig.run()
    assert_equal(rig.stats().armed(TIMER_HEDGE), 2)
    assert_equal(rig.stats().armed(TIMER_FIRST_BYTE), 2)
    rig.advance(30)
    assert_equal(rig.stats().armed(TIMER_HEDGE), 0)
    rig.advance(1_970)
    var mid = rig.stats()
    assert_true(mid.stall_retries + mid.gets(GET_HEDGE) >= 2)
    assert_equal(mid.gets(GET_HEDGE), 1)
    assert_equal(mid.stall_retries, 1)
    gate.add(3)
    rig.run()
    _is_ready(rig, ia)
    _is_ready(rig, ib)
    assert_equal(rig.stats().gets(GET_HEDGE), 1)
    assert_true(rig.entry_bytes(a, 0, MIB) == a.bytes())
    assert_true(rig.entry_bytes(b, 0, MIB) == b.bytes())


def test_a_hedge_permit_is_released_when_its_hedge_ends_so_a_later_stall_can_hedge_again() raises:
    """The hedge permit is given back when its hedge ends: a later demand that
    stalls is hedged again (two hedge GETs in all).
    Catches: a hedge permit that is never given back."""
    var rig = Rig(8, EngineConfig())
    var a = Pack.new("hot/a", MIB, 1)
    var b = Pack.new("hot/b", MIB, 2)
    rig.upstream.add(a, _replicas(MIB))
    rig.upstream.add(b, _replicas(MIB))
    rig.upstream.script(hot_dev(1), Script.no_answer())
    rig.upstream.script(hot_dev(1), Script.no_answer())
    var first = rig.wait(a, a.range(0, MIB), CLIENT)
    _pass_trigger_then_first_byte_timeout(rig)
    _is_ready(rig, first)
    assert_equal(rig.stats().gets(GET_HEDGE), 1)
    var second = rig.wait(b, b.range(0, MIB), CLIENT)
    _pass_trigger_then_first_byte_timeout(rig)
    _is_ready(rig, second)
    var stats = rig.stats()
    assert_equal(stats.gets(GET_HEDGE), 2)
    assert_equal(stats.gets(GET_RETRY), 0)


def test_a_hedge_and_its_original_that_both_deliver_publish_each_cell_once() raises:
    """Hedge and original both deliver the same cells: each cell is published
    once (the loser's copy is never written), the entry holds the pack's bytes,
    and nothing delivered is lost from the byte accounting.
    Catches: a cell published twice when hedge and original both deliver, or
    delivered bytes missing from the accounting."""
    var rig = Rig(8, EngineConfig())
    var pack = _two_replicas_pack(rig, 4 * MIB)
    var original = TestGate()
    var hedge = TestGate()
    rig.upstream.script(hot_dev(1), Script.gated(original))
    rig.upstream.script(hot_dev(2), Script.gated(hedge))
    var id = rig.wait(pack, pack.range(0, 2 * MIB), CLIENT)
    rig.run()
    assert_equal(rig.stats().armed(TIMER_HEDGE), 1)
    assert_equal(rig.stats().armed(TIMER_FIRST_BYTE), 1)
    rig.advance(30)
    assert_equal(rig.stats().gets(GET_HEDGE), 1)
    assert_equal(rig.stats().armed(TIMER_FIRST_BYTE), 2)
    original.add(1)
    hedge.add(1)
    rig.run()
    _is_ready(rig, id)
    var stats = rig.stats()
    assert_true(stats.cells_published >= 2)
    assert_equal(stats.cells_published, 2)
    assert_equal(stats.bytes_published, 2 * MIB)
    assert_true(stats.bytes_published + stats.bytes_wasted <= stats.bytes_fetched)
    assert_equal(stats.gets(GET_HEDGE), 1)
    assert_true(rig.entry_bytes(pack, 0, 2 * MIB) == pack.slice(0, 2 * MIB))


def _sources() raises -> List[DeviceRef]:
    var out = List[DeviceRef]()
    out.append(drive(1, 2))
    out.append(drive(1, 3))
    return out^


def _cold_with_degraded_read(rig: Rig, size: UInt64) raises -> Pack:
    """A cold pack (one drive) with a degraded read from drives 2 and 3, of
    `size` bytes, in `rig`'s upstream."""
    var pack = Pack.new("cold/pack", size, 3)
    var sources = List[Source]()
    sources.append(cold(1, 1, 0, size))
    sources.append(degraded(2, _sources(), 0, size))
    rig.upstream.add(pack, location(generation(1), size, sources^))
    rig.upstream.script(drive(1, 1), Script.no_answer())
    return pack^


def test_a_cold_range_of_4_mib_is_hedged_by_a_degraded_read_when_its_source_drives_are_idle() raises:
    """A cold demand range of exactly 4 MiB whose `k = 2` source drives
    advertise an empty queue is hedged by a degraded read, charged `k` parts on
    those drives; the waiter is served by it.
    Catches: a degraded hedge that is not made at the limit, or one charged one
    part instead of `k`."""
    var rig = Rig(8, EngineConfig())
    var pack = _cold_with_degraded_read(rig, 4 * MIB)
    var sources = _sources()
    rig.engine.observe_signals(sources[0], _drive_queue(0))
    rig.engine.observe_signals(sources[1], _drive_queue(0))
    var id = rig.wait(pack, pack.range(0, 4 * MIB), CLIENT)
    _pass_trigger_then_first_byte_timeout(rig)
    _is_ready(rig, id)
    var stats = rig.stats()
    assert_equal(stats.gets(GET_HEDGE), 1)
    assert_equal(stats.gets(GET_RETRY), 0)
    var charges = rig.budget.charges()
    assert_equal(len(charges), 2)
    assert_equal(charges[0].parts, 1)
    assert_equal(charges[1].parts, 2)
    assert_equal(len(charges[1].devices), 2)
    assert_true(charges[1].devices[0] == sources[0])
    assert_true(charges[1].devices[1] == sources[1])
    assert_true(charges[1].class_ == Class.DEMAND)
    assert_true(rig.entry_bytes(pack, 0, 4 * MIB) == pack.bytes())


def test_a_cold_range_over_the_degraded_hedge_limit_is_not_hedged() raises:
    """A cold demand range longer than `degraded_hedge_max` (5 MiB against
    4 MiB) is not hedged, even with every source drive idle; it goes on by the
    stall retry.
    Catches: a degraded hedge of a range over the limit."""
    var config = EngineConfig()
    config.first_piece_max_cells = 5
    var rig = Rig(8, config)
    var pack = _cold_with_degraded_read(rig, 5 * MIB)
    var sources = _sources()
    rig.engine.observe_signals(sources[0], _drive_queue(0))
    rig.engine.observe_signals(sources[1], _drive_queue(0))
    var id = rig.wait(pack, pack.range(0, 5 * MIB), CLIENT)
    _pass_trigger_then_first_byte_timeout(rig)
    _is_ready(rig, id)
    var stats = rig.stats()
    assert_equal(stats.gets(GET_HEDGE), 0)
    assert_equal(stats.gets(GET_GRID_PART), 1)
    assert_equal(stats.gets(GET_RETRY), 1)


def test_a_degraded_hedge_needs_every_source_drive_queue_to_be_known() raises:
    """A source drive whose queue is not known (no response or ping has said)
    keeps the degraded read from being a hedge.
    Catches: a degraded hedge made on a source drive of unknown load."""
    var rig = Rig(8, EngineConfig())
    var pack = _cold_with_degraded_read(rig, 4 * MIB)
    var sources = _sources()
    rig.engine.observe_signals(sources[0], _drive_queue(0))
    var id = rig.wait(pack, pack.range(0, 4 * MIB), CLIENT)
    _pass_trigger_then_first_byte_timeout(rig)
    _is_ready(rig, id)
    var stats = rig.stats()
    assert_equal(stats.gets(GET_HEDGE), 0)
    assert_equal(stats.gets(GET_RETRY), 1)


def test_a_degraded_hedge_needs_every_source_drive_queue_to_be_empty() raises:
    """A source drive with a queued request keeps the degraded read from being
    a hedge.
    Catches: a degraded hedge made on a source drive with a queue."""
    var rig = Rig(8, EngineConfig())
    var pack = _cold_with_degraded_read(rig, 4 * MIB)
    var sources = _sources()
    rig.engine.observe_signals(sources[0], _drive_queue(0))
    rig.engine.observe_signals(sources[1], _drive_queue(2))
    var id = rig.wait(pack, pack.range(0, 4 * MIB), CLIENT)
    _pass_trigger_then_first_byte_timeout(rig)
    _is_ready(rig, id)
    var stats = rig.stats()
    assert_equal(stats.gets(GET_HEDGE), 0)
    assert_equal(stats.gets(GET_RETRY), 1)


def main() raises:
    test_a_demand_with_no_first_byte_is_hedged_to_the_other_hot_replica_at_the_trigger()
    print("a_demand_with_no_first_byte_is_hedged_to_the_other_hot_replica_at_the_trigger: PASS")
    test_a_first_byte_before_the_trigger_cancels_the_hedge()
    print("a_first_byte_before_the_trigger_cancels_the_hedge: PASS")
    test_a_prepare_part_is_never_hedged()
    print("a_prepare_part_is_never_hedged: PASS")
    test_a_demand_with_only_one_copy_is_never_hedged()
    print("a_demand_with_only_one_copy_is_never_hedged: PASS")
    test_a_hot_alternative_with_a_longer_advertised_queue_wait_is_not_used()
    print("a_hot_alternative_with_a_longer_advertised_queue_wait_is_not_used: PASS")
    test_a_hot_alternative_with_a_shorter_advertised_queue_wait_than_the_stalled_device_is_used()
    print("a_hot_alternative_with_a_shorter_advertised_queue_wait_than_the_stalled_device_is_used: PASS")
    test_a_hot_alternative_more_loaded_than_the_stalled_device_is_not_used_when_both_advertise_a_wait()
    print("a_hot_alternative_more_loaded_than_the_stalled_device_is_not_used_when_both_advertise_a_wait: PASS")
    test_a_demand_whose_device_answered_503_in_the_busy_window_is_not_hedged()
    print("a_demand_whose_device_answered_503_in_the_busy_window_is_not_hedged: PASS")
    test_a_hot_alternative_that_answered_503_in_the_busy_window_is_not_a_hedge_target()
    print("a_hot_alternative_that_answered_503_in_the_busy_window_is_not_a_hedge_target: PASS")
    test_two_stalled_demand_parts_at_once_make_exactly_one_hedge_get()
    print("two_stalled_demand_parts_at_once_make_exactly_one_hedge_get: PASS")
    test_a_hedge_permit_is_released_when_its_hedge_ends_so_a_later_stall_can_hedge_again()
    print("a_hedge_permit_is_released_when_its_hedge_ends_so_a_later_stall_can_hedge_again: PASS")
    test_a_hedge_and_its_original_that_both_deliver_publish_each_cell_once()
    print("a_hedge_and_its_original_that_both_deliver_publish_each_cell_once: PASS")
    test_a_cold_range_of_4_mib_is_hedged_by_a_degraded_read_when_its_source_drives_are_idle()
    print("a_cold_range_of_4_mib_is_hedged_by_a_degraded_read_when_its_source_drives_are_idle: PASS")
    test_a_cold_range_over_the_degraded_hedge_limit_is_not_hedged()
    print("a_cold_range_over_the_degraded_hedge_limit_is_not_hedged: PASS")
    test_a_degraded_hedge_needs_every_source_drive_queue_to_be_known()
    print("a_degraded_hedge_needs_every_source_drive_queue_to_be_known: PASS")
    test_a_degraded_hedge_needs_every_source_drive_queue_to_be_empty()
    print("a_degraded_hedge_needs_every_source_drive_queue_to_be_empty: PASS")
