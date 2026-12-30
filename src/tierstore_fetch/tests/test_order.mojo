# =============================================================================
# test_order.mojo: the order parts go in (design 4.5), end to end on the Rig:
# deficit round robin across clients, `(rank, offset)` within a client, and
# the active-pack window of a class. The budget grants one permit at a time
# and the class pick hands out one part at a time, so the order of the GET
# log is the order the queue picked; parts are one cell and the budget's part
# size is one cell, so every part is exactly one quantum.
#
# Ports crates/tierstore-fetch/tests/order.rs, one test for one test. No Rust
# test is left out. Where the Rust tests held every part of a device on a
# semaphore, these hold it on a `TestGate`; nothing waits on time.
# =============================================================================

from std.testing import assert_equal, assert_true

from tierstore_fetch import ByteRange, Class, ClientId, EngineConfig, GetRequest, Rank, Source, WaitOutcome
from tierstore_fetch.testing import MIB, Pack, Rig, Script, TestGate, all_cells, generation, hot, hot_dev, location


def _serial_rig() raises -> Rig:
    """A rig that has no permit yet, takes one class pick at a time, and
    plans every part as a single cell."""
    var config = EngineConfig()
    config.small_pack_max = 0
    config.acquire_slots = 1
    var rig = Rig(0, config)
    rig.budget.set_part_size(MIB)
    return rig^


def _add(rig: Rig, pack: Pack, node: UInt8) raises:
    var size = pack.size()
    var sources = List[Source]()
    sources.append(hot(node, size))
    rig.upstream.add(pack, location(generation(1), size, sources^))


def _steps(n: UInt64) raises -> List[ByteRange]:
    var out = List[ByteRange]()
    for i in range(n):
        out.append(ByteRange(i * MIB, MIB))
    return out^


def _window_rig(mut packs: List[Pack], mut gates: List[TestGate]) raises -> Rig:
    """Four three-cell packs on four hot devices, each device holding every
    part at its own gate, all ensured at prepare class by one client."""
    var config = EngineConfig()
    config.small_pack_max = 0
    var rig = Rig(64, config)
    rig.budget.set_part_size(MIB)
    for i in range(4):
        packs.append(Pack.new(String("window-", i), 3 * MIB, UInt8(i + 1)))
        gates.append(TestGate())
    for i in range(4):
        var node = UInt8(i + 1)
        _add(rig, packs[i], node)
        for _ in range(3):
            rig.upstream.script(hot_dev(node), Script.gated(gates[i]))
        rig.ensure(packs[i], all_cells(packs[i]), Class.PREPARE, ClientId(1), Rank(0))
    return rig^


def _distinct_keys(log: List[GetRequest], upto: Int) raises -> List[String]:
    var keys = List[String]()
    for i in range(upto):
        var seen = False
        for j in range(len(keys)):
            if keys[j] == log[i].key:
                seen = True
        if not seen:
            keys.append(log[i].key)
    return keys^


def _idle_pack(packs: List[Pack], log: List[GetRequest]) raises -> Int:
    """The index of the one pack that has no GET in `log`."""
    var started = _distinct_keys(log, len(log))
    assert_true(len(started) == 3, "the window let in a fourth pack")
    for i in range(len(packs)):
        var found = False
        for j in range(len(started)):
            if started[j] == packs[i].key():
                found = True
        if not found:
            return i
    return -1


def test_two_clients_ensuring_a_pack_each_at_rank_zero_alternate_by_deficit_round_robin() raises:
    """Two clients ensuring a pack each at rank 0 are served in turn, one
    part each.
    Catches: a client that is served twice in a row while another waits, or
    one that starves another."""
    var a = Pack.new("client-a", 6 * MIB, 1)
    var b = Pack.new("client-b", 6 * MIB, 2)
    var rig = _serial_rig()
    _add(rig, a, 1)
    _add(rig, b, 1)
    rig.ensure(a, all_cells(a), Class.PREPARE, ClientId(1), Rank(0))
    rig.ensure(b, all_cells(b), Class.PREPARE, ClientId(2), Rank(0))
    rig.run()
    assert_true(rig.stats().locates >= 2)
    rig.budget.add_permits(1)
    rig.run()
    assert_equal(rig.stats().bytes_published, 12 * MIB)
    var gets = rig.upstream.gets()
    assert_equal(len(gets), 12)
    var ones = 0
    var twos = 0
    for i in range(len(gets)):
        if gets[i].client.value == 1:
            ones += 1
        elif gets[i].client.value == 2:
            twos += 1
    assert_equal(ones, 6)
    assert_equal(twos, 6)
    # The first part goes to whichever client's pack was located first, alone;
    # from then on the clients take turns until one has no part left.
    for i in range(1, 10):
        assert_true(gets[i].client != gets[i + 1].client, "one client was served twice in a row")
    assert_equal(rig.stats().bytes_fetched, 12 * MIB)


def test_within_one_client_a_pack_at_rank_one_goes_before_the_tail_of_a_pack_at_rank_five() raises:
    """Within one client a pack of an earlier rank goes before the remaining
    parts of a longer pack of a later rank, and the parts of each pack go in
    offset order.
    Catches: a later-ranked pack served before an earlier-ranked one of the
    same client, or its parts out of offset order."""
    var early = Pack.new("a-rank-1", 3 * MIB, 3)
    var late = Pack.new("b-rank-5", 8 * MIB, 4)
    var rig = _serial_rig()
    _add(rig, early, 1)
    _add(rig, late, 1)
    rig.ensure(late, all_cells(late), Class.PREPARE, ClientId(1), Rank(5))
    rig.ensure(early, all_cells(early), Class.PREPARE, ClientId(1), Rank(1))
    rig.run()
    assert_true(rig.stats().locates >= 2)
    rig.budget.add_permits(1)
    rig.run()
    assert_equal(rig.stats().bytes_published, 11 * MIB)
    var gets = rig.upstream.gets()
    assert_equal(len(gets), 11)
    # The first part may belong to the late pack if it was located first and
    # picked alone.
    for i in range(1, len(gets) - 1):
        assert_true(gets[i].key <= gets[i + 1].key, "a rank-5 part went before a rank-1 part")
    assert_true(rig.get_ranges(early) == _steps(3))
    assert_true(rig.get_ranges(late) == _steps(8))
    for i in range(len(gets)):
        assert_true(gets[i].client == ClientId(1))


def test_the_fourth_pack_at_prepare_class_starts_only_after_one_of_the_first_three_finished() raises:
    """Four packs ensured at prepare class: three are partly filled at once,
    the fourth starts only after one of them is done.
    Catches: more than the window's packs partly filled at prepare class, or
    a pack outside the window that never starts once one finishes."""
    var packs = List[Pack]()
    var gates = List[TestGate]()
    var rig = _window_rig(packs, gates)
    rig.run()
    var s = rig.stats()
    assert_true(s.total_gets() >= 9)
    assert_equal(s.fills, 4)
    assert_equal(s.bytes_published, 0)
    var log = rig.upstream.gets()
    var first_pack = log[0].key
    var idle = _idle_pack(packs, log)
    # The pack of the first GET finishes; only then may the fourth pack's
    # parts go.
    var released = 0
    for i in range(len(packs)):
        if packs[i].key() == first_pack:
            released = i
    gates[released].add(3)
    rig.run()
    s = rig.stats()
    assert_true(s.total_gets() >= 10)
    assert_true(s.bytes_published >= 3 * MIB, "a fourth pack's part started before any pack finished")
    for i in range(len(gates)):
        gates[i].add(3)
    rig.run()
    assert_equal(rig.stats().bytes_published, 12 * MIB)
    log = rig.upstream.gets()
    assert_equal(len(log), 12)
    var started = _distinct_keys(log, 9)
    assert_equal(len(started), 3)
    for i in range(len(started)):
        assert_true(started[i] != packs[idle].key())
    for i in range(9, len(log)):
        assert_true(log[i].key == packs[idle].key())
    var want = List[ByteRange]()
    want.append(ByteRange(0, MIB))
    want.append(ByteRange(MIB, MIB))
    want.append(ByteRange(2 * MIB, MIB))
    assert_true(rig.get_ranges(packs[idle]) == want)


def test_a_demand_read_of_a_pack_outside_the_prepare_window_is_fetched_without_waiting() raises:
    """A demand read of a pack outside the window is fetched at once, at
    demand class, while three prepare packs are partly filled and nothing
    has finished.
    Catches: a demand read held by the window."""
    var packs = List[Pack]()
    var gates = List[TestGate]()
    var rig = _window_rig(packs, gates)
    rig.run()
    assert_true(rig.stats().total_gets() >= 9)
    var idle = _idle_pack(packs, rig.upstream.gets())
    var p = packs[idle].copy()
    var id = rig.wait(p, p.range(0, MIB), ClientId(1))
    rig.run()
    var tenth = rig.stats()
    assert_true(tenth.total_gets() >= 10)
    gates[idle].add(1)
    rig.run()
    assert_equal(rig.outcome(id).value(), WaitOutcome.ready())
    rig.engine.end_wait(id)
    assert_equal(tenth.bytes_published, 0)
    var get = rig.upstream.gets()[9].copy()
    assert_equal(get.key, p.key())
    assert_true(get.class_ == Class.DEMAND)
    for i in range(len(gates)):
        gates[i].add(3)
    rig.run()
    # Once a held pack finishes, the window lets the fourth pack's other two
    # cells go too.
    var s = rig.stats()
    assert_equal(s.bytes_published, 12 * MIB)
    assert_equal(s.bytes_fetched, s.bytes_published)


def main() raises:
    test_two_clients_ensuring_a_pack_each_at_rank_zero_alternate_by_deficit_round_robin()
    print("test_two_clients_ensuring_a_pack_each_at_rank_zero_alternate_by_deficit_round_robin: PASS")
    test_within_one_client_a_pack_at_rank_one_goes_before_the_tail_of_a_pack_at_rank_five()
    print("test_within_one_client_a_pack_at_rank_one_goes_before_the_tail_of_a_pack_at_rank_five: PASS")
    test_the_fourth_pack_at_prepare_class_starts_only_after_one_of_the_first_three_finished()
    print("test_the_fourth_pack_at_prepare_class_starts_only_after_one_of_the_first_three_finished: PASS")
    test_a_demand_read_of_a_pack_outside_the_prepare_window_is_fetched_without_waiting()
    print("test_a_demand_read_of_a_pack_outside_the_prepare_window_is_fetched_without_waiting: PASS")
