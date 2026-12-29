# =============================================================================
# test_edges.mojo: the edges of `ensure` and `wait` and of the engine's own
# surface, end to end on the Rig: ranges that are empty, start past the pack
# or end past it, a pack of no bytes, a cell the evictor owns, a publish that
# fails for one cell, a fill nobody wants, the counters of a finished fill,
# and the signals the routing reads.
#
# Ports crates/tierstore-fetch/tests/edges.rs. Left out, as Rust-specific:
#   the_debug_of_the_engine_and_its_parts_prints_only_their_names (the
#     `Debug` printing of a Rust struct),
#   dropping_the_engine_stops_its_loops_and_releases_its_parts (the Drop of
#     the engine's tokio class loops and its `Arc` counts).
# Time moves only by `rig.advance`.
# =============================================================================

from std.testing import assert_equal, assert_true

from tierstore_cache import CellRun, CellState, Transition
from tierstore_fetch import (
    ByteRange,
    Class,
    ClientId,
    DRIVE_DOWN,
    DRIVE_UP,
    DriveSignals,
    GET_GRID_PART,
    Rank,
    Source,
    TIMER_EVICT_POLL,
    WaitOutcome,
)
from tierstore_fetch.testing import (
    MIB,
    Pack,
    Rig,
    Script,
    TestGate,
    all_cells,
    generation,
    hot,
    hot_dev,
    location,
)

comptime CLIENT = ClientId(1)


def _pack_in(rig: Rig, key: String, size: UInt64) raises -> Pack:
    """A pack of `size` bytes held by node 1 under `key`."""
    var pack = Pack.new(key, size, 3)
    rig.add_hot(pack)
    return pack^


def _ranges(*pairs: UInt64) raises -> List[ByteRange]:
    var out = List[ByteRange]()
    var i = 0
    while i + 1 < len(pairs):
        out.append(ByteRange(pairs[i], pairs[i + 1]))
        i += 2
    return out^


def _present(count: Int) raises -> List[CellState]:
    var out = List[CellState]()
    for _ in range(count):
        out.append(CellState.PRESENT)
    return out^


def test_a_wait_on_an_empty_range_is_ready_without_a_fill() raises:
    """A wait on an empty range is ready at once: no fill starts, nothing is
    located or fetched.
    Catches: an empty range that starts a fill."""
    var rig = Rig.default_rig()
    var pack = _pack_in(rig, "empty-range", 3 * MIB)
    var id = rig.wait(pack, pack.range(MIB, 0), CLIENT)
    rig.run()
    assert_equal(rig.outcome(id).value(), WaitOutcome.ready())
    rig.engine.end_wait(id)
    var stats = rig.stats()
    assert_equal(stats.fills, 0)
    assert_equal(stats.locates, 0)
    assert_equal(stats.total_gets(), 0)


def test_a_wait_on_a_range_starting_past_the_pack_is_eio_on_its_first_cell() raises:
    """A wait on a range that starts at or past the end of the pack is an
    error naming the cell the range starts in, and it neither starts a fill
    nor fetches.
    Catches: a range past the pack that waits forever or is reported ready."""
    var rig = Rig.default_rig()
    var pack = _pack_in(rig, "past-the-pack", 3 * MIB)
    var at_end = rig.wait(pack, pack.range(3 * MIB, 1), CLIENT)
    var beyond = rig.wait(pack, pack.range(7 * MIB + 5, MIB), CLIENT)
    rig.run()
    assert_equal(rig.outcome(at_end).value(), WaitOutcome.eio(3))
    assert_equal(rig.outcome(beyond).value(), WaitOutcome.eio(7))
    rig.engine.end_wait(at_end)
    rig.engine.end_wait(beyond)
    var stats = rig.stats()
    assert_equal(stats.fills, 0)
    assert_equal(stats.total_gets(), 0)


def test_a_wait_on_a_range_ending_past_the_pack_is_clipped_to_the_pack() raises:
    """A wait on a range that runs past the end of the pack is clipped to the
    pack: it is ready when the cells inside the pack are, and only those
    cells are fetched.
    Catches: a range that runs past the end of the pack and is not clipped."""
    var rig = Rig.default_rig()
    var pack = _pack_in(rig, "clipped", 3 * MIB)
    var outcome = rig.read(pack, pack.range(2 * MIB, 10 * MIB), CLIENT)
    assert_equal(outcome, WaitOutcome.ready())
    assert_true(rig.get_ranges(pack) == _ranges(2 * MIB, MIB))
    var want = List[CellState]()
    want.append(CellState.ABSENT)
    want.append(CellState.ABSENT)
    want.append(CellState.PRESENT)
    assert_true(rig.cells(pack) == want)
    assert_true(rig.entry_bytes(pack, 2 * MIB, MIB) == pack.slice(2 * MIB, MIB))


def test_a_pack_of_no_bytes_has_no_cell_to_wait_for_or_fetch() raises:
    """A pack of no bytes has no cell: an empty wait is ready, a wait for
    byte 0 is an error on cell 0, and asking for a cell of it fetches
    nothing.
    Catches: a pack of no bytes that fetches a cell or is reported ready for
    a byte it does not have."""
    var rig = Rig.default_rig()
    var pack = _pack_in(rig, "no-bytes", 0)
    var empty = rig.wait(pack, pack.range(0, 0), CLIENT)
    var first = rig.wait(pack, pack.range(0, 1), CLIENT)
    var runs = List[CellRun]()
    runs.append(CellRun(0, 1))
    rig.ensure(pack, runs^, Class.PREPARE, CLIENT, Rank(0))
    rig.run()
    assert_equal(rig.stats().locates, 1)
    assert_equal(rig.outcome(empty).value(), WaitOutcome.ready())
    assert_equal(rig.outcome(first).value(), WaitOutcome.eio(0))
    rig.engine.end_wait(empty)
    rig.engine.end_wait(first)
    assert_equal(rig.stats().total_gets(), 0)


def test_a_wait_on_an_evicting_cell_polls_and_is_ready_after_the_eviction_aborts() raises:
    """A cell the evictor owns is not fetched: the waiter polls (one poll
    timer armed), and when the evictor aborts, the cell is present again and
    the wait is ready after the poll interval, with no second GET.
    Catches: a wait that spins on or fetches a cell the evictor owns, or
    never sees it come back."""
    var rig = Rig.default_rig()
    var pack = _pack_in(rig, "evict-abort", 3 * MIB)
    assert_equal(rig.read(pack, pack.all(), CLIENT), WaitOutcome.ready())
    var entry = rig.entry(pack)
    assert_true(entry.evict(1, Transition.BEGIN_EVICT))
    var id = rig.wait(pack, pack.range(MIB, MIB), CLIENT)
    rig.run()
    var stats = rig.stats()
    assert_equal(stats.armed(TIMER_EVICT_POLL), 1)
    assert_equal(stats.total_gets(), 1)
    assert_true(entry.evict(1, Transition.ABORT_EVICT))
    rig.advance(50)
    assert_equal(rig.outcome(id).value(), WaitOutcome.ready())
    rig.engine.end_wait(id)
    assert_equal(rig.stats().total_gets(), 1)
    assert_true(rig.get_ranges(pack) == _ranges(0, 3 * MIB))


def test_a_wait_on_a_cell_whose_eviction_finishes_fetches_the_cell_again() raises:
    """A cell the evictor finishes with is absent again: the waiter that was
    polling it fetches that one cell again and is ready.
    Catches: an evicted cell that is not fetched again."""
    var rig = Rig.default_rig()
    var pack = _pack_in(rig, "evict-finish", 3 * MIB)
    assert_equal(rig.read(pack, pack.all(), CLIENT), WaitOutcome.ready())
    var entry = rig.entry(pack)
    assert_true(entry.evict(1, Transition.BEGIN_EVICT))
    var id = rig.wait(pack, pack.range(MIB, MIB), CLIENT)
    rig.run()
    assert_equal(rig.stats().armed(TIMER_EVICT_POLL), 1)
    assert_true(entry.evict(1, Transition.FINISH_EVICT))
    rig.advance(50)
    assert_equal(rig.outcome(id).value(), WaitOutcome.ready())
    rig.engine.end_wait(id)
    assert_true(rig.get_ranges(pack) == _ranges(0, 3 * MIB, MIB, MIB))
    assert_true(rig.cells(pack) == _present(3))


def test_the_counters_of_a_finished_fill_agree_with_the_size_of_the_pack() raises:
    """After a successful fill the counters say what happened: every byte of
    the pack (the last cell short) fetched and published once, nothing
    wasted, nothing failed.
    Catches: counters that disagree with the bytes of the pack."""
    var size = 3 * MIB + 100
    var rig = Rig.default_rig()
    var pack = _pack_in(rig, "counters", size)
    assert_equal(rig.read(pack, pack.all(), CLIENT), WaitOutcome.ready())
    var stats = rig.stats()
    assert_equal(stats.cells_published, 4)
    assert_equal(stats.bytes_fetched, size)
    assert_equal(stats.bytes_published, size)
    assert_equal(stats.bytes_wasted, 0)
    assert_equal(stats.fills, 1)
    assert_equal(stats.locates, 1)
    assert_equal(stats.fills_failed, 0)
    assert_equal(stats.packs_lost, 0)
    assert_equal(stats.gets(GET_GRID_PART), 1)
    assert_true(rig.entry_bytes(pack, 0, size) == pack.bytes())


def test_observed_signals_change_which_copy_serves_a_part() raises:
    """What `observe_signals` says about a device reaches the copy choice: a
    copy reported `down` is passed over for the other, and chosen again once
    it reports `up`.
    Catches: signals that do not reach the copy choice."""
    var rig = Rig.default_rig()
    var first = Pack.new("signals-a", MIB, 4)
    var second = Pack.new("signals-b", MIB, 5)
    var packs = List[Pack]()
    packs.append(first.copy())
    packs.append(second.copy())
    for i in range(2):
        var size = packs[i].size()
        var sources = List[Source]()
        sources.append(hot(1, size))
        sources.append(hot(2, size))
        rig.upstream.add(packs[i], location(generation(1), size, sources^))
    rig.engine.observe_signals(hot_dev(1), DriveSignals.state(DRIVE_DOWN))
    assert_equal(rig.read(first, first.all(), CLIENT), WaitOutcome.ready())
    rig.engine.observe_signals(hot_dev(1), DriveSignals.state(DRIVE_UP))
    assert_equal(rig.read(second, second.all(), CLIENT), WaitOutcome.ready())
    var gets = rig.upstream.gets()
    assert_equal(len(gets), 2)
    assert_true(gets[0].source.device == hot_dev(2))
    assert_true(gets[1].source.device == hot_dev(1))


def test_a_failed_publish_fails_its_cell_and_leaves_the_others_ready() raises:
    """A publish that fails for one cell (its claim was taken from under the
    op) fails that cell for its waiter with EIO; the cells around it are
    published and their waiters are ready.
    Catches: a failed publish that fails the cells around it or leaves its
    waiter hanging."""
    var rig = Rig.default_rig()
    var pack = _pack_in(rig, "publish-fails", 3 * MIB)
    var gate = TestGate()
    rig.upstream.script(hot_dev(1), Script.gated(gate))
    rig.ensure(pack, all_cells(pack), Class.PREPARE, CLIENT, Rank(0))
    var first = rig.wait(pack, pack.range(0, MIB), CLIENT)
    var second = rig.wait(pack, pack.range(MIB, MIB), CLIENT)
    var third = rig.wait(pack, pack.range(2 * MIB, MIB), CLIENT)
    rig.run()
    assert_equal(rig.stats().total_gets(), 1)
    var entry = rig.entry(pack)
    entry.abandon(1)
    gate.add(1)
    rig.run()
    assert_equal(rig.outcome(first).value(), WaitOutcome.ready())
    assert_equal(rig.outcome(second).value(), WaitOutcome.eio(1))
    assert_equal(rig.outcome(third).value(), WaitOutcome.ready())
    rig.engine.end_wait(first)
    rig.engine.end_wait(second)
    rig.engine.end_wait(third)
    var stats = rig.stats()
    assert_equal(stats.cells_published, 2)
    assert_equal(stats.bytes_wasted, MIB)
    var want = List[CellState]()
    want.append(CellState.PRESENT)
    want.append(CellState.ABSENT)
    want.append(CellState.PRESENT)
    assert_true(rig.cells(pack) == want)


def test_a_fill_with_nothing_wanted_is_forgotten_and_a_later_wait_starts_a_new_one() raises:
    """A fill with nothing wanted (an `ensure` with no runs) and no waiter is
    forgotten once it has located the pack: it fetches nothing, and a later
    wait starts a new fill.
    Catches: a fill with nothing wanted that stays in the table."""
    var rig = Rig.default_rig()
    var pack = _pack_in(rig, "forgotten", 2 * MIB)
    rig.ensure(pack, List[CellRun](), Class.BACKGROUND, CLIENT, Rank(0))
    rig.run()
    var stats = rig.stats()
    assert_equal(stats.locates, 1)
    assert_equal(stats.fills, 1)
    assert_equal(stats.total_gets(), 0)
    assert_equal(rig.read(pack, pack.all(), CLIENT), WaitOutcome.ready())
    stats = rig.stats()
    assert_equal(stats.fills, 2)
    assert_equal(stats.locates, 2)
    assert_equal(stats.gets(GET_GRID_PART), 1)


def main() raises:
    test_a_wait_on_an_empty_range_is_ready_without_a_fill()
    print("test_a_wait_on_an_empty_range_is_ready_without_a_fill: PASS")
    test_a_wait_on_a_range_starting_past_the_pack_is_eio_on_its_first_cell()
    print("test_a_wait_on_a_range_starting_past_the_pack_is_eio_on_its_first_cell: PASS")
    test_a_wait_on_a_range_ending_past_the_pack_is_clipped_to_the_pack()
    print("test_a_wait_on_a_range_ending_past_the_pack_is_clipped_to_the_pack: PASS")
    test_a_pack_of_no_bytes_has_no_cell_to_wait_for_or_fetch()
    print("test_a_pack_of_no_bytes_has_no_cell_to_wait_for_or_fetch: PASS")
    test_a_wait_on_an_evicting_cell_polls_and_is_ready_after_the_eviction_aborts()
    print("test_a_wait_on_an_evicting_cell_polls_and_is_ready_after_the_eviction_aborts: PASS")
    test_a_wait_on_a_cell_whose_eviction_finishes_fetches_the_cell_again()
    print("test_a_wait_on_a_cell_whose_eviction_finishes_fetches_the_cell_again: PASS")
    test_the_counters_of_a_finished_fill_agree_with_the_size_of_the_pack()
    print("test_the_counters_of_a_finished_fill_agree_with_the_size_of_the_pack: PASS")
    test_observed_signals_change_which_copy_serves_a_part()
    print("test_observed_signals_change_which_copy_serves_a_part: PASS")
    test_a_failed_publish_fails_its_cell_and_leaves_the_others_ready()
    print("test_a_failed_publish_fails_its_cell_and_leaves_the_others_ready: PASS")
    test_a_fill_with_nothing_wanted_is_forgotten_and_a_later_wait_starts_a_new_one()
    print("test_a_fill_with_nothing_wanted_is_forgotten_and_a_later_wait_starts_a_new_one: PASS")
