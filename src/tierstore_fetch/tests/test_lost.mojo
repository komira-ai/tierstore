# =============================================================================
# test_lost.mojo: the LOCATE step and the lost path of the fetch engine
# (design 4.6, 10.6): a definitive miss loses the pack, a miss that is not
# definitive (or an error) waits and asks again, a 404 asks LOCATE once more,
# a promoted copy that answers 404 is only excluded, and a lost fill is
# remembered for `lost_ttl` and then starts afresh.
#
# The cases are crates/tierstore-fetch/tests/lost.rs, one for one:
#   a_definitive_miss_at_the_first_locate_loses_the_pack_without_a_get,
#   locate_is_asked_as_of_the_best_class_the_fill_is_wanted_at,
#   an_object_removed_after_some_cells_landed_loses_the_missing_cells_and_keeps_the_present_ones,
#   two_parts_that_both_get_a_404_lose_the_pack_once_with_one_more_locate,
#   a_lost_fill_answers_lost_until_the_ttl_and_then_a_new_wait_starts_a_new_fill,
#   ensure_on_a_lost_fill_does_nothing,
#   a_miss_that_is_not_definitive_waits_asks_again_and_resumes_when_the_pack_is_found,
#   a_locate_error_waits_like_a_miss_that_is_not_definitive_and_resumes,
#   waiters_during_a_locate_wait_share_one_timer_and_one_locate_per_round,
#   a_miss_still_not_definitive_after_the_unavailable_wait_loses_the_pack,
#   a_404_from_a_promoted_copy_excludes_it_and_the_part_goes_to_the_hot_copy_without_a_locate,
#   a_404_on_a_cold_source_asks_locate_again_and_retries_on_the_new_location,
#   many_concurrent_ensures_and_waits_of_one_pack_cause_exactly_one_locate,
#   an_entry_that_fails_to_open_gives_eio_and_a_later_wait_retries_and_is_ready.
#
# Left out: the_flaky_store_passes_every_call_but_its_first_open_through,
# which tests the Rust test's own wrapper over the entry store; the Mojo
# store has `fail_first_open` built in and the test above uses it.
#
# A Rust `rig.until(pred)` is `rig.run()` and then the assertion of `pred`;
# `clock.advance(ms)` is `rig.advance(ms)`; the waits that Rust joins are
# tickets read after `run()`.
# =============================================================================

from std.testing import assert_equal, assert_true
from tierstore_cache import CellRun, CellState

from tierstore_fetch import (
    ByteRange,
    Class,
    ClientId,
    DeviceRef,
    EngineConfig,
    GET_RETRY,
    Located,
    Location,
    NOT_DEFINITIVE_INDEXING,
    NOT_DEFINITIVE_TOO_FEW_ANSWERS,
    Rank,
    Source,
    TIMER_FIRST_BYTE,
    TIMER_LOCATE,
    TIMER_LOST_TTL,
    UpstreamError,
    WaitId,
    WaitOutcome,
)
from tierstore_fetch.testing import (
    LocatedAs,
    MIB,
    Pack,
    Rig,
    Script,
    TestGate,
    all_cells,
    cold,
    drive,
    generation,
    hot,
    hot_clean,
    hot_dev,
    location,
)


def _client() raises -> ClientId:
    return ClientId(1)


def _pack6() raises -> Pack:
    return Pack.new("lost/six", 6 * MIB, 3)


def _one(a: Source) raises -> List[Source]:
    var out = List[Source]()
    out.append(a.copy())
    return out^


def _two(a: Source, b: Source) raises -> List[Source]:
    var out = List[Source]()
    out.append(a.copy())
    out.append(b.copy())
    return out^


def _runs(run: CellRun) raises -> List[CellRun]:
    var out = List[CellRun]()
    out.append(run)
    return out^


def _one_hot(pack: Pack) raises -> Location:
    """One hot copy of the whole pack, generation 1."""
    return location(generation(1), pack.size(), _one(hot(1, pack.size())))


def _cells(pack: Pack, first: UInt64, count: UInt64) raises -> ByteRange:
    return pack.range(first * MIB, count * MIB)


def _wait(mut rig: Rig, pack: Pack, first: UInt64, count: UInt64) raises -> WaitId:
    return rig.wait(pack, _cells(pack, first, count), _client())


def _wait_cells(mut rig: Rig, pack: Pack, first: UInt64, count: UInt64) raises -> WaitOutcome:
    """The outcome of a wait for `count` cells from `first`, once nothing
    more can happen."""
    return rig.read(pack, _cells(pack, first, count), _client())


def _not_found(pack: Pack, device: DeviceRef) raises -> UpstreamError:
    return UpstreamError.not_found(pack.key(), device)


def _all_absent(cells: List[CellState], count: Int) raises -> Bool:
    if len(cells) != count:
        return False
    for i in range(count):
        if cells[i] != CellState.ABSENT:
            return False
    return True


def _outcome_of(rig: Rig, id: WaitId) raises -> WaitOutcome:
    var got = rig.outcome(id)
    if not got:
        raise Error("the wait has no outcome")
    return got.value()


def _keys(one: String, two: String) raises -> List[String]:
    var out = List[String]()
    out.append(one)
    out.append(two)
    return out^


def _devices(rig: Rig) raises -> List[DeviceRef]:
    var gets = rig.upstream.gets()
    var out = List[DeviceRef]()
    for i in range(len(gets)):
        out.append(gets[i].source.device)
    return out^


def test_a_definitive_miss_at_the_first_locate_loses_the_pack_without_a_get() raises:
    """A definitive miss at the first LOCATE loses the pack: the waiter gets
    `Lost`, nothing is fetched, and the loss is counted once. Catches: a
    definitive miss that is answered anything but `Lost`, that still issues
    a GET, or that counts the loss twice or not at all."""
    var rig = Rig.default_rig()
    var pack = _pack6()
    var outcome = _wait_cells(rig, pack, 0, 6)
    var stats = rig.stats()
    assert_equal(outcome, WaitOutcome.lost())
    assert_equal(len(rig.upstream.locates()), 1)
    assert_equal(rig.upstream.locates()[0], pack.key())
    assert_equal(len(rig.upstream.gets()), 0)
    assert_equal(stats.packs_lost, 1)
    assert_equal(stats.fills, 1)
    assert_true(_all_absent(rig.cells(pack), 6), "cells are not all absent")


def test_locate_is_asked_as_of_the_best_class_the_fill_is_wanted_at() raises:
    """A fill asks LOCATE as of the best class it is wanted at when it starts
    (the class its upstream orders its requests by): prepare for a pack
    Prepare ensures, demand for one a reader waits for, and background for
    one nothing is wanted of. Catches: a LOCATE asked as of another class
    than the best one the fill is wanted at."""
    var rig = Rig.default_rig()
    var prepared = Pack.new("class/prepared", 2 * MIB, 1)
    var read = Pack.new("class/read", 2 * MIB, 2)
    var idle = Pack.new("class/idle", 2 * MIB, 3)
    var runs = List[CellRun]()
    runs.append(CellRun(0, 1))
    rig.ensure(prepared, runs, Class.PREPARE, _client(), Rank(0))
    rig.run()
    assert_equal(rig.stats().locates, 1)
    assert_equal(_wait_cells(rig, read, 0, 1), WaitOutcome.lost())
    rig.ensure(idle, List[CellRun](), Class.BACKGROUND, _client(), Rank(0))
    rig.run()
    assert_equal(rig.stats().locates, 3)
    var seen = rig.upstream.locate_classes()
    assert_equal(len(seen), 3)
    assert_true(seen[0] == LocatedAs(prepared.key(), Class.PREPARE), "first LOCATE")
    assert_true(seen[1] == LocatedAs(read.key(), Class.DEMAND), "second LOCATE")
    assert_true(seen[2] == LocatedAs(idle.key(), Class.BACKGROUND), "third LOCATE")


def test_an_object_removed_after_some_cells_landed_loses_the_missing_cells_and_keeps_the_present_ones() raises:
    """The object disappears after the first cells landed: the retry of the
    part that was waiting gets a 404, LOCATE is asked exactly once more, the
    definitive miss loses the fill, and the waiters of unsatisfied cells get
    `Lost` while a wait on the present cells is still `Ready`. Catches: a
    lost fill that fails the cells that are already present, that keeps
    issuing GETs for its other parts, or that answers anything but `Lost`
    for the missing cells."""
    var rig = Rig.default_rig()
    var pack = _pack6()
    var size = pack.size()
    var two_extents = location(
        generation(1),
        size,
        _two(cold(1, 1, 0, 2 * MIB), cold(2, 2, 2 * MIB, 4 * MIB)),
    )
    rig.upstream.add(pack, two_extents^)
    # The second part's drive never answers, so the fill stays alive while the first part lands.
    rig.upstream.script(drive(2, 2), Script.no_answer())
    var runs = List[CellRun]()
    runs.append(CellRun(0, 2))
    runs.append(CellRun(2, 4))
    rig.ensure(pack, runs, Class.PREPARE, _client(), Rank(0))
    assert_equal(_wait_cells(rig, pack, 0, 2), WaitOutcome.ready())
    assert_equal(rig.stats().armed(TIMER_FIRST_BYTE), 1)
    assert_equal(len(rig.upstream.locates()), 1)

    # The object is gone before the next GET is issued: the stalled part is retried and gets 404.
    rig.upstream.remove(pack.key())
    rig.advance(60_000)
    assert_equal(_wait_cells(rig, pack, 2, 4), WaitOutcome.lost())

    var locates = rig.upstream.locates()
    assert_equal(len(locates), 2)
    assert_equal(locates[0], pack.key())
    assert_equal(locates[1], pack.key())
    assert_equal(len(rig.upstream.gets()), 3)
    assert_equal(rig.stats().packs_lost, 1)
    assert_equal(_wait_cells(rig, pack, 0, 2), WaitOutcome.ready())
    assert_equal(_wait_cells(rig, pack, 3, 1), WaitOutcome.lost())
    var cells = rig.cells(pack)
    assert_equal(len(cells), 6)
    assert_true(cells[0] == CellState.PRESENT, "cell 0")
    assert_true(cells[1] == CellState.PRESENT, "cell 1")
    for i in range(2, 6):
        assert_true(cells[i] == CellState.ABSENT, "a missing cell is not absent")
    assert_true(rig.entry_bytes(pack, 0, 2 * MIB) == pack.slice(0, 2 * MIB), "bytes of the present cells")


def test_two_parts_that_both_get_a_404_lose_the_pack_once_with_one_more_locate() raises:
    """Two parts of one pack both get a 404 (one permit, so one after the
    other): the pack is lost once, with one LOCATE more than the first, and
    the loss is counted once. Catches: a second 404 that asks LOCATE again
    on its own, or that counts a second loss."""
    var config = EngineConfig()
    config.acquire_slots = 1
    var rig = Rig(1, config)
    var pack = _pack6()
    # The first LOCATE finds the pack; the object is not there, so every GET
    # answers 404 and the second LOCATE is a definitive miss.
    rig.upstream.script_locate(pack.key(), Located.found(_one_hot(pack)))
    var outcome = _wait_cells(rig, pack, 0, 6)
    assert_equal(outcome, WaitOutcome.lost())
    assert_equal(len(rig.upstream.locates()), 2)
    assert_equal(rig.stats().packs_lost, 1)
    assert_true(_all_absent(rig.cells(pack), 6), "cells are not all absent")


def test_a_lost_fill_answers_lost_until_the_ttl_and_then_a_new_wait_starts_a_new_fill() raises:
    """A lost fill answers `Lost` to new waits without asking LOCATE until
    `lost_ttl` (60 s) has passed; after it a new wait starts a new fill,
    which finds the pack. Catches: a lost fill that answers anything but
    `Lost` before the TTL, that asks LOCATE again before it, or that never
    starts a new fill after it."""
    var rig = Rig.default_rig()
    var pack = _pack6()
    assert_equal(_wait_cells(rig, pack, 0, 6), WaitOutcome.lost())
    assert_equal(rig.stats().armed(TIMER_LOST_TTL), 1)

    assert_equal(_wait_cells(rig, pack, 0, 6), WaitOutcome.lost())
    assert_equal(len(rig.upstream.locates()), 1)
    assert_equal(rig.stats().fills, 1)

    # The pack is back, but the fill is remembered as lost until the TTL ends.
    rig.upstream.add(pack, _one_hot(pack))
    rig.advance(59_999)
    assert_equal(_wait_cells(rig, pack, 0, 6), WaitOutcome.lost())
    assert_equal(len(rig.upstream.locates()), 1)

    rig.advance(1)
    assert_equal(rig.stats().armed(TIMER_LOST_TTL), 0)
    assert_equal(_wait_cells(rig, pack, 0, 6), WaitOutcome.ready())
    var stats = rig.stats()
    assert_equal(stats.fills, 2)
    assert_equal(stats.packs_lost, 1)
    assert_equal(len(rig.upstream.locates()), 2)
    assert_true(rig.entry_bytes(pack, 0, 6 * MIB) == pack.bytes(), "bytes of the pack")


def test_ensure_on_a_lost_fill_does_nothing() raises:
    """`ensure` on a lost fill starts nothing: no new LOCATE, no GET, no new
    fill, and a later wait still answers `Lost`. Catches: `ensure` reviving
    a lost fill."""
    var rig = Rig.default_rig()
    var pack = _pack6()
    assert_equal(_wait_cells(rig, pack, 0, 6), WaitOutcome.lost())
    rig.upstream.add(pack, _one_hot(pack))

    rig.ensure(pack, _runs(CellRun(0, 6)), Class.DEMAND, _client(), Rank(0))
    assert_equal(_wait_cells(rig, pack, 0, 6), WaitOutcome.lost())

    var stats = rig.stats()
    assert_equal(len(rig.upstream.gets()), 0)
    assert_equal(len(rig.upstream.locates()), 1)
    assert_equal(stats.fills, 1)
    assert_equal(stats.packs_lost, 1)


def test_a_miss_that_is_not_definitive_waits_asks_again_and_resumes_when_the_pack_is_found() raises:
    """A miss that is not definitive (an index still building, too few
    answers) is not a loss: the fill arms the LOCATE wait, asks again with
    backoff, and once the pack is found the waiter is `Ready`. Catches: a
    miss that is not definitive that fails the fill at once, that issues
    GETs before the pack is found, or that never asks again."""
    var rig = Rig.default_rig()
    var pack = _pack6()
    rig.upstream.add(pack, _one_hot(pack))
    rig.upstream.script_locate(pack.key(), Located.not_definitive(NOT_DEFINITIVE_INDEXING))
    rig.upstream.script_locate(pack.key(), Located.not_definitive(NOT_DEFINITIVE_TOO_FEW_ANSWERS))
    var id = _wait(rig, pack, 0, 6)
    rig.run()
    for asked in range(1, 3):
        assert_equal(rig.stats().locates, UInt64(asked))
        assert_equal(rig.stats().armed(TIMER_LOCATE), 1)
        assert_equal(rig.stats().packs_lost, 0)
        assert_equal(len(rig.upstream.gets()), 0)
        rig.advance(6_000)
    assert_equal(_outcome_of(rig, id), WaitOutcome.ready())
    rig.engine.end_wait(id)

    var stats = rig.stats()
    assert_equal(len(rig.upstream.locates()), 3)
    assert_equal(stats.packs_lost, 0)
    assert_equal(stats.fills, 1)
    assert_true(rig.entry_bytes(pack, 0, 6 * MIB) == pack.bytes(), "bytes of the pack")


def test_a_locate_error_waits_like_a_miss_that_is_not_definitive_and_resumes() raises:
    """A LOCATE that fails with an error is treated like a miss that is not
    definitive: the fill waits, asks again, and resumes when the answer
    comes. Catches: a LOCATE error that fails the fill at once or that is
    never asked again."""
    var rig = Rig.default_rig()
    var pack = _pack6()
    rig.upstream.add(pack, _one_hot(pack))
    rig.upstream.script_locate_error(
        pack.key(), UpstreamError.transport(pack.key(), hot_dev(1), "the index node is down")
    )
    var id = _wait(rig, pack, 0, 6)
    rig.run()
    assert_equal(rig.stats().locates, 1)
    assert_equal(rig.stats().armed(TIMER_LOCATE), 1)
    rig.advance(2_000)
    assert_equal(_outcome_of(rig, id), WaitOutcome.ready())
    rig.engine.end_wait(id)

    assert_equal(len(rig.upstream.locates()), 2)
    assert_equal(rig.stats().packs_lost, 0)


def test_waiters_during_a_locate_wait_share_one_timer_and_one_locate_per_round() raises:
    """Four waiters of one pack during the wait share one LOCATE wait: one
    LOCATE was asked, one timer is armed, and all four resume together when
    the pack is found. Catches: one LOCATE or one timer per waiter instead
    of one per fill."""
    var rig = Rig.default_rig()
    var pack = _pack6()
    rig.upstream.add(pack, _one_hot(pack))
    rig.upstream.script_locate(pack.key(), Located.not_definitive(NOT_DEFINITIVE_INDEXING))
    var ids = List[WaitId]()
    for c in range(4):
        ids.append(_wait(rig, pack, UInt64(c), 1))
    rig.run()
    var seen = rig.stats()
    assert_equal(seen.locates, 1)
    assert_equal(seen.armed(TIMER_LOCATE), 1)
    assert_equal(seen.fills, 1)
    rig.advance(2_000)

    for i in range(len(ids)):
        assert_equal(_outcome_of(rig, ids[i]), WaitOutcome.ready())
        rig.engine.end_wait(ids[i])
    assert_equal(len(rig.upstream.locates()), 2)
    assert_equal(rig.stats().fills, 1)


def test_a_miss_still_not_definitive_after_the_unavailable_wait_loses_the_pack() raises:
    """A miss that stays not definitive is lost once `unavailable_wait`
    (600000 ms) has passed, and not before: the fill asks again at the end
    of the wait (its last wait is cut to the deadline) and then loses the
    pack. Catches: a wait that outlives `unavailable_wait`, or a pack lost
    before it."""
    var rig = Rig.default_rig()
    var pack = _pack6()
    rig.upstream.add(pack, _one_hot(pack))
    for _ in range(3):
        rig.upstream.script_locate(pack.key(), Located.not_definitive(NOT_DEFINITIVE_TOO_FEW_ANSWERS))
    var id = _wait(rig, pack, 0, 6)
    rig.run()
    assert_equal(rig.stats().locates, 1)
    assert_equal(rig.stats().armed(TIMER_LOCATE), 1)
    # One millisecond before the deadline: not yet lost, asks once more.
    rig.advance(599_999)
    assert_equal(rig.stats().locates, 2)
    assert_equal(rig.stats().armed(TIMER_LOCATE), 1)
    assert_equal(rig.stats().packs_lost, 0)
    rig.advance(1)
    assert_equal(_outcome_of(rig, id), WaitOutcome.lost())
    rig.engine.end_wait(id)

    var stats = rig.stats()
    assert_equal(len(rig.upstream.locates()), 3)
    assert_equal(stats.packs_lost, 1)
    assert_equal(len(rig.upstream.gets()), 0)


def test_a_404_from_a_promoted_copy_excludes_it_and_the_part_goes_to_the_hot_copy_without_a_locate() raises:
    """A 404 from a promoted copy excludes that copy and the part goes to the
    hot copy: no new LOCATE, and the next part of the same fill does not go
    back to the promoted copy. Catches: a 404 from a promoted copy that
    re-LOCATEs or that is not excluded for later parts."""
    var rig = Rig.default_rig()
    var pack = _pack6()
    var size = pack.size()
    var promoted = hot_dev(1)
    var hot_copy = hot_dev(2)
    rig.upstream.add(pack, location(generation(1), size, _two(hot_clean(1, size), hot(2, size))))
    rig.upstream.script(promoted, Script.fail(_not_found(pack, promoted)))
    # The retry on the hot copy is held, so the fill is alive when the next part is asked for.
    var gate = TestGate()
    rig.upstream.script(hot_copy, Script.gated(gate))
    rig.ensure(pack, _runs(CellRun(0, 2)), Class.PREPARE, _client(), Rank(0))
    rig.run()
    assert_equal(rig.stats().gets(GET_RETRY), 1)

    assert_equal(_wait_cells(rig, pack, 2, 4), WaitOutcome.ready())
    gate.add(1)
    assert_equal(_wait_cells(rig, pack, 0, 2), WaitOutcome.ready())

    var devices = _devices(rig)
    assert_equal(len(devices), 3)
    assert_true(devices[0] == promoted, "first GET")
    assert_true(devices[1] == hot_copy, "second GET")
    assert_true(devices[2] == hot_copy, "third GET")
    var stats = rig.stats()
    assert_equal(len(rig.upstream.locates()), 1)
    assert_equal(stats.gets(GET_RETRY), 1)
    assert_equal(stats.packs_lost, 0)
    assert_true(rig.entry_bytes(pack, 0, 6 * MIB) == pack.bytes(), "bytes of the pack")


def test_a_404_on_a_cold_source_asks_locate_again_and_retries_on_the_new_location() raises:
    """A 404 mid-fill on a cold source asks LOCATE again, and the retry goes
    to the new location the answer names. Catches: a 404 from a cold source
    that does not use the new location."""
    var rig = Rig.default_rig()
    var pack = Pack.new("lost/four", 4 * MIB, 5)
    var size = pack.size()
    var before = location(generation(1), size, _one(cold(1, 1, 0, size)))
    var after = location(generation(1), size, _one(cold(2, 2, 0, size)))
    rig.upstream.add(pack, before.copy())
    rig.upstream.script_locate(pack.key(), Located.found(before^))
    rig.upstream.script_locate(pack.key(), Located.found(after^))
    var gone = drive(1, 1)
    rig.upstream.script(gone, Script.fail(_not_found(pack, gone)))

    assert_equal(_wait_cells(rig, pack, 0, 4), WaitOutcome.ready())

    var devices = _devices(rig)
    assert_equal(len(devices), 2)
    assert_true(devices[0] == gone, "first GET")
    assert_true(devices[1] == drive(2, 2), "second GET")
    assert_equal(len(rig.upstream.locates()), 2)
    assert_equal(rig.stats().gets(GET_RETRY), 1)
    assert_equal(rig.stats().packs_lost, 0)
    assert_true(rig.entry_bytes(pack, 0, 4 * MIB) == pack.bytes(), "bytes of the pack")


def test_many_concurrent_ensures_and_waits_of_one_pack_cause_exactly_one_locate() raises:
    """Many ensures and waits of one pack, from several clients and over
    different cells, ask one LOCATE and make one fill. The fill's first part
    is held at a gate until every call has been made, so the fill is still
    in flight when each later call arrives: a call after a fill has ended
    starts a new fill (and a new LOCATE) by design. Catches: one LOCATE or
    one fill per call instead of one per pack."""
    var rig = Rig.default_rig()
    var pack = _pack6()
    rig.upstream.add(pack, _one_hot(pack))
    var gate = TestGate()
    rig.upstream.script(hot_dev(1), Script.gated(gate))
    rig.ensure(pack, _runs(CellRun(0, 2)), Class.PREPARE, ClientId(10), Rank(0))
    # The fill has located and its first part is held: the later calls find it running.
    rig.run()
    assert_true(rig.stats().total_gets() >= 1, "the first part is not asked for")
    rig.ensure(pack, _runs(CellRun(1, 2)), Class.PREPARE, ClientId(11), Rank(0))
    rig.ensure(pack, _runs(CellRun(2, 2)), Class.PREPARE, ClientId(12), Rank(0))
    var ids = List[WaitId]()
    for c in range(6):
        ids.append(rig.wait(pack, pack.range(UInt64(c) * MIB, MIB), ClientId(UInt64(c))))
    # The waits attach; the cells of the held part are not present yet.
    rig.run()
    var pending = 0
    for i in range(len(ids)):
        if not rig.outcome(ids[i]):
            pending += 1
    assert_true(pending > 0, "every wait ended while the part was held")
    gate.add(1)
    rig.run()

    for i in range(len(ids)):
        assert_equal(_outcome_of(rig, ids[i]), WaitOutcome.ready())
        rig.engine.end_wait(ids[i])
    var locates = rig.upstream.locates()
    assert_equal(len(locates), 1)
    assert_equal(locates[0], pack.key())
    var stats = rig.stats()
    assert_equal(stats.fills, 1)
    assert_equal(stats.locates, 1)
    assert_true(rig.entry_bytes(pack, 0, 6 * MIB) == pack.bytes(), "bytes of the pack")


def test_an_entry_that_fails_to_open_gives_eio_and_a_later_wait_retries_and_is_ready() raises:
    """An entry that fails to open gives the waiter `Eio` (not `Lost`) before
    any LOCATE; the next wait starts a new fill, which opens the entry and is
    `Ready`. Catches: an entry that fails to open that is answered `Lost`,
    that asks LOCATE, or that leaves the fill unable to resume."""
    var rig = Rig.default_rig()
    var pack = _pack6()
    rig.store.fail_first_open(pack.id())
    rig.upstream.add(pack, _one_hot(pack))

    var first = rig.read(pack, pack.all(), _client())
    var stats = rig.stats()
    assert_equal(first, WaitOutcome.eio(0))
    assert_equal(stats.fills_failed, 1)
    assert_equal(stats.packs_lost, 0)
    assert_equal(len(rig.upstream.locates()), 0)
    assert_equal(len(rig.upstream.gets()), 0)

    var second = rig.read(pack, pack.all(), _client())
    stats = rig.stats()
    assert_equal(second, WaitOutcome.ready())
    assert_equal(stats.fills, 2)
    assert_equal(stats.packs_lost, 0)
    assert_equal(len(rig.upstream.locates()), 1)


def main() raises:
    test_a_definitive_miss_at_the_first_locate_loses_the_pack_without_a_get()
    print("a_definitive_miss_at_the_first_locate_loses_the_pack_without_a_get: PASS")
    test_locate_is_asked_as_of_the_best_class_the_fill_is_wanted_at()
    print("locate_is_asked_as_of_the_best_class_the_fill_is_wanted_at: PASS")
    test_an_object_removed_after_some_cells_landed_loses_the_missing_cells_and_keeps_the_present_ones()
    print("an_object_removed_after_some_cells_landed_loses_the_missing_cells_and_keeps_the_present_ones: PASS")
    test_two_parts_that_both_get_a_404_lose_the_pack_once_with_one_more_locate()
    print("two_parts_that_both_get_a_404_lose_the_pack_once_with_one_more_locate: PASS")
    test_a_lost_fill_answers_lost_until_the_ttl_and_then_a_new_wait_starts_a_new_fill()
    print("a_lost_fill_answers_lost_until_the_ttl_and_then_a_new_wait_starts_a_new_fill: PASS")
    test_ensure_on_a_lost_fill_does_nothing()
    print("ensure_on_a_lost_fill_does_nothing: PASS")
    test_a_miss_that_is_not_definitive_waits_asks_again_and_resumes_when_the_pack_is_found()
    print("a_miss_that_is_not_definitive_waits_asks_again_and_resumes_when_the_pack_is_found: PASS")
    test_a_locate_error_waits_like_a_miss_that_is_not_definitive_and_resumes()
    print("a_locate_error_waits_like_a_miss_that_is_not_definitive_and_resumes: PASS")
    test_waiters_during_a_locate_wait_share_one_timer_and_one_locate_per_round()
    print("waiters_during_a_locate_wait_share_one_timer_and_one_locate_per_round: PASS")
    test_a_miss_still_not_definitive_after_the_unavailable_wait_loses_the_pack()
    print("a_miss_still_not_definitive_after_the_unavailable_wait_loses_the_pack: PASS")
    test_a_404_from_a_promoted_copy_excludes_it_and_the_part_goes_to_the_hot_copy_without_a_locate()
    print("a_404_from_a_promoted_copy_excludes_it_and_the_part_goes_to_the_hot_copy_without_a_locate: PASS")
    test_a_404_on_a_cold_source_asks_locate_again_and_retries_on_the_new_location()
    print("a_404_on_a_cold_source_asks_locate_again_and_retries_on_the_new_location: PASS")
    test_many_concurrent_ensures_and_waits_of_one_pack_cause_exactly_one_locate()
    print("many_concurrent_ensures_and_waits_of_one_pack_cause_exactly_one_locate: PASS")
    test_an_entry_that_fails_to_open_gives_eio_and_a_later_wait_retries_and_is_ready()
    print("an_entry_that_fails_to_open_gives_eio_and_a_later_wait_retries_and_is_ready: PASS")
