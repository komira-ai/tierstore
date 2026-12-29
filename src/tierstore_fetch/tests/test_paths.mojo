# =============================================================================
# test_paths.mojo: the engine's less common paths, end to end on the Rig: a
# location with no copy, part bodies that run long, end short or come in
# chunks that do not fit cells, a copy whose ETag is another generation
# without a 412, a fill lost while other parts are in flight or wait for
# permits, a part whose cells a demand took while it waited for its permit,
# a cell delivered twice, `recheck` and evicting cells under `ensure`, a
# `recheck` cell the list has no digest for, and a pack too large to have
# cells.
#
# Ports crates/tierstore-fetch/tests/paths.rs, one test for one test. No
# Rust test is left out.
#
# Where the Rust tests wrapped the upstream (a part whose body is one byte
# longer or shorter, or whose ETag is another generation's) the Mojo tests
# script the first part of the first copy with `Script.long_body()`,
# `Script.short_body()` and `Script.other_etag(g)`. Where the Rust tests
# used a budget that grants demand parts at once and one other part at a
# time, the Mojo tests use `Rig(1, ...)` with `rig.budget.demand_free()`.
# Time moves only by `rig.advance`.
# =============================================================================

from std.testing import assert_equal, assert_true

from tierstore_cache import CellRun, CellState, Transition
from tierstore_fetch import (
    ByteRange,
    Class,
    ClientId,
    Digest,
    EngineConfig,
    GET_HEDGE,
    GET_RETRY,
    Located,
    Rank,
    Source,
    TIMER_BACKOFF,
    TIMER_EVICT_POLL,
    TIMER_HEDGE,
    UpstreamError,
    WaitOutcome,
)
from tierstore_fetch.testing import (
    MIB,
    Pack,
    Rig,
    Script,
    TestGate,
    digests_of,
    generation,
    hot,
    hot_dev,
    location,
)

comptime TWIST_LONG = 0
comptime TWIST_SHORT = 1
comptime TWIST_OTHER_ETAG = 2


def _run(first: UInt32, count: UInt32) raises -> List[CellRun]:
    var runs = List[CellRun]()
    runs.append(CellRun(first, count))
    return runs^


def _one_range(offset: UInt64, len: UInt64) raises -> List[ByteRange]:
    var out = List[ByteRange]()
    out.append(ByteRange(offset, len))
    return out^


def _two_copies(rig: Rig, pack: Pack) raises:
    """Two hot copies of `pack` (generation 1)."""
    var size = pack.size()
    var sources = List[Source]()
    sources.append(hot(1, size))
    sources.append(hot(2, size))
    rig.upstream.add(pack, location(generation(1), size, sources^))


def _twist(rig: Rig, kind: Int) raises:
    """The first part of the first copy is changed by `kind`; the rest are
    served as the test upstream does."""
    if kind == TWIST_LONG:
        rig.upstream.script(hot_dev(1), Script.long_body())
    elif kind == TWIST_SHORT:
        rig.upstream.script(hot_dev(1), Script.short_body())
    else:
        rig.upstream.script(hot_dev(1), Script.other_etag(generation(9)))


def _demand_first_rig() raises -> Rig:
    """A rig whose budget grants demand parts at once and lets one other
    part at a time through."""
    var rig = Rig(1, EngineConfig())
    rig.budget.demand_free()
    return rig^


def _present(count: Int) raises -> List[CellState]:
    var out = List[CellState]()
    for _ in range(count):
        out.append(CellState.PRESENT)
    return out^


def test_a_body_longer_than_its_part_is_refetched_from_the_other_copy() raises:
    """A body one byte longer than the part fails the part, which is fetched
    again from the other copy, and nothing of the first body is published.
    Catches: a long body taken as the part's bytes, or one that is not
    refetched."""
    var rig = Rig.default_rig()
    var pack = Pack.new("p", 3 * MIB, 4)
    _two_copies(rig, pack)
    _twist(rig, TWIST_LONG)
    var out = rig.read(pack, pack.all(), ClientId(1))
    assert_equal(out, WaitOutcome.ready())
    var s = rig.stats()
    assert_equal(s.cells_published, 3)
    assert_equal(s.gets(GET_RETRY), 1)
    assert_true(rig.entry_bytes(pack, 0, 3 * MIB) == pack.bytes())


def test_a_body_that_ends_short_is_refetched_for_the_cells_it_left() raises:
    """A body that ends one byte short fails the cell it left incomplete,
    which is fetched again.
    Catches: a short body taken as complete, or a cell left unfetched."""
    var rig = Rig.default_rig()
    var pack = Pack.new("p", 3 * MIB, 4)
    _two_copies(rig, pack)
    _twist(rig, TWIST_SHORT)
    var out = rig.read(pack, pack.all(), ClientId(1))
    assert_equal(out, WaitOutcome.ready())
    var s = rig.stats()
    assert_equal(s.cells_published, 3)
    assert_equal(s.gets(GET_RETRY), 1)
    assert_equal(s.bytes_wasted, MIB - 1)
    assert_true(rig.entry_bytes(pack, 0, 3 * MIB) == pack.bytes())


def test_a_response_of_another_generation_without_a_412_is_excluded() raises:
    """A copy whose response carries another generation's ETag (no 412) is
    excluded and counted, and none of its bytes is written.
    Catches: bytes of another generation published because the response's
    ETag was not checked."""
    var rig = Rig.default_rig()
    var pack = Pack.new("p", 3 * MIB, 4)
    _two_copies(rig, pack)
    _twist(rig, TWIST_OTHER_ETAG)
    var out = rig.read(pack, pack.all(), ClientId(1))
    assert_equal(out, WaitOutcome.ready())
    var s = rig.stats()
    assert_equal(s.cells_published, 3)
    assert_equal(s.copy_generation_mismatch, 1)
    assert_equal(s.bytes_fetched, 3 * MIB)
    assert_true(rig.entry_bytes(pack, 0, 3 * MIB) == pack.bytes())


def test_chunks_that_straddle_cells_are_cut_into_whole_cells() raises:
    """Chunks of 300 KiB, which straddle cells, are cut into whole cells and
    each published once.
    Catches: cells cut wrongly from chunks that straddle them, or a cell
    published twice or counted as waste."""
    var rig = Rig.default_rig()
    var pack = Pack.new("p", 3 * MIB + 7, 5)
    _two_copies(rig, pack)
    rig.upstream.script(hot_dev(1), Script.serve(300 << 10))
    var out = rig.read(pack, pack.all(), ClientId(1))
    assert_equal(out, WaitOutcome.ready())
    var s = rig.stats()
    assert_equal(s.cells_published, 4)
    assert_equal(s.total_gets(), 1)
    assert_equal(s.bytes_wasted, 0)
    assert_true(rig.entry_bytes(pack, 0, pack.size()) == pack.bytes())


def test_a_location_with_no_copy_fails_the_fill() raises:
    """A location that names no copy fails the fill: the waiter gets EIO and
    the fill counts as failed, with no GET.
    Catches: a fill with no copy at all that hangs instead of failing with
    EIO."""
    var rig = Rig.default_rig()
    var pack = Pack.new("p", 2 * MIB, 6)
    rig.upstream.add(pack, location(generation(1), pack.size(), List[Source]()))
    var out = rig.read(pack, pack.all(), ClientId(1))
    assert_equal(out, WaitOutcome.eio(0))
    var s = rig.stats()
    assert_equal(s.fills_failed, 1)
    assert_equal(s.total_gets(), 0)


def test_a_cell_delivered_twice_is_published_once_and_the_second_copy_is_waste() raises:
    """A demand part, then the original's bytes: when the hedge delivered
    cell 0 first, the original's copy of it is dropped and counted as waste,
    and cell 1 comes from the original.
    Catches: a duplicate delivery written twice, or not counted as waste."""
    var rig = Rig.default_rig()
    var pack = Pack.new("p", 2 * MIB, 7)
    _two_copies(rig, pack)
    var gate = TestGate()
    rig.upstream.script(hot_dev(1), Script.gated(gate))
    rig.upstream.script(hot_dev(2), Script.stall_after(Int(MIB)))
    var id = rig.wait(pack, pack.all(), ClientId(1))
    rig.run()
    assert_equal(rig.stats().armed(TIMER_HEDGE), 1)
    rig.advance(30)
    assert_equal(rig.stats().cells_published, 1)
    gate.add(1)
    rig.run()
    assert_equal(rig.outcome(id).value(), WaitOutcome.ready())
    rig.engine.end_wait(id)
    var s = rig.stats()
    assert_equal(s.cells_published, 2)
    assert_equal(s.gets(GET_HEDGE), 1)
    assert_equal(s.bytes_wasted, MIB)
    assert_true(rig.entry_bytes(pack, 0, pack.size()) == pack.bytes())


def test_a_part_whose_cells_a_demand_took_while_it_waited_for_its_permit_claims_nothing() raises:
    """A prepare part waiting for its permit while a demand takes every one
    of its cells claims nothing when the permit comes, and issues no GET.
    Catches: a part that refetches cells a demand already claimed, or one
    whose permit leaks."""
    var rig = _demand_first_rig()
    var pack = Pack.new("p", 8 * MIB, 8)
    rig.add_hot(pack)
    var gate = TestGate()
    rig.upstream.script(hot_dev(1), Script.gated(gate))
    rig.ensure(pack, _run(0, 8), Class.PREPARE, ClientId(1), Rank(0))
    rig.run()
    assert_equal(rig.stats().total_gets(), 1)
    # The second prepare part [4, 8) waits for the one permit the first holds.
    assert_true(len(rig.budget.charges()) >= 2)
    var tail = rig.read(pack, pack.range(4 * MIB, 4 * MIB), ClientId(2))
    assert_equal(tail, WaitOutcome.ready())
    gate.add(1)
    rig.run()
    assert_equal(rig.stats().cells_published, 8)
    assert_equal(rig.budget.free(), 1)
    var gets = rig.upstream.gets()
    assert_equal(len(gets), 2)
    assert_equal(gets[0].range.offset, 0)
    assert_true(gets[0].class_ == Class.PREPARE)
    assert_equal(gets[1].range.offset, 4 * MIB)
    assert_true(gets[1].class_ == Class.DEMAND)
    assert_true(rig.entry_bytes(pack, 0, pack.size()) == pack.bytes())


def test_parts_of_a_fill_lost_meanwhile_stop_and_start_nothing() raises:
    """While one part is in flight and another waits for its permit, a
    demand part's 404 loses the pack: the waiting part claims nothing and
    issues no GET, the part in flight stops, and the demand's waiter gets
    `lost`.
    Catches: an op that keeps fetching, or a part that starts, for a fill
    that was lost."""
    var rig = _demand_first_rig()
    var pack = Pack.new("p", 12 * MIB, 9)
    var size = pack.size()
    var sources = List[Source]()
    sources.append(hot(1, size))
    var loc = location(generation(1), size, sources^)
    rig.upstream.add(pack, loc.copy())
    rig.upstream.script_locate(pack.key(), Located.found(loc^))
    rig.upstream.script_locate(pack.key(), Located.definitive_miss())
    var gate = TestGate()
    rig.upstream.script(hot_dev(1), Script.gated(gate))
    rig.upstream.script(hot_dev(1), Script.fail(UpstreamError.not_found(pack.key(), hot_dev(1))))
    rig.ensure(pack, _run(0, 12), Class.PREPARE, ClientId(1), Rank(0))
    rig.run()
    assert_equal(rig.stats().total_gets(), 1)
    assert_true(len(rig.budget.charges()) >= 2)
    var last = rig.read(pack, pack.range(11 * MIB, MIB), ClientId(2))
    assert_equal(last, WaitOutcome.lost())
    gate.add(1)
    rig.run()
    assert_equal(rig.budget.free(), 1)
    var s = rig.stats()
    assert_equal(s.packs_lost, 1)
    assert_equal(s.locates, 2)
    assert_equal(len(rig.upstream.gets()), 2)


def test_prepare_settles_recheck_cells_and_refetches_a_cell_whose_eviction_finished() raises:
    """Prepare of a pack whose cell is `recheck` with the right bytes
    settles it present with no GET, and one whose cell the evictor finishes
    is fetched again after the poll.
    Catches: Prepare that leaves `recheck` or evicting cells unsettled for
    ever."""
    var rig = Rig.default_rig()
    var pack = Pack.new("p", 2 * MIB, 10)
    _two_copies(rig, pack)
    var entry = rig.store.open(pack.id(), pack.size())
    var mem = rig.store.get(pack.id()).value().copy()
    mem.restore_as_recheck(0, pack.slice(0, MIB))
    mem.restore_as_recheck(1, pack.slice(MIB, MIB))
    rig.ensure(pack, _run(0, 1), Class.PREPARE, ClientId(1), Rank(0))
    rig.run()
    assert_true(rig.cells(pack)[0] == CellState.PRESENT)
    assert_equal(rig.stats().total_gets(), 0)
    # Cell 1 settles present too (by a waiter), then the evictor takes it.
    var out = rig.read(pack, pack.range(MIB, MIB), ClientId(1))
    assert_equal(out, WaitOutcome.ready())
    assert_true(entry.evict(1, Transition.BEGIN_EVICT))
    rig.ensure(pack, _run(1, 1), Class.PREPARE, ClientId(1), Rank(0))
    rig.run()
    assert_equal(rig.stats().armed(TIMER_EVICT_POLL), 1)
    assert_true(entry.evict(1, Transition.FINISH_EVICT))
    rig.advance(50)
    assert_equal(rig.stats().cells_published, 1)
    assert_true(rig.cells(pack) == _present(2))
    assert_true(rig.get_ranges(pack) == _one_range(MIB, MIB))


def test_a_recheck_cell_with_no_digest_in_the_list_is_never_served() raises:
    """A `recheck` cell the list has no digest for is not trusted: it is
    fetched again, and with no digest to verify the fetched bytes either it
    ends `bad` (EIO), never present.
    Catches: a `recheck` cell trusted without a digest."""
    var rig = Rig.default_rig()
    var full = digests_of(Pack.new("p", 2 * MIB, 11).bytes())
    var list = List[Digest]()
    list.append(full[0].copy())
    var pack = Pack.with_digests("p", 2 * MIB, 11, list^)
    _two_copies(rig, pack)
    _ = rig.store.open(pack.id(), pack.size())
    var mem = rig.store.get(pack.id()).value().copy()
    mem.restore_as_recheck(1, pack.slice(MIB, MIB))
    var out = rig.read(pack, pack.range(MIB, MIB), ClientId(1))
    assert_equal(out, WaitOutcome.eio(1))
    assert_true(rig.cells(pack)[1] == CellState.BAD)


def test_a_pack_beyond_u32_max_cells_is_eio_and_starts_nothing() raises:
    """A pack of more than `u32::MAX` cells has no fill: `ensure` does
    nothing and a wait is EIO.
    Catches: a pack beyond `u32::MAX` cells that is filled, or that fails
    the engine."""
    var rig = Rig.default_rig()
    var spec = Pack.new("p", MIB, 12).spec.copy()
    spec.size = UInt64.MAX
    rig.engine.ensure(spec, _run(0, 1), Class.PREPARE, ClientId(1), Rank(0))
    var id = rig.engine.wait(spec, ByteRange(0, 1), ClientId(1))
    rig.run()
    assert_equal(rig.outcome(id).value(), WaitOutcome.eio(0))
    rig.engine.end_wait(id)
    assert_equal(rig.stats().fills, 0)


def test_a_copy_that_404s_while_locate_still_names_it_fails_the_fill_after_one_more_locate() raises:
    """A copy that answers 404 while LOCATE keeps naming it (a stale index)
    is excluded after the one LOCATE it causes: the fill fails with EIO
    instead of asking again in a loop.
    Catches: a stale index that makes the engine LOCATE and GET again in a
    loop, or a fill that never fails."""
    var rig = Rig.default_rig()
    var pack = Pack.new("p", 2 * MIB, 13)
    rig.add_hot(pack)
    rig.upstream.script(hot_dev(1), Script.fail(UpstreamError.not_found(pack.key(), hot_dev(1))))
    var out = rig.read(pack, pack.all(), ClientId(1))
    assert_equal(out, WaitOutcome.eio(0))
    var s = rig.stats()
    assert_equal(s.locates, 2)
    assert_equal(s.total_gets(), 1)
    assert_equal(s.fills_failed, 1)


def test_retries_after_a_second_relocation_back_off() raises:
    """A copy that keeps refusing at once while LOCATE keeps finding it: the
    first retry after a LOCATE goes at once, the next waits a backoff, so
    the copy is not asked in a tight loop.
    Catches: retries after a relocation that go with no backoff."""
    var config = EngineConfig()
    config.max_attempts = 1
    var rig = Rig(8, config)
    var pack = Pack.new("p", 2 * MIB, 14)
    rig.add_hot(pack)
    for _ in range(2):
        rig.upstream.script(hot_dev(1), Script.fail(UpstreamError.transport(pack.key(), hot_dev(1), "reset")))
    var id = rig.wait(pack, pack.all(), ClientId(1))
    rig.run()
    assert_equal(rig.stats().armed(TIMER_BACKOFF), 1)
    assert_equal(rig.stats().total_gets(), 2)
    rig.advance(30_000)
    assert_equal(rig.outcome(id).value(), WaitOutcome.ready())
    rig.engine.end_wait(id)
    var s = rig.stats()
    assert_equal(s.cells_published, 2)
    assert_equal(s.locates, 3)
    assert_equal(s.total_gets(), 3)


def main() raises:
    test_a_body_longer_than_its_part_is_refetched_from_the_other_copy()
    print("test_a_body_longer_than_its_part_is_refetched_from_the_other_copy: PASS")
    test_a_body_that_ends_short_is_refetched_for_the_cells_it_left()
    print("test_a_body_that_ends_short_is_refetched_for_the_cells_it_left: PASS")
    test_a_response_of_another_generation_without_a_412_is_excluded()
    print("test_a_response_of_another_generation_without_a_412_is_excluded: PASS")
    test_chunks_that_straddle_cells_are_cut_into_whole_cells()
    print("test_chunks_that_straddle_cells_are_cut_into_whole_cells: PASS")
    test_a_location_with_no_copy_fails_the_fill()
    print("test_a_location_with_no_copy_fails_the_fill: PASS")
    test_a_cell_delivered_twice_is_published_once_and_the_second_copy_is_waste()
    print("test_a_cell_delivered_twice_is_published_once_and_the_second_copy_is_waste: PASS")
    test_a_part_whose_cells_a_demand_took_while_it_waited_for_its_permit_claims_nothing()
    print("test_a_part_whose_cells_a_demand_took_while_it_waited_for_its_permit_claims_nothing: PASS")
    test_parts_of_a_fill_lost_meanwhile_stop_and_start_nothing()
    print("test_parts_of_a_fill_lost_meanwhile_stop_and_start_nothing: PASS")
    test_prepare_settles_recheck_cells_and_refetches_a_cell_whose_eviction_finished()
    print("test_prepare_settles_recheck_cells_and_refetches_a_cell_whose_eviction_finished: PASS")
    test_a_recheck_cell_with_no_digest_in_the_list_is_never_served()
    print("test_a_recheck_cell_with_no_digest_in_the_list_is_never_served: PASS")
    test_a_pack_beyond_u32_max_cells_is_eio_and_starts_nothing()
    print("test_a_pack_beyond_u32_max_cells_is_eio_and_starts_nothing: PASS")
    test_a_copy_that_404s_while_locate_still_names_it_fails_the_fill_after_one_more_locate()
    print("test_a_copy_that_404s_while_locate_still_names_it_fails_the_fill_after_one_more_locate: PASS")
    test_retries_after_a_second_relocation_back_off()
    print("test_retries_after_a_second_relocation_back_off: PASS")
