# =============================================================================
# test_wants.mojo: the bound of the cells the engine's fills want
# (`most_wants`, `MOST_WANTS` by default), end to end on the Rig: a want of a
# cell nothing wants yet, other than a demand read's, is declined and counted
# while the bound is reached, and a demand read's is recorded whatever the
# count. The publishes are held on the rig's publish gate, so the wants stay
# until the test opens it; nothing waits on time.
#
# Ports crates/tierstore-fetch/tests/wants.rs, one test for one test. No Rust
# test is left out. The counts read right after an `ensure` rely on `ensure`
# taking its wants at once, as the Rust engine does.
# =============================================================================

from std.testing import assert_equal, assert_true

from tierstore_cache import CellRun, CellState
from tierstore_fetch import Class, ClientId, EngineConfig, MOST_WANTS, Rank
from tierstore_fetch.testing import MIB, Pack, Rig

comptime CLIENT = ClientId(1)


def _gated(most: UInt64) raises -> Rig:
    """A rig whose publishes wait on its publish gate, with a bound of `most`
    wants."""
    var config = EngineConfig()
    config.most_wants = most
    var rig = Rig(64, config)
    rig.gate_publishes()
    return rig^


def _pack_on(rig: Rig, key: String, cells: UInt64, seed: UInt8) raises -> Pack:
    """A pack of `cells` cells under `key`, held by hot node 1 of `rig`."""
    var pack = Pack.new(key, cells * MIB, seed)
    rig.add_hot(pack)
    return pack^


def _ask(mut rig: Rig, pack: Pack, first: UInt32, count: UInt32, class_: Class) raises:
    var runs = List[CellRun]()
    runs.append(CellRun(first, count))
    rig.ensure(pack, runs^, class_, CLIENT, Rank(0))


def _counts(rig: Rig, held: UInt64, limit: UInt64, declined: UInt64, fills: UInt64) raises:
    """Asserts the wants held, the bound, the wants declined and the fills
    held, now."""
    var s = rig.stats()
    assert_equal(s.wants_held, held)
    assert_equal(s.wants_limit, limit)
    assert_equal(s.wants_declined, declined)
    assert_equal(s.fills_held, fills)


def test_the_default_bound_is_4_194_304_cells() raises:
    """The bound is 4,194,304 cells by default, and the stats carry it.
    Catches: a default bound other than 4,194,304, or stats that do not carry
    it."""
    assert_equal(MOST_WANTS, 4_194_304)
    assert_equal(EngineConfig().most_wants, MOST_WANTS)
    var rig = Rig.default_rig()
    _counts(rig, 0, MOST_WANTS, 0, 0)


def test_a_prepare_past_the_bound_is_declined_and_a_read_is_not() raises:
    """With a bound of 4 and the publishes held, a Prepare of 8 cells holds 4
    wants and counts 4 declined. A demand read of cells 4 and 5 is recorded
    past the bound (6 held, none more declined), and a Prepare of cells 6
    and 7 is declined while the count is above the bound. Once the publishes
    return the count falls to 0, a Prepare of cells 6 and 7 is taken again
    (room freed and taken again), and every cell of the pack ends present.
    Catches: wants that grow past the bound; a decline that is not counted;
    a demand want refused; a count that does not fall as cells land or that
    leaves room unused after they did."""
    var rig = _gated(4)
    var pack = _pack_on(rig, "wants/eight", 8, 1)

    _ask(rig, pack, 0, 8, Class.PREPARE)
    _counts(rig, 4, 4, 4, 1)

    _ask(rig, pack, 4, 2, Class.DEMAND)
    _counts(rig, 6, 4, 4, 1)

    _ask(rig, pack, 6, 2, Class.PREPARE)
    _counts(rig, 6, 4, 6, 1)

    rig.publishes.open()
    rig.run()
    var stats = rig.stats()
    assert_equal(stats.cells_published, 6)
    assert_equal(stats.wants_held, 0)
    assert_equal(stats.wants_declined, 6)

    _ask(rig, pack, 6, 2, Class.PREPARE)
    assert_equal(rig.stats().wants_held, 2)
    rig.run()
    stats = rig.stats()
    assert_equal(stats.cells_published, 8)
    assert_equal(stats.wants_held, 0)
    assert_equal(stats.wants_declined, 6)
    var states = rig.cells(pack)
    for i in range(len(states)):
        assert_true(states[i] == CellState.PRESENT)


def test_the_bound_is_reached_without_a_decline_and_one_past_it_is_declined() raises:
    """At the bound exactly (4 wants of a bound of 4) nothing is declined;
    the fifth cell is, once. A cell wanted already is not counted again,
    whether a Prepare asks it again or a demand read raises it, and neither
    is declined.
    Catches: a decline at the bound itself; a cell wanted twice counted
    twice."""
    var rig = _gated(4)
    var pack = _pack_on(rig, "wants/boundary", 8, 2)

    _ask(rig, pack, 0, 4, Class.PREPARE)
    _counts(rig, 4, 4, 0, 1)

    _ask(rig, pack, 4, 1, Class.PREPARE)
    _counts(rig, 4, 4, 1, 1)

    _ask(rig, pack, 0, 4, Class.PREPARE)
    _counts(rig, 4, 4, 1, 1)

    _ask(rig, pack, 0, 1, Class.DEMAND)
    _counts(rig, 4, 4, 1, 1)

    rig.publishes.open()
    rig.run()
    var stats = rig.stats()
    assert_equal(stats.cells_published, 4)
    assert_equal(stats.wants_held, 0)


def test_a_pack_declined_whole_asks_no_locate_and_is_read_when_wanted() raises:
    """A Prepare of a pack the bound declined whole leaves no fill and asks
    no LOCATE for the pack: its cells are read when first opened, and a read
    of them is served.
    Catches: a declined hint that still asks LOCATE for its pack."""
    var rig = _gated(2)
    var held = _pack_on(rig, "wants/held", 2, 3)
    var declined = _pack_on(rig, "wants/declined", 2, 4)

    _ask(rig, held, 0, 2, Class.PREPARE)
    _ask(rig, declined, 0, 2, Class.PREPARE)
    _counts(rig, 2, 2, 2, 1)
    rig.run()
    var located = rig.upstream.locates()
    for i in range(len(located)):
        assert_true(located[i] != declined.key())

    rig.publishes.open()
    rig.run()
    var stats = rig.stats()
    assert_equal(stats.cells_published, 2)
    assert_equal(stats.wants_held, 0)
    _ask(rig, declined, 0, 2, Class.DEMAND)
    rig.run()
    stats = rig.stats()
    assert_equal(stats.cells_published, 4)
    assert_equal(stats.wants_held, 0)
    assert_equal(stats.wants_declined, 2)
    assert_true(rig.entry_bytes(declined, 0, 2 * MIB) == declined.bytes())


def main() raises:
    test_the_default_bound_is_4_194_304_cells()
    print("test_the_default_bound_is_4_194_304_cells: PASS")
    test_a_prepare_past_the_bound_is_declined_and_a_read_is_not()
    print("test_a_prepare_past_the_bound_is_declined_and_a_read_is_not: PASS")
    test_the_bound_is_reached_without_a_decline_and_one_past_it_is_declined()
    print("test_the_bound_is_reached_without_a_decline_and_one_past_it_is_declined: PASS")
    test_a_pack_declined_whole_asks_no_locate_and_is_read_when_wanted()
    print("test_a_pack_declined_whole_asks_no_locate_and_is_read_when_wanted: PASS")
