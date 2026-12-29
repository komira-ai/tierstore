# =============================================================================
# test_profiles.mojo: the one `EngineConfig()` serves both deployment profiles:
# what differs between NOW (six combined nodes, two hot replicas, cold 4+2)
# and LATER (three storage nodes, three hot replicas, cold 4+4) reaches the
# engine as data, in the locations the upstream answers. End to end on the
# `Rig`: the engine, the fake upstream, the in-memory entries and the test
# budget, on a manual clock.
#
# The cases are the Rust release's crates/tierstore-fetch/tests/profiles.rs,
# one for one, with the same expected values. No Rust test is left out. A
# Rust `rig.until(pred)` is `rig.run()` and then the assert; the clock moves
# by `rig.advance`.
# =============================================================================

from std.testing import assert_equal, assert_true

from tierstore_cache import CellRun, CellState
from tierstore_fetch import (
    ByteRange,
    Class,
    ClientId,
    DeviceRef,
    DriveSignals,
    GET_GRID_PART,
    GET_RETRY,
    Rank,
    Source,
    TIMER_FIRST_BYTE,
    UpstreamError,
)
from tierstore_fetch.testing import (
    MIB,
    Pack,
    Rig,
    Script,
    cold,
    degraded,
    drive,
    generation,
    hot,
    hot_dev,
    location,
    sorted_ranges,
)


def _s2(var a: Source, var b: Source) raises -> List[Source]:
    var out = List[Source]()
    out.append(a^)
    out.append(b^)
    return out^


def _s3(var a: Source, var b: Source, var c: Source) raises -> List[Source]:
    var out = _s2(a^, b^)
    out.append(c^)
    return out^


def _prepare(mut rig: Rig, pack: Pack) raises -> UInt64:
    """Asks for every cell of `pack` at the prepare class; returns the cell
    count."""
    var cells = (pack.size() + MIB - 1) // MIB
    var runs = List[CellRun]()
    runs.append(CellRun(0, UInt32(cells)))
    rig.ensure(pack, runs, Class.PREPARE, ClientId(1), Rank(0))
    return cells


def _fill(mut rig: Rig, pack: Pack) raises:
    """Fills `pack` at the prepare class and runs until all its cells are
    published."""
    var before = rig.stats().cells_published
    var cells = _prepare(rig, pack)
    rig.run()
    assert_equal(rig.stats().cells_published, before + cells)


def _devs(devices: List[DeviceRef]) raises -> String:
    var out = String()
    for i in range(len(devices)):
        out += String(devices[i]) + " "
    return out^


def _get_devices(rig: Rig) raises -> String:
    """The devices the GETs went to, in order."""
    var gets = rig.upstream.gets()
    var out = String()
    for i in range(len(gets)):
        out += String(gets[i].source.device) + " "
    return out^


def _charge_text(parts: UInt32, devices: List[DeviceRef], node: UInt8) raises -> String:
    return String(parts) + " [" + _devs(devices) + "] node " + String(node) + "; "


def _charges(rig: Rig) raises -> String:
    """`(parts, devices, node)` of every charge, in order."""
    var charges = rig.budget.charges()
    var out = String()
    for i in range(len(charges)):
        var node = String(charges[i].node.value().value) if charges[i].node else String("-")
        out += String(charges[i].parts) + " [" + _devs(charges[i].devices) + "] node " + node + "; "
    return out^


def _get_text(offset: UInt64, len: UInt64, device: DeviceRef) raises -> String:
    return String(offset) + "+" + String(len) + " " + String(device)


def _all_present(cells: List[CellState], count: Int) raises -> Bool:
    if len(cells) != count:
        return False
    for i in range(count):
        if cells[i] != CellState.PRESENT:
            return False
    return True


def test_a_now_hot_pack_with_two_replicas_fills_from_one_replica_with_one_charge() raises:
    """NOW: a hot pack with two replicas is filled from the first replica
    alone, one part charged to its device, and the cells hold the pack's
    bytes. Catches: a hot read that ignores the second replica or sends
    every part to one copy."""
    var rig = Rig.default_rig()
    var pack = Pack.new("now-hot", 3 * MIB, 1)
    var size = pack.size()
    rig.upstream.add(pack, location(generation(1), size, _s2(hot(1, size), hot(2, size))))
    _fill(rig, pack)
    assert_equal(_get_devices(rig), _devs([hot_dev(1)]))
    assert_equal(_charges(rig), _charge_text(1, [hot_dev(1)], 1))
    assert_true(_all_present(rig.cells(pack), 3))
    assert_true(rig.entry_bytes(pack, 0, size) == pack.bytes())


def test_a_now_stall_on_one_hot_replica_fails_over_to_the_other_replica() raises:
    """NOW: a stall before the first byte on one replica is retried on the
    other replica, once, and the pack still fills. Catches: a stall that is
    not failed over to the other copy."""
    var rig = Rig.default_rig()
    var pack = Pack.new("now-stall", 3 * MIB, 2)
    var size = pack.size()
    rig.upstream.add(pack, location(generation(1), size, _s2(hot(1, size), hot(2, size))))
    rig.upstream.script(hot_dev(1), Script.no_answer())
    _ = _prepare(rig, pack)
    rig.run()
    assert_equal(rig.stats().armed(TIMER_FIRST_BYTE), UInt32(1))
    rig.advance(2_000)
    var stats = rig.stats()
    assert_equal(stats.cells_published, UInt64(3))
    assert_equal(_get_devices(rig), _devs([hot_dev(1), hot_dev(2)]))
    assert_equal(stats.gets(GET_GRID_PART), UInt64(1))
    assert_equal(stats.gets(GET_RETRY), UInt64(1))
    assert_equal(stats.stall_retries, UInt64(1))
    assert_true(rig.entry_bytes(pack, 0, size) == pack.bytes())


def test_a_now_stored_pack_is_read_as_its_first_touch_piece_and_the_rest() raises:
    """NOW: a 20 MiB pack read from its two hot replicas is the first-touch
    piece and the rest, with no other cut. Catches: a NOW pack cut anywhere
    but at its first-touch piece."""
    var rig = Rig.default_rig()
    var pack = Pack.new("now-stored", 20 * MIB, 4)
    var size = pack.size()
    rig.upstream.add(pack, location(generation(1), size, _s2(hot(1, size), hot(2, size))))
    _fill(rig, pack)
    var ranges = sorted_ranges(rig.get_ranges(pack))
    assert_equal(len(ranges), 2)
    assert_true(ranges[0] == ByteRange(0, 4 * MIB))
    assert_true(ranges[1] == ByteRange(4 * MIB, 16 * MIB))


def test_a_now_cold_pack_with_a_stalled_data_shard_drive_is_read_degraded_at_four_parts() raises:
    """NOW: a cold 4+2 pack whose data-shard drive stalls is retried as a
    degraded read of the four other shards, charged four parts against the
    client ceiling and one permit on each of the four drives. Catches: a
    degraded read charged as one part instead of k."""
    var rig = Rig.default_rig()
    var pack = Pack.new("now-cold", 3 * MIB, 5)
    var size = pack.size()
    var shards: List[DeviceRef] = [drive(2, 2), drive(3, 3), drive(4, 4), drive(5, 5)]
    rig.upstream.add(pack, location(generation(1), size, _s2(cold(1, 1, 0, size), degraded(6, shards, 0, size))))
    rig.upstream.script(drive(1, 1), Script.no_answer())
    _ = _prepare(rig, pack)
    rig.run()
    assert_equal(rig.stats().armed(TIMER_FIRST_BYTE), UInt32(1))
    rig.advance(2_000)
    var stats = rig.stats()
    assert_equal(stats.cells_published, UInt64(3))
    assert_equal(_get_devices(rig), _devs([drive(1, 1), hot_dev(6)]))
    assert_equal(_charges(rig), _charge_text(1, [drive(1, 1)], 1) + _charge_text(4, shards, 6))
    assert_equal(stats.gets(GET_RETRY), UInt64(1))
    assert_true(rig.entry_bytes(pack, 0, size) == pack.bytes())


def test_a_now_healthy_cold_pack_is_read_from_its_drive_at_one_part() raises:
    """NOW: a healthy cold pack is one stream on one drive, charged one part;
    the degraded source of its location is not used. Catches: a healthy cold
    pack read degraded or charged more than one part."""
    var rig = Rig.default_rig()
    var pack = Pack.new("now-cold-ok", 3 * MIB, 6)
    var size = pack.size()
    var shards: List[DeviceRef] = [drive(2, 2), drive(3, 3), drive(4, 4), drive(5, 5)]
    rig.upstream.add(pack, location(generation(1), size, _s2(degraded(6, shards, 0, size), cold(1, 1, 0, size))))
    _fill(rig, pack)
    assert_equal(_get_devices(rig), _devs([drive(1, 1)]))
    assert_equal(_charges(rig), _charge_text(1, [drive(1, 1)], 1))


def test_a_later_hot_pack_with_three_replicas_goes_to_the_least_loaded_copy() raises:
    """LATER: a hot pack held by three nodes goes to the copy advertising the
    shortest queue wait, and to the next one once the signals change.
    Catches: a hot read that does not go to the least-loaded copy of three."""
    var rig = Rig.default_rig()
    var first = Pack.new("later-hot-a", 2 * MIB, 7)
    var second = Pack.new("later-hot-b", 2 * MIB, 8)
    var size = first.size()
    rig.upstream.add(first, location(generation(1), size, _s3(hot(1, size), hot(2, size), hot(3, size))))
    rig.upstream.add(second, location(generation(1), second.size(), _s3(hot(1, size), hot(2, size), hot(3, size))))
    rig.engine.observe_signals(hot_dev(1), DriveSignals.queue_wait(80))
    rig.engine.observe_signals(hot_dev(2), DriveSignals.queue_wait(10))
    rig.engine.observe_signals(hot_dev(3), DriveSignals.queue_wait(30))
    _fill(rig, first)
    assert_equal(_get_devices(rig), _devs([hot_dev(2)]))
    assert_equal(_charges(rig), _charge_text(1, [hot_dev(2)], 2))
    rig.engine.observe_signals(hot_dev(2), DriveSignals.queue_wait(200))
    _fill(rig, second)
    assert_equal(_get_devices(rig), _devs([hot_dev(2), hot_dev(3)]))


def test_a_later_stall_on_the_least_loaded_copy_fails_over_to_the_next_least_loaded() raises:
    """LATER: a stall on the least-loaded copy of three is retried on the next
    least-loaded copy. Catches: a retry that goes to a busier copy than the
    next least-loaded one."""
    var rig = Rig.default_rig()
    var pack = Pack.new("later-hot-stall", 2 * MIB, 9)
    var size = pack.size()
    rig.upstream.add(pack, location(generation(1), size, _s3(hot(1, size), hot(2, size), hot(3, size))))
    rig.engine.observe_signals(hot_dev(1), DriveSignals.queue_wait(80))
    rig.engine.observe_signals(hot_dev(2), DriveSignals.queue_wait(10))
    rig.engine.observe_signals(hot_dev(3), DriveSignals.queue_wait(30))
    rig.upstream.script(hot_dev(2), Script.no_answer())
    _ = _prepare(rig, pack)
    rig.run()
    assert_equal(rig.stats().armed(TIMER_FIRST_BYTE), UInt32(1))
    rig.advance(2_000)
    assert_equal(rig.stats().cells_published, UInt64(2))
    assert_equal(_get_devices(rig), _devs([hot_dev(2), hot_dev(3)]))
    assert_true(rig.entry_bytes(pack, 0, size) == pack.bytes())


def test_a_later_chain_object_is_fetched_without_a_get_crossing_its_block_boundary() raises:
    """LATER: a chain object spanning two blocks (extents [0, 3 MiB) and [3
    MiB, 6 MiB)) is fetched with no GET crossing the boundary, every GET to
    the block that covers it. Catches: a chain object whose part crosses the
    boundary between its blocks or goes to the block that does not cover it."""
    var rig = Rig.default_rig()
    var pack = Pack.new("later-chain", 6 * MIB, 10)
    var size = pack.size()
    var x = 3 * MIB
    rig.upstream.add(pack, location(generation(1), size, _s2(cold(1, 1, 0, x), cold(2, 2, x, size - x))))
    _fill(rig, pack)
    var gets = rig.upstream.gets()
    var offsets = List[UInt64]()
    var seen = List[String]()
    for i in range(len(gets)):
        offsets.append(gets[i].range.offset)
        seen.append(_get_text(gets[i].range.offset, gets[i].range.len, gets[i].source.device))
    # Sorted by offset (the Rust test sorts the tuples).
    for i in range(1, len(offsets)):
        var j = i
        while j > 0 and offsets[j - 1] > offsets[j]:
            var o = offsets[j]
            offsets[j] = offsets[j - 1]
            offsets[j - 1] = o
            var s = seen[j]
            seen[j] = seen[j - 1]
            seen[j - 1] = s
            j -= 1
    assert_equal(len(seen), 3)
    assert_equal(seen[0], _get_text(0, x, drive(1, 1)))
    assert_equal(seen[1], _get_text(x, MIB, drive(2, 2)))
    assert_equal(seen[2], _get_text(4 * MIB, 2 * MIB, drive(2, 2)))
    assert_true(rig.entry_bytes(pack, 0, size) == pack.bytes())


def test_a_later_degraded_read_serves_a_pack_whose_data_shard_node_is_down() raises:
    """LATER: with the node holding the data shard down (its connection fails),
    the part is retried as a degraded read of four shards on the surviving
    nodes, charged four parts. Catches: a node that is down not routed
    around by a degraded read."""
    var rig = Rig.default_rig()
    var pack = Pack.new("later-down", 3 * MIB, 11)
    var size = pack.size()
    var shards: List[DeviceRef] = [drive(1, 10), drive(1, 11), drive(3, 12), drive(3, 13)]
    rig.upstream.add(pack, location(generation(1), size, _s2(cold(2, 2, 0, size), degraded(1, shards, 0, size))))
    rig.upstream.script(drive(2, 2), Script.fail(UpstreamError.transport(pack.key(), drive(2, 2), "connection refused")))
    _fill(rig, pack)
    assert_equal(_get_devices(rig), _devs([drive(2, 2), hot_dev(1)]))
    assert_equal(_charges(rig), _charge_text(1, [drive(2, 2)], 2) + _charge_text(4, shards, 1))
    assert_true(rig.entry_bytes(pack, 0, size) == pack.bytes())


def main() raises:
    test_a_now_hot_pack_with_two_replicas_fills_from_one_replica_with_one_charge()
    print("test_a_now_hot_pack_with_two_replicas_fills_from_one_replica_with_one_charge: PASS")
    test_a_now_stall_on_one_hot_replica_fails_over_to_the_other_replica()
    print("test_a_now_stall_on_one_hot_replica_fails_over_to_the_other_replica: PASS")
    test_a_now_stored_pack_is_read_as_its_first_touch_piece_and_the_rest()
    print("test_a_now_stored_pack_is_read_as_its_first_touch_piece_and_the_rest: PASS")
    test_a_now_cold_pack_with_a_stalled_data_shard_drive_is_read_degraded_at_four_parts()
    print("test_a_now_cold_pack_with_a_stalled_data_shard_drive_is_read_degraded_at_four_parts: PASS")
    test_a_now_healthy_cold_pack_is_read_from_its_drive_at_one_part()
    print("test_a_now_healthy_cold_pack_is_read_from_its_drive_at_one_part: PASS")
    test_a_later_hot_pack_with_three_replicas_goes_to_the_least_loaded_copy()
    print("test_a_later_hot_pack_with_three_replicas_goes_to_the_least_loaded_copy: PASS")
    test_a_later_stall_on_the_least_loaded_copy_fails_over_to_the_next_least_loaded()
    print("test_a_later_stall_on_the_least_loaded_copy_fails_over_to_the_next_least_loaded: PASS")
    test_a_later_chain_object_is_fetched_without_a_get_crossing_its_block_boundary()
    print("test_a_later_chain_object_is_fetched_without_a_get_crossing_its_block_boundary: PASS")
    test_a_later_degraded_read_serves_a_pack_whose_data_shard_node_is_down()
    print("test_a_later_degraded_read_serves_a_pack_whose_data_shard_node_is_down: PASS")
