# =============================================================================
# test_dirty_cap.mojo: the memory bounds of 4.8: the dirty-byte cap a cell
# waits on before its publish, with the `dirty_bytes` gauge and the stall
# count, and the pool of 1 MiB cell buffers parts are received into; and the
# local wait of a part for a connection of its own before its request leaves,
# which is neither a stall nor first-byte time.
#
# Ports crates/tierstore-fetch/tests/dirty_cap.rs, one test for one. Every
# Rust test of that file is ported; none is left out.
#
# Publishes are held on the rig's `PublishGate`, as a slow `pwrite` would hold
# them, and each step of the upstream is held on a `TestGate` the test opens.
# The rig runs until nothing more can happen, so a Rust `rig.until(pred)` is
# `rig.run()` and an assertion of the predicate; time moves only by
# `rig.advance`.
# =============================================================================

from std.testing import assert_equal, assert_true

from tierstore_cache import CellState
from tierstore_fetch import (
    Class,
    ClientId,
    DEFAULT_CEILING_BYTES,
    DIRTY_CAP_MAX_BYTES,
    Source,
    EngineConfig,
    GET_HEDGE,
    GET_RETRY,
    NodeId,
    OUTCOME_SERVED,
    OUTCOME_TRANSPORT,
    Rank,
    TIMER_FIRST_BYTE,
    TIMER_HEDGE,
    WaitOutcome,
    buffer_bytes_for,
    dirty_cap_for,
)
from tierstore_fetch.testing import (
    MIB,
    Pack,
    Response,
    Rig,
    Script,
    SendStep,
    Started,
    TestGate,
    all_cells,
    generation,
    hot,
    hot_dev,
    location,
    networks_of,
)

comptime CLIENT = ClientId(1)
comptime FIRST_BYTE_FLOOR = UInt64(2_000)
"""The floor of the pre-first-byte timeout (4.6), the timeout of a part with
no first-byte baseline yet."""


def _capped(bytes: UInt64) raises -> EngineConfig:
    """The default configuration with a dirty-byte cap of `bytes`."""
    var config = EngineConfig()
    config.dirty_cap_bytes = bytes
    return config^


def _gated(config: EngineConfig) raises -> Rig:
    """A rig whose publishes are held, with `config`."""
    var rig = Rig(64, config)
    rig.gate_publishes()
    return rig^


def _pack_on(rig: Rig, key: String, size: UInt64, seed: UInt8) raises -> Pack:
    """A pack of `size` bytes under `key`, held by hot node 1 of `rig`."""
    var pack = Pack.new(key, size, seed)
    rig.add_hot(pack)
    return pack^


def _prepare(mut rig: Rig, pack: Pack) raises:
    rig.ensure(pack, all_cells(pack), Class.PREPARE, CLIENT, Rank(0))


def _same_bytes(a: List[UInt8], b: List[UInt8]) raises -> Bool:
    if len(a) != len(b):
        return False
    for i in range(len(a)):
        if a[i] != b[i]:
            return False
    return True


def _started_cells(started: List[Started], key: String) raises -> List[UInt32]:
    """The cells of `started`, ascending (every publish of `key`)."""
    var cells = List[UInt32]()
    for i in range(len(started)):
        assert_true(started[i].key == key, "a publish of another pack")
        cells.append(started[i].cell)
    for i in range(1, len(cells)):
        var j = i
        while j > 0 and cells[j - 1] > cells[j]:
            var t = cells[j - 1]
            cells[j - 1] = cells[j]
            cells[j] = t
            j -= 1
    return cells^


def _served_at(responses: List[Response], at: Int, first_byte_ms: UInt32) raises -> Bool:
    return responses[at] == Response(OUTCOME_SERVED, Optional[UInt32](first_byte_ms))


def test_cells_wait_before_publish_when_dirty_bytes_reach_the_cap() raises:
    """With a dirty cap of 4 cells and publishes held, exactly 4 of 8 verified
    cells are handed to their publish and the gauge reads 4 MiB; the other 4
    are not handed over. Once the publishes return, all 8 are present, the
    gauge is back at 0 and each wait was a stall sample.
    Catches: a cell handed to its publish past the cap, a gauge that does not
    follow the cells in flight or does not come back to zero, a wait that
    records no stall."""
    var rig = _gated(_capped(4 * MIB))
    var pack = _pack_on(rig, "dirty/eight", 8 * MIB, 3)
    _prepare(rig, pack)
    rig.run()
    var stats = rig.stats()
    assert_true(stats.dirty_waiting >= 1)
    var held = rig.publishes.publishes()
    assert_equal(len(held.started), 4)
    assert_equal(held.in_flight, 4)
    assert_equal(held.returned, 0)
    assert_equal(stats.dirty_bytes, 4 * MIB)
    assert_equal(rig.dirty_gauge(), 4 * MIB)
    assert_equal(stats.cells_published, 0)
    assert_equal(rig.present(pack), 0)

    rig.publishes.open()
    rig.run()
    stats = rig.stats()
    assert_equal(stats.cells_published, 8)
    assert_equal(stats.dirty_bytes, 0)
    assert_true(_same_bytes(rig.entry_bytes(pack, 0, 8 * MIB), pack.bytes()))
    assert_equal(rig.present(pack), 8)
    assert_equal(rig.dirty_gauge(), 0)
    assert_equal(len(rig.publishes.publishes().started), 8)
    assert_equal(stats.dirty_bytes_peak, 4 * MIB)
    assert_equal(stats.dirty_bytes_admitted, 8 * MIB)
    assert_true(stats.dirty_stalls >= 1)
    assert_equal(rig.writeback_stalls(), stats.dirty_stalls)


def test_the_dirty_cap_is_the_smaller_of_256_mib_and_twice_the_ceiling() raises:
    """The cap is `min(256 MiB, 2 x ceiling)` and the pool `ceiling + 32 MiB`:
    twice a small ceiling, exactly 256 MiB at a ceiling of 128 MiB, 256 MiB
    above it (and at a ceiling too large to double); the defaults are those of
    the 384 MiB ceiling of 4.3's table.
    Catches: a cap that is not the smaller of 256 MiB and twice the ceiling, a
    pool that is not the ceiling plus 32 MiB, or defaults made for another
    ceiling."""
    assert_equal(dirty_cap_for(MIB), 2 * MIB)
    assert_equal(dirty_cap_for(16 * MIB), 32 * MIB)
    assert_equal(dirty_cap_for(127 * MIB), 254 * MIB)
    assert_equal(dirty_cap_for(128 * MIB), DIRTY_CAP_MAX_BYTES)
    assert_equal(dirty_cap_for(384 * MIB), DIRTY_CAP_MAX_BYTES)
    assert_equal(dirty_cap_for(UInt64.MAX), DIRTY_CAP_MAX_BYTES)
    assert_equal(DIRTY_CAP_MAX_BYTES, 256 * MIB)
    assert_equal(buffer_bytes_for(16 * MIB), 48 * MIB)
    assert_equal(buffer_bytes_for(UInt64.MAX), UInt64.MAX)
    var small = EngineConfig().with_ceiling(16 * MIB)
    assert_equal(small.buffer_bytes, 48 * MIB)
    assert_equal(small.dirty_cap_bytes, 32 * MIB)
    var d = EngineConfig()
    assert_equal(DEFAULT_CEILING_BYTES, 384 * MIB)
    assert_equal(d.buffer_bytes, 416 * MIB)
    assert_equal(d.dirty_cap_bytes, 256 * MIB)
    assert_true(d.with_ceiling(DEFAULT_CEILING_BYTES) == d)


def test_a_small_ceiling_caps_dirty_bytes_at_twice_the_ceiling() raises:
    """An engine made for a ceiling of 1 MiB has a cap of 2 MiB: of 4 cells
    with their publishes held, 2 are handed over.
    Catches: a cap that ignores the ceiling the engine was made for."""
    var rig = _gated(EngineConfig().with_ceiling(MIB))
    var pack = _pack_on(rig, "dirty/small-ceiling", 4 * MIB, 4)
    _prepare(rig, pack)
    rig.run()
    var stats = rig.stats()
    assert_equal(rig.publishes.publishes().in_flight, 2)
    assert_true(stats.dirty_waiting >= 1)
    assert_equal(len(rig.publishes.publishes().started), 2)
    assert_equal(stats.dirty_bytes, 2 * MIB)
    rig.publishes.open()
    rig.run()
    stats = rig.stats()
    assert_equal(stats.cells_published, 4)
    assert_equal(stats.dirty_bytes, 0)
    assert_equal(stats.dirty_bytes_peak, 2 * MIB)
    assert_true(_same_bytes(rig.entry_bytes(pack, 0, 4 * MIB), pack.bytes()))


def test_a_failed_publish_releases_its_share_of_the_cap() raises:
    """A publish that fails gives its share of the cap back at once: with a
    cap of 2 cells, cell 0's publish fails and cells 1 and 2 are both handed
    over while cell 3 waits. The failed cell is left absent and the others are
    published.
    Catches: a failed publish that keeps its share of the cap, leaving later
    cells waiting."""
    var rig = _gated(_capped(2 * MIB))
    var pack = _pack_on(rig, "dirty/failed", 4 * MIB, 5)
    rig.publishes.fail(pack.key(), 0)
    _prepare(rig, pack)
    rig.run()
    var stats = rig.stats()
    assert_equal(stats.dirty_waiting, 1)
    assert_equal(stats.dirty_bytes_admitted, 3 * MIB)
    assert_equal(stats.total_gets(), 1)
    var held = rig.publishes.publishes()
    assert_equal(held.in_flight, 2)
    assert_equal(held.returned, 1)
    var cells = _started_cells(held.started, pack.key())
    assert_equal(len(cells), 3)
    assert_equal(cells[0], 0)
    assert_equal(cells[1], 1)
    assert_equal(cells[2], 2)
    assert_equal(stats.dirty_bytes, 2 * MIB)

    rig.publishes.open()
    rig.run()
    stats = rig.stats()
    assert_equal(stats.cells_published, 3)
    assert_equal(stats.dirty_bytes, 0)
    assert_equal(stats.bytes_wasted, MIB)
    assert_equal(stats.dirty_bytes_admitted, 4 * MIB)
    assert_equal(rig.dirty_gauge(), 0)
    var states = rig.cells(pack)
    assert_equal(len(states), 4)
    assert_true(states[0] == CellState.ABSENT)
    assert_true(states[1] == CellState.PRESENT)
    assert_true(states[2] == CellState.PRESENT)
    assert_true(states[3] == CellState.PRESENT)


def test_a_hedge_losers_bytes_never_count_as_dirty() raises:
    """A hedge's loser never counts as dirty: the hedge delivers cells 0 and 1
    and stalls, then the original delivers all three cells. Its copies of
    cells 0 and 1, whose tokens were already spent, are dropped before the
    cap; only the three published cells were ever dirty.
    Catches: a hedge's loser counted as dirty, or its bytes handed to a
    publish."""
    var rig = Rig(8, EngineConfig())
    var size = 3 * MIB
    var pack = Pack.new("dirty/hedge", size, 6)
    var sources = List[Source]()
    sources.append(hot(1, size))
    sources.append(hot(2, size))
    rig.upstream.add(pack, location(generation(1), size, sources^))
    var original = TestGate()
    rig.upstream.script(hot_dev(1), Script.gated(original))
    rig.upstream.script(hot_dev(2), Script.stall_after(Int(2 * MIB)))
    var id = rig.wait(pack, pack.all(), CLIENT)
    rig.run()
    var stats = rig.stats()
    assert_equal(stats.armed(TIMER_HEDGE), 1)
    assert_equal(stats.armed(TIMER_FIRST_BYTE), 1)
    rig.advance(30)
    stats = rig.stats()
    assert_equal(stats.gets(GET_HEDGE), 1)
    assert_equal(stats.cells_published, 2)
    original.add(1)
    rig.run()
    assert_true(rig.outcome(id).value() == WaitOutcome.ready())
    rig.engine.end_wait(id)
    stats = rig.stats()
    assert_equal(stats.cells_published, 3)
    assert_equal(stats.dirty_bytes, 0)
    assert_equal(stats.bytes_wasted, 2 * MIB)
    assert_equal(stats.dirty_bytes_admitted, 3 * MIB)
    assert_equal(stats.bytes_published, 3 * MIB)
    assert_true(_same_bytes(rig.entry_bytes(pack, 0, size), pack.bytes()))


def test_in_flight_cell_buffers_never_exceed_the_pool_across_many_parts() raises:
    """Across six packs fetched at once into a pool of 4 cell buffers, with a
    cap of 2 cells and the publishes held, every buffer is in use and parts
    wait for one, but never more than 4 are in use; once the publishes return
    every cell is published and every buffer is back.
    Catches: more cell buffers in use than the pool has, or a buffer that is
    not given back."""
    var config = EngineConfig()
    config.buffer_bytes = 4 * MIB
    config.dirty_cap_bytes = 2 * MIB
    var rig = _gated(config)
    var packs = List[Pack]()
    for i in range(6):
        packs.append(_pack_on(rig, String("dirty/many-", i), 4 * MIB, UInt8(10 + i)))
    for i in range(len(packs)):
        _prepare(rig, packs[i])
    rig.run()
    var stats = rig.stats()
    assert_equal(stats.buffers, 4)
    assert_true(stats.buffers_waiting >= 1)
    assert_equal(stats.buffers_peak, 4)
    assert_equal(rig.publishes.publishes().in_flight, 2)

    rig.publishes.open()
    rig.run()
    stats = rig.stats()
    assert_equal(stats.cells_published, 24)
    assert_equal(stats.buffers, 0)
    assert_equal(stats.buffers_waiting, 0)
    assert_equal(stats.buffers_peak, 4)
    assert_equal(stats.dirty_bytes, 0)
    for i in range(len(packs)):
        assert_true(_same_bytes(rig.entry_bytes(packs[i], 0, 4 * MIB), packs[i].bytes()))


def test_a_demand_cell_is_not_starved_behind_prepare_cells_that_wait_on_the_cap() raises:
    """A demand cell is not starved behind prepare cells that wait on the cap:
    with a cap of 2 cells held by a prepare pack whose next cell waits, a
    reader's cell of another pack waits too, and the first share given back
    goes to the reader's cell, not to the prepare cell queued first.
    Catches: a demand cell admitted after prepare cells that waited before
    it."""
    var rig = _gated(_capped(2 * MIB))
    var background = _pack_on(rig, "dirty/prepare", 4 * MIB, 7)
    var read = _pack_on(rig, "dirty/demand", MIB, 8)
    _prepare(rig, background)
    rig.run()
    assert_equal(rig.publishes.publishes().in_flight, 2)
    assert_equal(rig.stats().dirty_waiting, 1)
    var id = rig.wait(read, read.all(), CLIENT)
    rig.run()
    assert_equal(rig.stats().dirty_waiting, 2)
    rig.publishes.release(1)
    rig.run()
    var p = rig.publishes.publishes()
    assert_equal(len(p.started), 3)
    assert_true(p.started[2] == Started(read.key(), 0))
    rig.publishes.open()
    rig.run()
    assert_true(rig.outcome(id).value() == WaitOutcome.ready())
    rig.engine.end_wait(id)
    var stats = rig.stats()
    assert_equal(stats.cells_published, 5)
    assert_equal(stats.dirty_bytes, 0)
    assert_equal(stats.dirty_waiting, 0)
    assert_true(_same_bytes(rig.entry_bytes(background, 0, 4 * MIB), background.bytes()))
    assert_true(_same_bytes(rig.entry_bytes(read, 0, MIB), read.bytes()))


def test_a_cap_below_one_cell_publishes_one_cell_at_a_time() raises:
    """A cap below one cell still publishes, one cell at a time: a cell is let
    in whenever nothing is being published, so the dirty bytes reach one cell
    and no more.
    Catches: a cap below one cell that admits nothing, or one that admits more
    than one cell."""
    var rig = _gated(_capped(MIB / 2))
    var pack = _pack_on(rig, "dirty/below-a-cell", 3 * MIB, 9)
    _prepare(rig, pack)
    rig.run()
    var stats = rig.stats()
    assert_equal(rig.publishes.publishes().in_flight, 1)
    assert_equal(stats.dirty_waiting, 1)
    assert_equal(stats.dirty_bytes, MIB)
    assert_equal(len(rig.publishes.publishes().started), 1)
    rig.publishes.open()
    rig.run()
    stats = rig.stats()
    assert_equal(stats.cells_published, 3)
    assert_equal(stats.dirty_bytes, 0)
    assert_equal(stats.dirty_bytes_peak, MIB)
    assert_true(_same_bytes(rig.entry_bytes(pack, 0, 3 * MIB), pack.bytes()))


def test_a_wait_for_a_cell_buffer_is_neither_a_stall_nor_a_time_told_to_the_controller() raises:
    """A wait for a cell buffer is local time, not the drive's. With a pool of
    one buffer, held by a cell whose publish is held, a part waits 5 s for a
    buffer after its headers: it is not taken for stalled (its pre-first-byte
    timeout of 2 s is moved on by the wait), and the first-byte time the
    controller is told leaves the wait out. A second wait of 3 s, for the
    buffer of its second cell after its first byte, is left out of the network
    time the controller is told.
    Catches: a first-byte time told to the budget that counts the wait for a
    cell buffer, a stall retry caused by that wait, or a network time that
    includes it."""
    var config = EngineConfig()
    config.buffer_bytes = MIB
    var rig = _gated(config)
    var holder = _pack_on(rig, "dirty/buffer-holder", MIB, 21)
    var waiter = Pack.new("dirty/buffer-waiter", 2 * MIB, 22)
    var sources = List[Source]()
    sources.append(hot(2, 2 * MIB))
    rig.upstream.add(waiter, location(generation(1), 2 * MIB, sources^))
    var body = TestGate()
    rig.upstream.script(hot_dev(2), Script.gated(body))

    # The holder's one cell takes the only buffer and keeps it while its
    # publish is held.
    _prepare(rig, holder)
    rig.run()
    assert_equal(rig.publishes.publishes().in_flight, 1)
    assert_equal(rig.stats().buffers, 1)

    # The waiter's part has its headers and waits for a buffer, with no timer
    # armed.
    _prepare(rig, waiter)
    rig.run()
    var s = rig.stats()
    assert_equal(s.buffers_waiting, 1)
    assert_equal(s.armed(TIMER_FIRST_BYTE), 0)
    rig.advance(5_000)
    rig.publishes.release(1)
    rig.run()
    s = rig.stats()
    assert_equal(s.armed(TIMER_FIRST_BYTE), 1)
    assert_equal(s.buffers_waiting, 0)

    # Its first byte: cell 0 goes to its (held) publish and keeps the buffer,
    # so the buffer of cell 1 is waited for again.
    body.add(1)
    rig.run()
    var p = rig.publishes.publishes()
    assert_equal(p.in_flight, 1)
    assert_equal(p.returned, 1)
    assert_equal(rig.stats().buffers_waiting, 1)
    rig.advance(3_000)
    rig.publishes.open()
    rig.run()
    var stats = rig.stats()
    assert_equal(stats.cells_published, 3)

    assert_equal(stats.stall_retries, 0)
    assert_equal(stats.gets(GET_RETRY), 0)
    assert_true(_same_bytes(rig.entry_bytes(waiter, 0, 2 * MIB), waiter.bytes()))
    var first_bytes = rig.responses(hot_dev(2))
    assert_equal(len(first_bytes), 1)
    assert_true(_served_at(first_bytes, 0, 0))
    var network = networks_of(rig.budget, NodeId(2))
    assert_equal(len(network), 1)
    assert_equal(network[0], 0)


def test_a_wait_for_a_connection_before_the_send_is_neither_a_stall_nor_first_byte_time() raises:
    """A part whose upstream waits 10 s for a connection of its own (five
    pre-first-byte timeouts) and is then answered at once: no pre-first-byte
    timer runs during the wait, the part is not taken for stalled, and the
    first-byte time the budget is told is 0, not 10 s.
    Catches: a pre-first-byte timeout that runs while the request has not
    left, or a first-byte time that counts the wait for a connection."""
    var rig = Rig.default_rig()
    var place = TestGate()
    var steps = List[SendStep]()
    steps.append(SendStep.waiting())
    steps.append(SendStep.hold(place))
    steps.append(SendStep.out())
    rig.upstream.script_sends(hot_dev(1), steps^)
    var pack = _pack_on(rig, "sent/waits-for-a-connection", MIB, 5)
    _prepare(rig, pack)
    rig.run()
    assert_equal(rig.upstream.holds(), 1)
    assert_equal(rig.engine.stats().armed(TIMER_FIRST_BYTE), 0)

    rig.advance(5 * FIRST_BYTE_FLOOR)
    place.add(1)
    rig.run()
    var stats = rig.stats()
    assert_equal(stats.cells_published, 1)

    assert_equal(stats.stall_retries, 0)
    assert_equal(stats.gets(GET_RETRY), 0)
    var told = rig.responses(hot_dev(1))
    assert_equal(len(told), 1)
    assert_true(_served_at(told, 0, 0))
    assert_true(_same_bytes(rig.entry_bytes(pack, 0, MIB), pack.bytes()))


def test_the_pre_first_byte_timeout_runs_from_the_send() raises:
    """The pre-first-byte timeout still runs once the request is out, from its
    send: a part sent after a 10 s wait, whose answer never comes, has its
    timer due exactly the timeout after its send (still armed 1 ms before),
    is stalled then (told to the budget as a failure with no first-byte time),
    and its retry is served.
    Catches: a pre-first-byte timeout that does not run once the request has
    left, or one judged from the wait's start instead of the send."""
    var rig = Rig.default_rig()
    var place = TestGate()
    var steps = List[SendStep]()
    steps.append(SendStep.waiting())
    steps.append(SendStep.hold(place))
    steps.append(SendStep.out())
    rig.upstream.script_sends(hot_dev(1), steps^)
    rig.upstream.script(hot_dev(1), Script.no_answer())
    var pack = _pack_on(rig, "sent/no-answer-after-the-send", MIB, 5)
    _prepare(rig, pack)
    rig.run()
    assert_equal(rig.upstream.holds(), 1)
    rig.advance(5 * FIRST_BYTE_FLOOR)
    place.add(1)
    rig.run()
    assert_equal(rig.stats().armed(TIMER_FIRST_BYTE), 1)

    # The timer's deadline is the send plus the timeout: a millisecond before
    # it the timer is still armed, and at it it has run.
    rig.advance(FIRST_BYTE_FLOOR - 1)
    assert_equal(rig.stats().armed(TIMER_FIRST_BYTE), 1)
    assert_equal(rig.stats().stall_retries, 0)
    rig.advance(1)
    assert_equal(rig.stats().armed(TIMER_FIRST_BYTE), 0)
    var stats = rig.stats()
    assert_equal(stats.cells_published, 1)

    assert_equal(stats.stall_retries, 1)
    assert_equal(stats.gets(GET_RETRY), 1)
    var told = rig.responses(hot_dev(1))
    assert_equal(len(told), 2)
    assert_true(told[0] == Response(OUTCOME_TRANSPORT, Optional[UInt32]()))
    assert_true(_served_at(told, 1, 0))
    assert_true(_same_bytes(rig.entry_bytes(pack, 0, MIB), pack.bytes()))


def test_a_request_sent_again_is_timed_from_its_last_send() raises:
    """A request sent again (as to the next endpoint after a failed connect)
    is timed from its last send: sent at 0 and again at 1.5 s, it is not
    stalled when the timeout of its first send ends at 2 s, and answered at
    3 s its first-byte time is 1.5 s.
    Catches: a timeout judged against the first send of a request sent again,
    or a first-byte time counted from the first send."""
    var rig = Rig.default_rig()
    var first = TestGate()
    var second = TestGate()
    var steps = List[SendStep]()
    steps.append(SendStep.hold(first))
    steps.append(SendStep.out())
    steps.append(SendStep.hold(second))
    rig.upstream.script_sends(hot_dev(1), steps^)
    var pack = _pack_on(rig, "sent/sent-again", MIB, 5)
    _prepare(rig, pack)
    rig.run()
    assert_equal(rig.upstream.holds(), 1)
    assert_equal(rig.stats().armed(TIMER_FIRST_BYTE), 1)
    rig.advance(1_500)
    first.add(1)
    rig.run()
    assert_equal(rig.upstream.holds(), 2)

    rig.advance(FIRST_BYTE_FLOOR - 1_500)
    rig.advance(1_000)
    second.add(1)
    rig.run()
    var stats = rig.stats()
    assert_equal(stats.cells_published, 1)

    assert_equal(stats.stall_retries, 0)
    var told = rig.responses(hot_dev(1))
    assert_equal(len(told), 1)
    assert_true(_served_at(told, 0, 1_500))
    assert_true(_same_bytes(rig.entry_bytes(pack, 0, MIB), pack.bytes()))


def test_a_request_waiting_again_runs_no_timeout_until_it_is_out_again() raises:
    """A request out and then waiting again in this process (its connection
    failed, and it waits for another) runs no timeout while it waits: its
    first timer ends with no stall, none is armed during a 10 s wait, and once
    it is out again and answered at once its first-byte time is 0.
    Catches: a pre-first-byte timeout that runs while a request waits again
    for a connection, or a first-byte time that counts that wait."""
    var rig = Rig.default_rig()
    var first = TestGate()
    var second = TestGate()
    var steps = List[SendStep]()
    steps.append(SendStep.hold(first))
    steps.append(SendStep.waiting())
    steps.append(SendStep.hold(second))
    steps.append(SendStep.out())
    rig.upstream.script_sends(hot_dev(1), steps^)
    var pack = _pack_on(rig, "sent/waiting-again", MIB, 5)
    _prepare(rig, pack)
    rig.run()
    assert_equal(rig.upstream.holds(), 1)
    assert_equal(rig.stats().armed(TIMER_FIRST_BYTE), 1)
    first.add(1)
    rig.run()
    assert_equal(rig.upstream.holds(), 2)

    rig.advance(FIRST_BYTE_FLOOR)
    assert_equal(rig.stats().armed(TIMER_FIRST_BYTE), 0)
    rig.advance(5 * FIRST_BYTE_FLOOR)
    assert_equal(rig.engine.stats().armed(TIMER_FIRST_BYTE), 0)
    second.add(1)
    rig.run()
    var stats = rig.stats()
    assert_equal(stats.cells_published, 1)

    assert_equal(stats.stall_retries, 0)
    assert_equal(stats.gets(GET_RETRY), 0)
    var told = rig.responses(hot_dev(1))
    assert_equal(len(told), 1)
    assert_true(_served_at(told, 0, 0))
    assert_true(_same_bytes(rig.entry_bytes(pack, 0, MIB), pack.bytes()))


def main() raises:
    test_cells_wait_before_publish_when_dirty_bytes_reach_the_cap()
    print("cells_wait_before_publish_when_dirty_bytes_reach_the_cap: PASS")
    test_the_dirty_cap_is_the_smaller_of_256_mib_and_twice_the_ceiling()
    print("the_dirty_cap_is_the_smaller_of_256_mib_and_twice_the_ceiling: PASS")
    test_a_small_ceiling_caps_dirty_bytes_at_twice_the_ceiling()
    print("a_small_ceiling_caps_dirty_bytes_at_twice_the_ceiling: PASS")
    test_a_failed_publish_releases_its_share_of_the_cap()
    print("a_failed_publish_releases_its_share_of_the_cap: PASS")
    test_a_hedge_losers_bytes_never_count_as_dirty()
    print("a_hedge_losers_bytes_never_count_as_dirty: PASS")
    test_in_flight_cell_buffers_never_exceed_the_pool_across_many_parts()
    print("in_flight_cell_buffers_never_exceed_the_pool_across_many_parts: PASS")
    test_a_demand_cell_is_not_starved_behind_prepare_cells_that_wait_on_the_cap()
    print("a_demand_cell_is_not_starved_behind_prepare_cells_that_wait_on_the_cap: PASS")
    test_a_cap_below_one_cell_publishes_one_cell_at_a_time()
    print("a_cap_below_one_cell_publishes_one_cell_at_a_time: PASS")
    test_a_wait_for_a_cell_buffer_is_neither_a_stall_nor_a_time_told_to_the_controller()
    print("a_wait_for_a_cell_buffer_is_neither_a_stall_nor_a_time_told_to_the_controller: PASS")
    test_a_wait_for_a_connection_before_the_send_is_neither_a_stall_nor_first_byte_time()
    print("a_wait_for_a_connection_before_the_send_is_neither_a_stall_nor_first_byte_time: PASS")
    test_the_pre_first_byte_timeout_runs_from_the_send()
    print("the_pre_first_byte_timeout_runs_from_the_send: PASS")
    test_a_request_sent_again_is_timed_from_its_last_send()
    print("a_request_sent_again_is_timed_from_its_last_send: PASS")
    test_a_request_waiting_again_runs_no_timeout_until_it_is_out_again()
    print("a_request_waiting_again_runs_no_timeout_until_it_is_out_again: PASS")
