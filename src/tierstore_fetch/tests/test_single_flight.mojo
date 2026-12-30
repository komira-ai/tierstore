# =============================================================================
# test_single_flight.mojo: single flight per pack, cell claims, demand
# sub-ranges and a fill's hold of its entry, driven through the engine on the
# test Rig.
#
# The cases are the Rust release's crates/tierstore-fetch/tests/single_flight.rs,
# one for one (all 22; none is left out):
#   concurrent_readers_and_an_ensure_on_one_pack_start_one_fill_and_fetch_every_cell_once,
#   readers_on_overlapping_spans_fetch_the_union_of_their_cells_once,
#   ensure_is_idempotent_and_returns_before_any_get,
#   a_wait_after_an_ensure_attaches_to_the_same_fill,
#   a_demand_for_one_cell_of_a_part_not_started_is_fetched_alone_and_the_part_skips_it,
#   a_demand_for_a_middle_cell_splits_the_part_into_the_runs_around_it,
#   a_demand_of_sub_range_max_cells_cells_is_a_sub_range_of_exactly_those_cells,
#   a_demand_wider_than_sub_range_max_cells_promotes_the_part_to_demand_class,
#   a_demand_inside_a_started_part_issues_no_get_and_is_served_when_the_cell_lands,
#   gets_carry_the_class_client_and_rank_of_the_want,
#   parts_released_in_reverse_order_serve_each_read_when_its_own_part_lands,
#   a_read_at_the_end_of_a_large_pack_waits_only_for_its_own_cells,
#   a_fill_no_session_holds_keeps_its_entry_until_the_engine_forgets_it,
#   the_end_of_a_fill_keeps_the_holds_of_the_entrys_other_holders,
#   a_lost_fill_lets_go_of_its_entry_as_it_is_lost,
#   a_fill_lost_with_a_part_in_flight_holds_its_entry_until_the_part_ends,
#   a_wait_answered_ready_finds_the_entry_unheld_by_a_fill_nothing_else_wants,
#   a_wait_answered_eio_finds_the_entry_unheld_by_a_fill_nothing_else_wants,
#   a_wait_answered_while_another_part_fetches_finds_the_entry_held_by_the_fill,
#   a_wait_answered_eio_for_no_copy_finds_the_entry_unheld,
#   a_wait_answered_lost_by_the_locate_of_a_404_finds_the_entry_unheld,
#   a_wait_on_a_cell_written_before_its_publish_returned_is_answered_after_the_op.
#
# The Rust `rig.until(pred)` is `rig.run()` and then the assertion of the
# predicate: `run()` returns only once nothing more can happen. A joined or
# spawned wait is a ticket (`rig.wait`) whose outcome is read after `run()`.
# The Rust waiter task that looks at the entry as it is answered is
# `_answered`: the answer and what the entry shows once the engine has
# settled.
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true

from tierstore_cache import CellRun, CellState, HolderId
from tierstore_fetch import (
    ByteRange,
    Class,
    ClientId,
    EngineConfig,
    GET_DEMAND_SUB,
    GET_GRID_PART,
    GetRequest,
    Located,
    Location,
    PlanInput,
    Rank,
    Source,
    TIMER_LOST_TTL,
    UpstreamError,
    WaitId,
    WaitOutcome,
    plan,
)
from tierstore_fetch.testing import (
    MIB,
    Pack,
    Rig,
    Script,
    SendStep,
    TestGate,
    all_cells,
    cold,
    disjoint,
    drive,
    generation,
    hot,
    hot_dev,
    location,
    sorted_ranges,
    total_len,
)

comptime HELD_CLIENT = ClientId(7)
"""The client of the fills of the tests of holds."""


# ---- Helpers ----


def _hot_location(pack: Pack) raises -> Located:
    var sources = List[Source]()
    sources.append(hot(1, pack.size()))
    return Located.found(location(generation(1), pack.size(), sources^))


def _two_extents(pack: Pack) raises -> Location:
    var sources = List[Source]()
    sources.append(cold(1, 1, 0, 2 * MIB))
    sources.append(cold(2, 2, 2 * MIB, 2 * MIB))
    return location(generation(1), pack.size(), sources^)


def _present(mut rig: Rig, pack: Pack) raises -> List[Bool]:
    """Which cells of `pack` are present."""
    var states = rig.cells(pack)
    var out = List[Bool]()
    for i in range(len(states)):
        out.append(states[i] == CellState.PRESENT)
    return out^


def _only(cells: Int, first: Int, end: Int) raises -> List[Bool]:
    """A `present` list with exactly the cells `first` to `end - 1` set."""
    var out = List[Bool]()
    for c in range(cells):
        out.append(c >= first and c < end)
    return out^


def _get_at(rig: Rig, offset: UInt64) raises -> GetRequest:
    """The GET answered at `offset`."""
    var gets = rig.upstream.gets()
    for i in range(len(gets)):
        if gets[i].range.offset == offset:
            return gets[i].copy()
    raise Error(String("no GET at offset ", offset))


def _ready(mut rig: Rig, id: WaitId) raises:
    """Asserts wait `id` is answered ready, and ends it."""
    var got = rig.outcome(id)
    assert_true(Bool(got), "the wait is not answered")
    assert_true(got.value() == WaitOutcome.ready())
    rig.engine.end_wait(id)


def _gated_rig(pack: Pack, gate: TestGate) raises -> Rig:
    """A rig whose upstream holds `pack` on one hot replica, every GET held
    at `gate`."""
    var rig = Rig.default_rig()
    rig.add_hot(pack)
    rig.upstream.script(hot_dev(1), Script.gated(gate))
    return rig^


def _ensure_held(mut rig: Rig, pack: Pack) raises:
    """Every cell of `pack`, ensured at class prepare."""
    rig.ensure(pack, all_cells(pack), Class.PREPARE, HELD_CLIENT, Rank(0))


struct _Seen(Copyable, Movable):
    """What a waiter saw as it was answered: its outcome, the holders of the
    entry, and whether the entry could be removed."""

    var outcome: WaitOutcome
    var holders: Int
    var removed: Bool

    def __init__(out self, outcome: WaitOutcome, holders: Int, removed: Bool):
        self.outcome = outcome
        self.holders = holders
        self.removed = removed


def _answered(mut rig: Rig, pack: Pack, range: ByteRange) raises -> _Seen:
    """A wait of `pack` on `range`, run to its answer; what the entry then
    shows: the holders, and whether it can be removed."""
    var id = rig.wait(pack, range, HELD_CLIENT)
    rig.run()
    var got = rig.outcome(id)
    assert_true(Bool(got), "the wait is not answered")
    var entry = rig.entry(pack)
    var holders = entry.holders()
    var removed = rig.store.remove(pack.id())
    rig.engine.end_wait(id)
    return _Seen(got.value(), holders, removed)


def _assert_seen(seen: _Seen, outcome: WaitOutcome, holders: Int, removed: Bool) raises:
    assert_true(seen.outcome == outcome)
    assert_equal(seen.holders, holders)
    assert_equal(seen.removed, removed)


# ---- Single flight and cell claims ----


def test_concurrent_readers_and_an_ensure_on_one_pack_start_one_fill_and_fetch_every_cell_once() raises:
    """Concurrent waits and an ensure on one pack: one fill, one LOCATE, every
    cell fetched once. Catches: a second fill or LOCATE for a pack already in
    flight, or a cell fetched twice or a GET range overlapping another."""
    var pack = Pack.new("many-readers", 12 * MIB, 3)
    var rig = Rig.for_pack(pack, 64, EngineConfig())
    rig.ensure(pack, all_cells(pack), Class.PREPARE, ClientId(1), Rank(0))
    # Reader spans in MiB: disjoint ones, an overlapping one and the whole pack.
    var spans: List[Tuple[Int, Int]] = [(0, 2), (2, 2), (4, 2), (6, 2), (8, 2), (10, 2), (3, 4), (0, 12)]
    var ids = List[WaitId]()
    for i in range(len(spans)):
        ids.append(rig.wait(pack, pack.range(UInt64(spans[i][0]) * MIB, UInt64(spans[i][1]) * MIB), ClientId(2)))
    rig.run()
    for i in range(len(ids)):
        _ready(rig, ids[i])
    var stats = rig.stats()
    assert_equal(stats.fills, 1)
    assert_equal(stats.locates, 1)
    assert_equal(len(rig.upstream.locates()), 1)
    var ranges = sorted_ranges(rig.get_ranges(pack))
    assert_true(disjoint(ranges), "GET ranges overlap")
    assert_equal(total_len(ranges), 12 * MIB)
    assert_true(rig.entry_bytes(pack, 0, 12 * MIB) == pack.bytes())
    assert_equal(stats.cells_published, 12)
    assert_equal(stats.bytes_fetched, 12 * MIB)
    assert_equal(stats.bytes_published, 12 * MIB)


def test_readers_on_overlapping_spans_fetch_the_union_of_their_cells_once() raises:
    """Readers alone fetch the union of their cells once and leave the other
    cells absent. Catches: a cell of the union fetched twice, or a cell
    outside every reader's range fetched."""
    var pack = Pack.new("union", 16 * MIB, 4)
    var rig = Rig.for_pack(pack, 64, EngineConfig())
    # Reader `i` reads cells `i..i + 4`: together cells 0..11.
    var ids = List[WaitId]()
    for i in range(8):
        ids.append(rig.wait(pack, pack.range(UInt64(i) * MIB, 4 * MIB), ClientId(UInt64(i))))
    rig.run()
    for i in range(len(ids)):
        _ready(rig, ids[i])
    var stats = rig.stats()
    assert_equal(stats.fills, 1)
    assert_equal(stats.locates, 1)
    var ranges = sorted_ranges(rig.get_ranges(pack))
    assert_true(disjoint(ranges), "GET ranges overlap")
    assert_equal(total_len(ranges), 11 * MIB)
    assert_true(rig.entry_bytes(pack, 0, 11 * MIB) == pack.slice(0, 11 * MIB))
    assert_true(_present(rig, pack) == _only(16, 0, 11))
    assert_equal(stats.bytes_fetched, 11 * MIB)
    assert_equal(stats.bytes_published, 11 * MIB)


def test_ensure_is_idempotent_and_returns_before_any_get() raises:
    """`ensure` returns at once, and repeating it (also for a subset, or at
    another class) never starts a second fill. Catches: an ensure that
    fetches before it returns, or a repeated ensure that starts another
    fill."""
    var pack = Pack.new("idempotent", 16 * MIB, 5)
    var rig = Rig.for_pack(pack, 64, EngineConfig())
    var whole = all_cells(pack)
    rig.ensure(pack, whole, Class.PREPARE, ClientId(1), Rank(0))
    assert_equal(rig.stats().fills, 1)
    assert_equal(len(rig.upstream.gets()), 0)
    rig.ensure(pack, whole, Class.PREPARE, ClientId(1), Rank(0))
    rig.ensure(pack, [CellRun(UInt32(4), UInt32(4))], Class.BACKGROUND, ClientId(2), Rank(7))
    assert_equal(rig.stats().fills, 1)
    var outcome = rig.read(pack, pack.all(), ClientId(1))
    assert_true(outcome == WaitOutcome.ready())
    var stats = rig.stats()
    assert_equal(stats.fills, 1)
    assert_equal(stats.locates, 1)
    var ranges = sorted_ranges(rig.get_ranges(pack))
    assert_true(disjoint(ranges), "GET ranges overlap")
    assert_equal(total_len(ranges), 16 * MIB)
    assert_equal(stats.bytes_fetched, 16 * MIB)


def test_a_wait_after_an_ensure_attaches_to_the_same_fill() raises:
    """A wait after an ensure joins that fill: it is served by it and the rest
    of the ensure goes on. Catches: a wait that starts a fill of its own beside
    the ensure's, or one that stops the rest of the ensure."""
    var pack = Pack.new("attach", 16 * MIB, 6)
    var rig = Rig.for_pack(pack, 64, EngineConfig())
    rig.ensure(pack, all_cells(pack), Class.PREPARE, ClientId(1), Rank(0))
    var id = rig.wait(pack, pack.range(9 * MIB, 2 * MIB), ClientId(2))
    rig.run()
    _ready(rig, id)
    assert_equal(rig.stats().fills, 1)
    assert_equal(rig.stats().bytes_published, 16 * MIB)
    var stats = rig.stats()
    assert_equal(stats.fills, 1)
    assert_equal(stats.locates, 1)
    assert_true(rig.entry_bytes(pack, 0, 16 * MIB) == pack.bytes())
    assert_equal(stats.bytes_fetched, 16 * MIB)


# ---- Demand sub-ranges ----


def test_a_demand_for_one_cell_of_a_part_not_started_is_fetched_alone_and_the_part_skips_it() raises:
    """A demand for the first cell of a part that has not started: a one-cell
    demand GET, and the part then fetches only the cells after it. Catches: a
    part that re-fetches the cell a demand sub-range claimed, or a sub-range
    that does not carry the demand's class and client."""
    var pack = Pack.new("sub-edge", 16 * MIB, 7)
    var config = EngineConfig()
    config.acquire_slots = 1
    var rig = Rig.for_pack(pack, 2, config)
    # The plan of a 16 MiB pack first touched at cell 0 for 16 cells: cells 0..4 and 4..16.
    rig.ensure(pack, all_cells(pack), Class.PREPARE, ClientId(7), Rank(3))
    var id = rig.wait(pack, pack.range(4 * MIB, MIB), ClientId(9))
    rig.run()
    _ready(rig, id)
    var stats = rig.stats()
    assert_equal(stats.bytes_published, 16 * MIB)
    assert_equal(stats.gets(GET_DEMAND_SUB), 1)
    assert_equal(stats.gets(GET_GRID_PART), 2)
    assert_equal(stats.total_gets(), 3)
    var ranges = sorted_ranges(rig.get_ranges(pack))
    assert_equal(len(ranges), 3)
    assert_true(ranges[0] == ByteRange(0, 4 * MIB))
    assert_true(ranges[1] == ByteRange(4 * MIB, MIB))
    assert_true(ranges[2] == ByteRange(5 * MIB, 11 * MIB))
    var sub = _get_at(rig, 4 * MIB)
    assert_true(sub.class_ == Class.DEMAND)
    assert_true(sub.client == ClientId(9))
    assert_equal(stats.bytes_fetched, 16 * MIB)
    assert_equal(stats.bytes_published, 16 * MIB)
    assert_true(rig.entry_bytes(pack, 0, 16 * MIB) == pack.bytes())


def test_a_demand_for_a_middle_cell_splits_the_part_into_the_runs_around_it() raises:
    """A demand for a cell in the middle of a part not started: the part later
    fetches the runs of cells before and after it. Catches: a part that
    fetches the middle cell again, or that drops a run around it."""
    var pack = Pack.new("sub-middle", 16 * MIB, 8)
    var config = EngineConfig()
    config.acquire_slots = 1
    var rig = Rig.for_pack(pack, 2, config)
    rig.ensure(pack, all_cells(pack), Class.PREPARE, ClientId(7), Rank(3))
    var id = rig.wait(pack, pack.range(10 * MIB, MIB), ClientId(9))
    rig.run()
    _ready(rig, id)
    var stats = rig.stats()
    assert_equal(stats.bytes_published, 16 * MIB)
    assert_equal(stats.gets(GET_DEMAND_SUB), 1)
    assert_equal(stats.gets(GET_GRID_PART), 3)
    var ranges = sorted_ranges(rig.get_ranges(pack))
    assert_equal(len(ranges), 4)
    assert_true(ranges[0] == ByteRange(0, 4 * MIB))
    assert_true(ranges[1] == ByteRange(4 * MIB, 6 * MIB))
    assert_true(ranges[2] == ByteRange(10 * MIB, MIB))
    assert_true(ranges[3] == ByteRange(11 * MIB, 5 * MIB))
    assert_equal(stats.bytes_fetched, 16 * MIB)
    assert_equal(stats.bytes_published, 16 * MIB)
    assert_true(rig.entry_bytes(pack, 0, 16 * MIB) == pack.bytes())


def test_a_demand_of_sub_range_max_cells_cells_is_a_sub_range_of_exactly_those_cells() raises:
    """A demand of exactly `sub_range_max_cells` cells is still a sub-range of
    exactly those cells. Catches: a boundary that promotes the whole part
    for a demand of the largest sub-range size, or a sub-range of other
    length."""
    var pack = Pack.new("sub-max", 16 * MIB, 9)
    var rig = Rig.for_pack(pack, 64, EngineConfig())
    assert_equal(EngineConfig().sub_range_max_cells, 4)
    rig.ensure(pack, all_cells(pack), Class.PREPARE, ClientId(7), Rank(0))
    var id = rig.wait(pack, pack.range(6 * MIB, 4 * MIB), ClientId(9))
    rig.run()
    _ready(rig, id)
    var stats = rig.stats()
    assert_equal(stats.bytes_published, 16 * MIB)
    assert_equal(stats.gets(GET_DEMAND_SUB), 1)
    var sub = _get_at(rig, 6 * MIB)
    assert_equal(sub.range.len, 4 * MIB)
    assert_true(sub.class_ == Class.DEMAND)
    assert_equal(stats.bytes_fetched, 16 * MIB)


def test_a_demand_wider_than_sub_range_max_cells_promotes_the_part_to_demand_class() raises:
    """A demand wider than `sub_range_max_cells` promotes the whole part to
    demand class. Catches: a sub-range for a wide demand, or a part that
    keeps its prepare class under a demand."""
    var pack = Pack.new("promote", 16 * MIB, 10)
    var rig = Rig.for_pack(pack, 64, EngineConfig())
    rig.ensure(pack, all_cells(pack), Class.PREPARE, ClientId(7), Rank(0))
    # Five cells inside the part of cells 4..16.
    var id = rig.wait(pack, pack.range(6 * MIB, 5 * MIB), ClientId(9))
    rig.run()
    _ready(rig, id)
    var stats = rig.stats()
    assert_equal(stats.bytes_published, 16 * MIB)
    assert_equal(stats.gets(GET_DEMAND_SUB), 0)
    assert_equal(stats.gets(GET_GRID_PART), 2)
    var first = _get_at(rig, 0)
    assert_equal(first.range.len, 4 * MIB)
    assert_true(first.class_ == Class.PREPARE)
    var second = _get_at(rig, 4 * MIB)
    assert_equal(second.range.len, 12 * MIB)
    assert_true(second.class_ == Class.DEMAND)


def test_a_demand_inside_a_started_part_issues_no_get_and_is_served_when_the_cell_lands() raises:
    """A demand for a cell of a part already in flight adds no GET and is
    served when that cell lands, not when the next part does. Catches: an extra
    GET for a demand inside a part already in flight, or a read that waits
    for cells outside its range."""
    var pack = Pack.new("started", 16 * MIB, 11)
    var config = EngineConfig()
    config.acquire_slots = 1
    var rig = Rig.for_pack(pack, 1, config)
    var gates = List[TestGate]()
    gates.append(TestGate())
    gates.append(TestGate())
    for i in range(len(gates)):
        rig.upstream.script(hot_dev(1), Script.gated(gates[i]))
    rig.ensure(pack, all_cells(pack), Class.PREPARE, ClientId(7), Rank(0))
    # With one permit the part of cells 0..4 is the only GET, held at its gate.
    rig.run()
    assert_true(rig.stats().total_gets() >= 1)
    var id = rig.wait(pack, pack.range(2 * MIB, MIB), ClientId(9))
    gates[0].add(1)
    rig.run()
    _ready(rig, id)
    # The second part is still held: no cell after the first part is present.
    var cells = _present(rig, pack)
    assert_true(cells[2])
    for c in range(4, len(cells)):
        assert_false(cells[c])
    gates[1].add(1)
    rig.run()
    var stats = rig.stats()
    assert_equal(stats.bytes_published, 16 * MIB)
    assert_equal(stats.gets(GET_DEMAND_SUB), 0)
    assert_equal(stats.gets(GET_GRID_PART), 2)
    assert_equal(stats.total_gets(), 2)
    assert_equal(stats.bytes_fetched, 16 * MIB)
    assert_true(rig.entry_bytes(pack, 0, 16 * MIB) == pack.bytes())


def _headers_case(mut rig: Rig, class_: Class, client: UInt64, rank: UInt32, mut published_before: UInt64) raises:
    var pack = Pack.new(String("headers-", client), 8 * MIB, UInt8(client))
    rig.add_hot(pack)
    rig.ensure(pack, all_cells(pack), class_, ClientId(client), Rank(rank))
    rig.run()
    assert_equal(rig.stats().bytes_published, published_before + 8 * MIB)
    published_before += 8 * MIB
    var gets = rig.upstream.gets()
    var seen = 0
    for i in range(len(gets)):
        if gets[i].key == pack.key():
            seen += 1
            assert_true(gets[i].class_ == class_)
            assert_true(gets[i].client == ClientId(client))
            assert_true(gets[i].rank == Rank(rank))
    assert_equal(seen, 2)


def test_gets_carry_the_class_client_and_rank_of_the_want() raises:
    """Every GET carries the class, client and rank of the want that caused
    it. Catches: GETs that do not carry the class, client and rank of the
    want."""
    var rig = Rig.default_rig()
    var published_before = UInt64(0)
    _headers_case(rig, Class.PREPARE, 7, 3, published_before)
    _headers_case(rig, Class.BACKGROUND, 5, 9, published_before)
    _headers_case(rig, Class.DEMAND, 2, 1, published_before)


# ---- Parts released out of order ----


def test_parts_released_in_reverse_order_serve_each_read_when_its_own_part_lands() raises:
    """With every part held at a gate and released from the last to the first,
    each read is served once its own part lands and the parts before it are
    still absent. Catches: a read that waits for an earlier part, or cells of
    an earlier part that appear before it lands."""
    var pack = Pack.new("reverse", 16 * MIB, 12)
    var config = EngineConfig()
    config.small_pack_max = 0
    var rig = Rig.for_pack(pack, 64, config)
    rig.budget.set_part_size(4 * MIB)
    var pieces = plan(config, PlanInput(pack.size(), 4 * MIB, UInt32(0), UInt32(16)), List[UInt32]())
    assert_true(len(pieces) >= 3)
    var gates = List[TestGate]()
    for _ in range(len(pieces)):
        gates.append(TestGate())
    for i in range(len(gates)):
        rig.upstream.script(hot_dev(1), Script.gated(gates[i]))
    rig.ensure(pack, all_cells(pack), Class.PREPARE, ClientId(1), Rank(0))
    var parts = len(pieces)
    rig.run()
    assert_true(rig.stats().total_gets() >= UInt64(parts))
    # The script of a device is consumed in GET order, so GET `i` waits at gate `i`.
    var gets = rig.upstream.gets()
    var order = List[Int]()  # the GET indexes, ascending by offset
    for i in range(len(gets)):
        order.append(i)
    for i in range(1, len(order)):
        var j = i
        while j > 0 and gets[order[j - 1]].range.offset > gets[order[j]].range.offset:
            var t = order[j - 1]
            order[j - 1] = order[j]
            order[j] = t
            j -= 1
    assert_equal(len(order), parts)
    for k in range(len(order) - 1, -1, -1):
        var i = order[k]
        var offset = gets[i].range.offset
        gates[i].add(1)
        var id = rig.wait(pack, pack.range(offset, gets[i].range.len), ClientId(1))
        rig.run()
        _ready(rig, id)
        assert_true(_present(rig, pack) == _only(16, Int(offset // MIB), 16))
    assert_true(rig.entry_bytes(pack, 0, 16 * MIB) == pack.bytes())
    var stats = rig.stats()
    assert_true(stats.bytes_published >= 16 * MIB)
    assert_equal(stats.bytes_fetched, 16 * MIB)
    assert_equal(stats.bytes_published, 16 * MIB)


def test_a_read_at_the_end_of_a_large_pack_waits_only_for_its_own_cells() raises:
    """A read at the end of a large pack is served while every earlier part is
    still in flight. Catches: a read that waits for the cells before its own
    range, or earlier cells that appear before their part is released."""
    var size = 100 * MIB
    var pack = Pack.new("large-span", size, 13)
    var config = EngineConfig()
    var rig = Rig.for_pack(pack, 64, config)
    var pieces = plan(config, PlanInput(size, rig.budget.part_size(size), UInt32(0), UInt32(100)), List[UInt32]())
    var gates = List[TestGate]()
    for _ in range(len(pieces)):
        gates.append(TestGate())
    for i in range(len(gates)):
        rig.upstream.script(hot_dev(1), Script.gated(gates[i]))
    rig.ensure(pack, all_cells(pack), Class.PREPARE, ClientId(1), Rank(0))
    var parts = UInt64(len(pieces))
    rig.run()
    assert_true(rig.stats().total_gets() >= parts)
    var last = pieces[len(pieces) - 1]
    var gets = rig.upstream.gets()
    var held_at = -1
    for i in range(len(gets)):
        if gets[i].range.offset == UInt64(last.first) * MIB:
            held_at = i
            break
    assert_true(held_at >= 0, "no GET at the last part")
    gates[held_at].add(1)
    var id = rig.wait(pack, pack.range(size - MIB, MIB), ClientId(2))
    rig.run()
    _ready(rig, id)
    var cells = _present(rig, pack)
    assert_true(cells[99])
    for c in range(Int(last.first)):
        assert_false(cells[c])
    for i in range(len(gates)):
        gates[i].add(1)
    rig.run()
    assert_equal(rig.stats().bytes_published, size)
    assert_equal(rig.stats().bytes_fetched, size)


# ---- A fill's hold of its entry ----


def test_a_fill_no_session_holds_keeps_its_entry_until_the_engine_forgets_it() raises:
    """A Prepare's fill of a pack no session holds: while its part is in flight
    the entry has one holder and its removal is refused; once the fill is
    forgotten the entry has none, and it can be removed. Catches: a fill that
    takes no hold of its entry, or a hold the fill never gives back."""
    var pack = Pack.new("held/fill", 4 * MIB, 5)
    var gate = TestGate()
    var rig = _gated_rig(pack, gate)
    _ensure_held(rig, pack)
    rig.run()
    assert_true(rig.stats().total_gets() >= 1)

    var entry = rig.entry(pack)
    assert_equal(entry.holders(), 1)
    assert_false(rig.store.remove(pack.id()))
    assert_true(Bool(rig.store.get(pack.id())))

    gate.add(64)
    var outcome = rig.read(pack, pack.all(), HELD_CLIENT)
    assert_true(outcome == WaitOutcome.ready())
    rig.run()
    assert_equal(rig.stats().fills_held, 0)
    assert_equal(entry.holders(), 0)
    assert_true(rig.store.remove(pack.id()))


def test_the_end_of_a_fill_keeps_the_holds_of_the_entrys_other_holders() raises:
    """A fill's hold is its own: an entry a session held before the fill keeps
    that holder when the fill ends, and only the fill's hold goes. Catches: a
    fill that ends other holders' holds with its own."""
    var pack = Pack.new("held/shared", 4 * MIB, 6)
    var gate = TestGate()
    var rig = _gated_rig(pack, gate)
    var entry = rig.store.open(pack.id(), pack.size())
    entry.hold_as(HolderId(5))
    _ensure_held(rig, pack)
    rig.run()
    assert_true(rig.stats().total_gets() >= 1)
    assert_equal(entry.holders(), 2)

    gate.add(64)
    var outcome = rig.read(pack, pack.all(), HELD_CLIENT)
    assert_true(outcome == WaitOutcome.ready())
    rig.run()
    assert_equal(rig.stats().fills_held, 0)
    assert_equal(entry.holders(), 1)
    assert_false(rig.store.remove(pack.id()))
    assert_true(entry.release_as(HolderId(5)))
    assert_equal(entry.holders(), 0)


def test_a_lost_fill_lets_go_of_its_entry_as_it_is_lost() raises:
    """A lost fill lets go of its entry as it is lost, though the engine
    remembers the fill until `lost_ttl` forgets it: nothing more is fetched
    into the entry, so its waiters are told lost with the entry held by
    nobody, and the cache may remove it. Catches: a lost fill that keeps its
    entry held though nothing more is fetched into it."""
    # No copy anywhere: the upstream's LOCATE is a definitive miss.
    var pack = Pack.new("held/lost", 2 * MIB, 7)
    var rig = Rig.default_rig()
    var outcome = rig.read(pack, pack.all(), HELD_CLIENT)
    assert_true(outcome == WaitOutcome.lost())
    var entry = rig.entry(pack)
    assert_equal(entry.holders(), 0)
    rig.run()
    assert_equal(rig.stats().armed(TIMER_LOST_TTL), 1)
    assert_equal(rig.stats().fills_held, 1, "the lost fill is remembered")
    assert_true(rig.store.remove(pack.id()))

    rig.advance(60_000)
    assert_equal(rig.stats().fills_held, 0)


def test_a_fill_lost_with_a_part_in_flight_holds_its_entry_until_the_part_ends() raises:
    """A fill lost while a part of its earlier life is in flight (a second
    part's GET answered 404 and the LOCATE it asked again found nothing) keeps
    its entry held until that part ends, since the part may still publish into
    the entry; then it lets go, though the engine remembers the lost fill.
    Catches: a lost fill that lets go of its entry while a part of its earlier
    life may still publish into it."""
    var pack = Pack.new("held/lost-in-flight", 4 * MIB, 8)
    var rig = Rig.default_rig()
    rig.upstream.add(pack, _two_extents(pack))
    # The first part's body waits for the gate; the second part waits before it is sent.
    var gate = TestGate()
    rig.upstream.script(drive(1, 1), Script.gated(gate))
    var send = TestGate()
    var steps = List[SendStep]()
    steps.append(SendStep.hold(send))
    rig.upstream.script_sends(drive(2, 2), steps^)
    _ensure_held(rig, pack)
    rig.run()
    assert_true(rig.upstream.holds() >= 1)
    assert_true(rig.stats().total_gets() >= 2)

    # The object is gone: the second part gets 404, and its LOCATE is a definitive miss.
    rig.upstream.remove(pack.key())
    send.add(1)
    rig.run()
    assert_equal(rig.stats().packs_lost, 1)
    var entry = rig.entry(pack)
    assert_equal(entry.holders(), 1, "the first part is still in flight")
    assert_false(rig.store.remove(pack.id()))

    gate.add(64)
    rig.run()
    assert_equal(entry.holders(), 0)
    assert_equal(rig.stats().fills_held, 1, "the lost fill is remembered")
    assert_true(rig.store.remove(pack.id()))


# ---- A wait's answer comes after the op that settled its cells has ended ----


def test_a_wait_answered_ready_finds_the_entry_unheld_by_a_fill_nothing_else_wants() raises:
    """A wait answered ready for every cell of a pack nothing else wants finds
    the entry held by nobody: the fill let go of it before the answer, and the
    entry can be removed at once. Catches: a wait answered while the op that
    settled its cells has not ended, which leaves the fill's hold on the entry
    after the answer."""
    var pack = Pack.new("held/answered", 2 * MIB, 9)
    var rig = Rig.for_pack(pack, 64, EngineConfig())
    var seen = _answered(rig, pack, pack.all())
    _assert_seen(seen, WaitOutcome.ready(), 0, True)
    assert_equal(rig.stats().fills_held, 0, "the fill is forgotten")


def test_a_wait_answered_eio_finds_the_entry_unheld_by_a_fill_nothing_else_wants() raises:
    """A wait answered eio (the publish of its cell failed) finds the entry
    unheld too: the failed cell's op ended before the answer. Catches: an eio
    answer given while the failed cell's op still holds the entry."""
    var rig = Rig.default_rig()
    rig.gate_publishes()
    var pack = Pack.new("held/eio", MIB, 10)
    rig.add_hot(pack)
    rig.publishes.pass_key(pack.key())
    rig.publishes.fail(pack.key(), 0)
    var seen = _answered(rig, pack, pack.all())
    _assert_seen(seen, WaitOutcome.eio(UInt32(0)), 0, True)


def test_a_wait_answered_while_another_part_fetches_finds_the_entry_held_by_the_fill() raises:
    """A wait answered while another part of the fill is still fetching is not
    held back for it: the waiter of the first part's cells hears ready with
    the entry still held by the fill, whose second part may still publish into
    it; once that part lands the fill lets go. Catches: an answer held back for
    a part outside the wait's cells, or a fill that lets go of its entry under
    a part still fetching."""
    var pack = Pack.new("held/answered-in-flight", 4 * MIB, 11)
    var rig = Rig.default_rig()
    rig.upstream.add(pack, _two_extents(pack))
    var gate = TestGate()
    rig.upstream.script(drive(2, 2), Script.gated(gate))
    _ensure_held(rig, pack)
    var seen = _answered(rig, pack, pack.range(0, 2 * MIB))
    _assert_seen(seen, WaitOutcome.ready(), 1, False)

    gate.add(64)
    var again = _answered(rig, pack, pack.all())
    _assert_seen(again, WaitOutcome.ready(), 0, True)


def _gone(pack: Pack) raises -> UpstreamError:
    """The NotFound a GET of `pack` from hot node 1 is answered with."""
    return UpstreamError.not_found(pack.key(), hot_dev(1))


def test_a_wait_answered_eio_for_no_copy_finds_the_entry_unheld() raises:
    """A wait answered eio because no copy is left (the only one answered 404,
    and the LOCATE that 404 asked again named it still) finds the entry
    unheld: the op that found no copy owned its cells still, and ended before
    the answer. Catches: an eio for no copy answered before the op that found
    none has ended."""
    var pack = Pack.new("held/no-copy", 2 * MIB, 12)
    var rig = Rig.for_pack(pack, 64, EngineConfig())
    rig.upstream.script(hot_dev(1), Script.fail(_gone(pack)))
    var seen = _answered(rig, pack, pack.all())
    _assert_seen(seen, WaitOutcome.eio(UInt32(0)), 0, True)
    var s = rig.stats()
    assert_equal(s.locates, 2)
    assert_equal(s.fills_failed, 1)


def test_a_wait_answered_lost_by_the_locate_of_a_404_finds_the_entry_unheld() raises:
    """A wait answered lost because the LOCATE an op asked again after a 404
    found nothing finds the entry unheld: that op owned its cells still,
    fetches nothing more, and ended before the answer. Catches: a lost answer
    given while the op that lost the fill has not ended."""
    var pack = Pack.new("held/lost-on-404", 2 * MIB, 13)
    var rig = Rig.for_pack(pack, 64, EngineConfig())
    rig.upstream.script_locate(pack.key(), _hot_location(pack))
    rig.upstream.script_locate(pack.key(), Located.definitive_miss())
    rig.upstream.script(hot_dev(1), Script.fail(_gone(pack)))
    var seen = _answered(rig, pack, pack.all())
    _assert_seen(seen, WaitOutcome.lost(), 0, True)
    assert_equal(rig.stats().packs_lost, 1)


def test_a_wait_on_a_cell_written_before_its_publish_returned_is_answered_after_the_op() raises:
    """A wait that starts once its cell is present in the entry, while the
    publish that wrote it has not returned to its op (held at the gate after
    the write), is not answered until the publish returns and the op ends:
    then it hears ready with the entry unheld. Catches: an answer given on a
    cell present while its publish has not returned, which leaves the fill's
    hold on the entry after the answer."""
    var rig = Rig.default_rig()
    rig.gate_publishes()
    var pack = Pack.new("held/written-first", MIB, 14)
    rig.add_hot(pack)
    rig.publishes.write_first(pack.key())
    _ensure_held(rig, pack)
    rig.run()
    # The cell is written; its publish is held.
    var cells = rig.cells(pack)
    assert_equal(len(cells), 1)
    assert_true(cells[0] == CellState.PRESENT)
    assert_equal(rig.publishes_held(), 1)

    var id = rig.wait(pack, pack.all(), HELD_CLIENT)
    rig.run()
    assert_false(Bool(rig.outcome(id)), "answered before the publish returned")
    rig.publishes.open()
    rig.run()
    var got = rig.outcome(id)
    assert_true(Bool(got), "the wait is not answered")
    var entry = rig.entry(pack)
    var holders = entry.holders()
    var removed = rig.store.remove(pack.id())
    rig.engine.end_wait(id)
    assert_true(got.value() == WaitOutcome.ready())
    assert_equal(holders, 0)
    assert_true(removed)


def main() raises:
    test_concurrent_readers_and_an_ensure_on_one_pack_start_one_fill_and_fetch_every_cell_once()
    print("concurrent_readers_and_an_ensure_on_one_pack_start_one_fill_and_fetch_every_cell_once: PASS")
    test_readers_on_overlapping_spans_fetch_the_union_of_their_cells_once()
    print("readers_on_overlapping_spans_fetch_the_union_of_their_cells_once: PASS")
    test_ensure_is_idempotent_and_returns_before_any_get()
    print("ensure_is_idempotent_and_returns_before_any_get: PASS")
    test_a_wait_after_an_ensure_attaches_to_the_same_fill()
    print("a_wait_after_an_ensure_attaches_to_the_same_fill: PASS")
    test_a_demand_for_one_cell_of_a_part_not_started_is_fetched_alone_and_the_part_skips_it()
    print("a_demand_for_one_cell_of_a_part_not_started_is_fetched_alone_and_the_part_skips_it: PASS")
    test_a_demand_for_a_middle_cell_splits_the_part_into_the_runs_around_it()
    print("a_demand_for_a_middle_cell_splits_the_part_into_the_runs_around_it: PASS")
    test_a_demand_of_sub_range_max_cells_cells_is_a_sub_range_of_exactly_those_cells()
    print("a_demand_of_sub_range_max_cells_cells_is_a_sub_range_of_exactly_those_cells: PASS")
    test_a_demand_wider_than_sub_range_max_cells_promotes_the_part_to_demand_class()
    print("a_demand_wider_than_sub_range_max_cells_promotes_the_part_to_demand_class: PASS")
    test_a_demand_inside_a_started_part_issues_no_get_and_is_served_when_the_cell_lands()
    print("a_demand_inside_a_started_part_issues_no_get_and_is_served_when_the_cell_lands: PASS")
    test_gets_carry_the_class_client_and_rank_of_the_want()
    print("gets_carry_the_class_client_and_rank_of_the_want: PASS")
    test_parts_released_in_reverse_order_serve_each_read_when_its_own_part_lands()
    print("parts_released_in_reverse_order_serve_each_read_when_its_own_part_lands: PASS")
    test_a_read_at_the_end_of_a_large_pack_waits_only_for_its_own_cells()
    print("a_read_at_the_end_of_a_large_pack_waits_only_for_its_own_cells: PASS")
    test_a_fill_no_session_holds_keeps_its_entry_until_the_engine_forgets_it()
    print("a_fill_no_session_holds_keeps_its_entry_until_the_engine_forgets_it: PASS")
    test_the_end_of_a_fill_keeps_the_holds_of_the_entrys_other_holders()
    print("the_end_of_a_fill_keeps_the_holds_of_the_entrys_other_holders: PASS")
    test_a_lost_fill_lets_go_of_its_entry_as_it_is_lost()
    print("a_lost_fill_lets_go_of_its_entry_as_it_is_lost: PASS")
    test_a_fill_lost_with_a_part_in_flight_holds_its_entry_until_the_part_ends()
    print("a_fill_lost_with_a_part_in_flight_holds_its_entry_until_the_part_ends: PASS")
    test_a_wait_answered_ready_finds_the_entry_unheld_by_a_fill_nothing_else_wants()
    print("a_wait_answered_ready_finds_the_entry_unheld_by_a_fill_nothing_else_wants: PASS")
    test_a_wait_answered_eio_finds_the_entry_unheld_by_a_fill_nothing_else_wants()
    print("a_wait_answered_eio_finds_the_entry_unheld_by_a_fill_nothing_else_wants: PASS")
    test_a_wait_answered_while_another_part_fetches_finds_the_entry_held_by_the_fill()
    print("a_wait_answered_while_another_part_fetches_finds_the_entry_held_by_the_fill: PASS")
    test_a_wait_answered_eio_for_no_copy_finds_the_entry_unheld()
    print("a_wait_answered_eio_for_no_copy_finds_the_entry_unheld: PASS")
    test_a_wait_answered_lost_by_the_locate_of_a_404_finds_the_entry_unheld()
    print("a_wait_answered_lost_by_the_locate_of_a_404_finds_the_entry_unheld: PASS")
    test_a_wait_on_a_cell_written_before_its_publish_returned_is_answered_after_the_op()
    print("a_wait_on_a_cell_written_before_its_publish_returned_is_answered_after_the_op: PASS")
