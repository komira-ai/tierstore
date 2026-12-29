# =============================================================================
# test_races.mojo: the engine where two of its waits meet, driven by hand.
#
# Each test holds the actions the engine hands out (`_drain`) and answers
# them itself, in the order the case needs: a hedge waiting for the only cell
# buffer, or for a permit, when its op ends; a body that fails after its
# answer and before any byte; an op whose channel is full while it waits on
# the dirty-byte cap; a wait dropped before its answer; and a part cut at the
# end of its copy's extent. The Rust engine meets the same cases in its
# tasks (attempt.rs, op.rs, engine.rs); the answers the tests expect are the
# ones those give.
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true

from tierstore_fetch import (
    ACTION_CANCEL,
    ACTION_GET,
    ACTION_LOCATE,
    ACTION_OPEN,
    ACTION_PUBLISH,
    ACTION_VERIFY,
    Action,
    ByteRange,
    ClientId,
    DriveSignals,
    EngineConfig,
    GET_HEDGE,
    GET_RETRY,
    OUTCOME_TRANSPORT,
    Source,
    UpstreamError,
    VERDICT_MATCH,
    WAIT_EIO,
    WaitOutcome,
)
from tierstore_fetch.testing import MIB, Pack, Response, Rig, generation, hot, hot_dev, location

comptime CLIENT = ClientId(1)
comptime HEDGE_MS = UInt64(30)
"""The default hedge trigger (`hedge_floor_ms`)."""


def _drain(mut rig: Rig) raises -> List[Action]:
    """Every action the engine has now, OPEN and LOCATE answered as the rig
    answers them, the rest returned in order."""
    var out = List[Action]()
    for _ in range(1000):
        var polled = rig.engine.poll()
        if not polled:
            return out^
        var a = polled.value().copy()
        if a.kind == ACTION_OPEN:
            var entry = rig.store.open(a.pack.value(), a.size)
            rig.engine.opened(a.id, entry^)
        elif a.kind == ACTION_LOCATE:
            var answer = rig.upstream.locate_as(a.key, a.class_)
            rig.engine.located(a.id, answer.located.value())
        else:
            out.append(a^)
    raise Error("the engine does not stop handing out actions")


def _only(mut rig: Rig, kind: UInt8) raises -> Action:
    """The one action the engine has now, which is of `kind`."""
    var acts = _drain(rig)
    assert_equal(len(acts), 1)
    assert_equal(acts[0].kind, kind)
    return acts[0].copy()


def _kinds(acts: List[Action], kind: UInt8) -> List[Action]:
    var out = List[Action]()
    for i in range(len(acts)):
        if acts[i].kind == kind:
            out.append(acts[i].copy())
    return out^


def _answer(mut rig: Rig, get: Action):
    """The GET left and was answered at generation 1."""
    rig.engine.get_out(get.id)
    rig.engine.get_answer(get.id, generation(1), DriveSignals.none())


def _publish(mut rig: Rig, pack: Pack, p: Action) raises:
    """The PUBLISH `p` writes its cell and returns."""
    var entry = rig.entry(pack)
    var bytes = pack.slice(UInt64(p.cell) * MIB, p.len)
    entry.publish(p.cell, Span(bytes))
    rig.engine.published(p.id, True)


def _replicas(rig: Rig, key: String, size: UInt64, seed: UInt8) raises -> Pack:
    """A pack of `size` bytes in two hot copies, on nodes 1 and 2."""
    var pack = Pack.new(key, size, seed)
    var sources: List[Source] = [hot(1, size), hot(2, size)]
    rig.upstream.add(pack, location(generation(1), size, sources^))
    return pack^


def _ms(mut rig: Rig, ms: UInt64):
    rig.clock.advance_ns(ms * 1_000_000)


def _ids(acts: List[Action]) -> List[UInt64]:
    var out = List[UInt64]()
    for i in range(len(acts)):
        out.append(acts[i].id)
    return out^


def test_a_hedge_waiting_for_the_only_buffer_is_taken_back_when_its_op_ends() raises:
    """With one cell buffer, held by the first GET's answer, the hedge's
    answer waits for a buffer. The first GET's bytes complete the op, which
    cancels both GETs and takes the hedge's request for a buffer back: no
    attempt waits for one any more, and the buffer the publish held is free
    once it returns.
    Catches: a hedge left queued for a buffer after its op ended (a buffer
    leased to an attempt that is gone, or one never given back)."""
    var config = EngineConfig()
    config.buffer_bytes = MIB
    var rig = Rig(8, config)
    var pack = _replicas(rig, "race/buffer", MIB, 7)
    var id = rig.engine.wait(pack.spec, pack.all(), CLIENT)
    var x = _only(rig, ACTION_GET)
    _answer(rig, x)
    assert_equal(rig.stats().buffers, 1)

    _ms(rig, HEDGE_MS)
    var y = _only(rig, ACTION_GET)
    assert_equal(rig.stats().gets(GET_HEDGE), 1)
    assert_true(y.request.value().source.device == hot_dev(2))
    _answer(rig, y)
    assert_equal(rig.stats().buffers_waiting, 1)
    assert_false(rig.engine.wants_bytes(y.id))

    var bytes = pack.bytes()
    assert_equal(rig.engine.get_chunk(x.id, Span(bytes)), len(bytes))
    var v = _only(rig, ACTION_VERIFY)
    rig.engine.verified(v.id, VERDICT_MATCH)
    var acts = _drain(rig)
    var cancels = _ids(_kinds(acts, ACTION_CANCEL))
    assert_equal(len(cancels), 2)
    assert_true(x.id in cancels)
    assert_true(y.id in cancels)
    var publishes = _kinds(acts, ACTION_PUBLISH)
    assert_equal(len(publishes), 1)
    assert_equal(rig.stats().buffers_waiting, 0)
    assert_equal(rig.stats().buffers, 1)

    _publish(rig, pack, publishes[0])
    assert_equal(len(_drain(rig)), 0)
    assert_equal(rig.stats().buffers, 0)
    assert_equal(rig.stats().buffers_waiting, 0)
    assert_equal(rig.engine.outcome(id).value(), WaitOutcome.ready())
    assert_false(rig.engine.busy())


def test_a_hedge_waiting_for_a_permit_is_taken_back_when_its_op_ends() raises:
    """With one budget permit, held by the first GET, the hedge waits for a
    permit and sends nothing. The first GET's bytes complete the op: the
    hedge leaves the budget's line, so the permit given back serves the next
    pack's GET, and no GET of the ended op goes out.
    Catches: a hedge left in the line for a permit after its op ended (a GET
    sent for an op that is gone, or a permit granted to nobody)."""
    var rig = Rig(1, EngineConfig())
    var pack = _replicas(rig, "race/permit", MIB, 8)
    var id = rig.engine.wait(pack.spec, pack.all(), CLIENT)
    var x = _only(rig, ACTION_GET)
    _answer(rig, x)
    _ms(rig, HEDGE_MS)
    assert_equal(len(_drain(rig)), 0)
    assert_equal(rig.stats().gets(GET_HEDGE), 0)
    assert_equal(rig.budget.free(), 0)

    var bytes = pack.bytes()
    assert_equal(rig.engine.get_chunk(x.id, Span(bytes)), len(bytes))
    var v = _only(rig, ACTION_VERIFY)
    rig.engine.verified(v.id, VERDICT_MATCH)
    var acts = _drain(rig)
    assert_equal(len(_kinds(acts, ACTION_GET)), 0)
    var publishes = _kinds(acts, ACTION_PUBLISH)
    assert_equal(len(publishes), 1)
    _publish(rig, pack, publishes[0])
    assert_equal(rig.engine.outcome(id).value(), WaitOutcome.ready())
    assert_equal(rig.stats().gets(GET_HEDGE), 0)

    var next = _replicas(rig, "race/permit-next", MIB, 9)
    _ = rig.engine.wait(next.spec, next.all(), CLIENT)
    var g = _only(rig, ACTION_GET)
    assert_equal(g.request.value().key, next.key())
    assert_equal(rig.stats().gets(GET_HEDGE), 0)


def test_a_body_that_fails_after_its_answer_and_before_any_byte_is_refused_and_retried() raises:
    """A GET answered whose body fails before its first byte is a refusal:
    the budget hears a transport response with no first byte from that
    copy, and the cell is retried on the other copy, which serves it.
    Catches: a failure before any byte taken as one after the first byte (no
    response told, so the budget never learns of the copy's failure), or a
    retry on the copy that failed."""
    var rig = Rig(8, EngineConfig())
    var pack = _replicas(rig, "race/refused", MIB, 10)
    var id = rig.engine.wait(pack.spec, pack.all(), CLIENT)
    var x = _only(rig, ACTION_GET)
    assert_true(x.request.value().source.device == hot_dev(1))
    _answer(rig, x)
    rig.engine.get_failed(x.id, UpstreamError.transport(pack.key(), hot_dev(1), "reset"))
    var responses = rig.responses(hot_dev(1))
    assert_equal(len(responses), 1)
    assert_true(responses[0] == Response(OUTCOME_TRANSPORT, None))

    var r = _only(rig, ACTION_GET)
    assert_equal(rig.stats().gets(GET_RETRY), 1)
    assert_true(r.request.value().source.device == hot_dev(2))
    _answer(rig, r)
    var bytes = pack.bytes()
    assert_equal(rig.engine.get_chunk(r.id, Span(bytes)), len(bytes))
    rig.engine.get_end(r.id)
    var v = _only(rig, ACTION_VERIFY)
    rig.engine.verified(v.id, VERDICT_MATCH)
    var p = _only(rig, ACTION_PUBLISH)
    _publish(rig, pack, p)
    assert_equal(rig.engine.outcome(id).value(), WaitOutcome.ready())
    assert_equal(rig.stats().bytes_wasted, 0)


def test_an_op_whose_channel_is_full_holds_its_attempt_until_it_takes_an_event() raises:
    """One GET of five cells, the dirty-byte cap one cell, no publish
    returned: cell 0 is published, cell 1 waits on the cap, cells 2 and 3
    fill the op's channel, and the attempt holds cell 4 and takes no more
    bytes. The publishes that return let the next cells in, the held cell
    goes into the channel, and the five cells are published once each, in
    order.
    Catches: an event lost or delivered out of turn when the op's channel is
    full, or an attempt that takes bytes while its cell has nowhere to go."""
    var config = EngineConfig()
    config.dirty_cap_bytes = MIB
    config.first_piece_min_cells = 8
    config.first_piece_max_cells = 8
    var rig = Rig(8, config)
    var pack = Pack.new("race/channel", 5 * MIB, 11)
    rig.add_hot(pack)
    var id = rig.engine.wait(pack.spec, pack.all(), CLIENT)
    var x = _only(rig, ACTION_GET)
    assert_true(x.request.value().range == ByteRange(0, 5 * MIB))
    _answer(rig, x)

    var bytes = pack.bytes()
    var offset = 0
    var publishes = List[Action]()
    for cell in range(5):
        assert_true(rig.engine.wants_bytes(x.id))
        # The first offer is the whole body, each later one a cell of it.
        var end = len(bytes) if cell == 0 else offset + Int(MIB)
        var took = rig.engine.get_chunk(x.id, Span(bytes)[offset:end])
        assert_equal(took, Int(MIB))
        offset += took
        var v = _only(rig, ACTION_VERIFY)
        assert_equal(v.cell, UInt32(cell))
        rig.engine.verified(v.id, VERDICT_MATCH)
        var acts = _drain(rig)
        for k in range(len(acts)):
            assert_equal(acts[k].kind, ACTION_PUBLISH)
            publishes.append(acts[k].copy())
    assert_equal(len(publishes), 1)
    assert_equal(publishes[0].cell, 0)
    assert_false(rig.engine.wants_bytes(x.id))
    assert_equal(rig.stats().dirty_waiting, 1)

    var done = 0
    var cancels = List[UInt64]()
    while done < len(publishes):
        _publish(rig, pack, publishes[done])
        done += 1
        var acts = _drain(rig)
        for k in range(len(acts)):
            if acts[k].kind == ACTION_CANCEL:
                cancels.append(acts[k].id)
                continue
            assert_equal(acts[k].kind, ACTION_PUBLISH)
            publishes.append(acts[k].copy())
    assert_equal(len(publishes), 5)
    for k in range(5):
        assert_equal(publishes[k].cell, UInt32(k))
    # Every cell handed, the op ends before the body does: its GET is
    # cancelled, and the end of the body that comes after is ignored.
    assert_equal(len(cancels), 1)
    assert_equal(cancels[0], x.id)
    rig.engine.get_end(x.id)
    assert_equal(len(_drain(rig)), 0)
    assert_equal(rig.engine.outcome(id).value(), WaitOutcome.ready())
    var s = rig.stats()
    assert_equal(s.cells_published, 5)
    assert_equal(s.bytes_wasted, 0)
    assert_equal(s.total_gets(), 1)
    assert_true(rig.entry_bytes(pack, 0, 5 * MIB) == bytes)


def test_a_wait_dropped_before_its_answer_leaves_its_fetch_to_finish() raises:
    """A wait dropped while its GET is in flight gets no answer, and the
    fetch it started still publishes its cell; the fill is then forgotten,
    and a later wait for the cell is ready without a second GET.
    Catches: a dropped wait still counted on its fill (the fill never
    forgotten), or a fetch stopped by the drop of its only waiter."""
    var rig = Rig.default_rig()
    var pack = Pack.new("race/dropped", MIB, 12)
    rig.add_hot(pack)
    var id = rig.engine.wait(pack.spec, pack.all(), CLIENT)
    var x = _only(rig, ACTION_GET)
    rig.engine.end_wait(id)
    assert_false(Bool(rig.engine.outcome(id)))
    _answer(rig, x)
    var bytes = pack.bytes()
    assert_equal(rig.engine.get_chunk(x.id, Span(bytes)), len(bytes))
    rig.engine.get_end(x.id)
    var v = _only(rig, ACTION_VERIFY)
    rig.engine.verified(v.id, VERDICT_MATCH)
    var p = _only(rig, ACTION_PUBLISH)
    _publish(rig, pack, p)
    assert_equal(len(_drain(rig)), 0)
    assert_false(Bool(rig.engine.outcome(id)))
    assert_equal(rig.stats().cells_published, 1)
    assert_equal(rig.stats().fills_held, 0)
    var again = rig.engine.wait(pack.spec, pack.all(), CLIENT)
    assert_equal(len(_kinds(_drain(rig), ACTION_GET)), 0)
    assert_equal(rig.engine.outcome(again).value(), WaitOutcome.ready())
    assert_equal(rig.stats().total_gets(), 1)


def test_a_part_is_asked_only_up_to_the_end_of_its_copys_extent() raises:
    """A pack of two cells whose only copy holds its first 1.5 MiB: the first
    GET asks for those bytes and no more, and so does every retry of cell 1;
    cell 0 is published. Cell 1 never comes whole, so its retries back off,
    then LOCATE is asked again, until `unavailable_wait_ms` has passed and
    the wait ends in EIO (op.rs `recover`, `exhausted`).
    Catches: a GET past the end of its copy's extent, or a part its copy
    cannot give whole left without an answer."""
    var rig = Rig.default_rig()
    var size = 2 * MIB
    var pack = Pack.new("race/extent", size, 13)
    var sources: List[Source] = [hot(1, MIB + MIB // 2)]
    rig.upstream.add(pack, location(generation(1), size, sources^))
    var id = rig.wait(pack, pack.all(), CLIENT)
    rig.run()
    var waited = UInt64(0)
    while not rig.outcome(id) and waited <= EngineConfig().unavailable_wait_ms + 60_000:
        rig.advance(1_000)
        waited += 1_000
    var outcome = rig.outcome(id)
    assert_true(Bool(outcome), "the wait did not end")
    assert_equal(outcome.value().kind, WAIT_EIO)
    assert_true(waited >= EngineConfig().unavailable_wait_ms)
    var ranges = rig.get_ranges(pack)
    assert_true(len(ranges) >= 2)
    assert_true(ranges[0] == ByteRange(0, MIB + MIB // 2))
    for i in range(1, len(ranges)):
        assert_true(ranges[i] == ByteRange(MIB, MIB // 2))
    assert_true(rig.entry_bytes(pack, 0, MIB) == pack.slice(0, MIB))

def test_a_hedge_that_fails_on_its_own_gives_its_hedge_back() raises:
    """A hedge refused before its answer ends on its own while the first GET
    still covers the cell: nothing is retried, the first GET serves the cell,
    and the one hedge the config allows is free again, so the next pack's
    demand is hedged at its trigger.
    Catches: a hedge that ended on its own still counted against
    `hedge_permits` (no demand hedged again), or a retry of a cell another
    GET still covers."""
    var rig = Rig(8, EngineConfig())
    var pack = _replicas(rig, "race/hedge-fails", MIB, 15)
    var id = rig.engine.wait(pack.spec, pack.all(), CLIENT)
    var x = _only(rig, ACTION_GET)
    _ms(rig, HEDGE_MS)
    var y = _only(rig, ACTION_GET)
    assert_equal(rig.stats().gets(GET_HEDGE), 1)
    rig.engine.get_failed(y.id, UpstreamError.transport(pack.key(), hot_dev(2), "reset"))
    assert_equal(len(_drain(rig)), 0)
    _answer(rig, x)
    var bytes = pack.bytes()
    assert_equal(rig.engine.get_chunk(x.id, Span(bytes)), len(bytes))
    rig.engine.get_end(x.id)
    var v = _only(rig, ACTION_VERIFY)
    rig.engine.verified(v.id, VERDICT_MATCH)
    var p = _only(rig, ACTION_PUBLISH)
    _publish(rig, pack, p)
    assert_equal(rig.engine.outcome(id).value(), WaitOutcome.ready())
    assert_equal(rig.stats().gets(GET_RETRY), 0)

    var next = _replicas(rig, "race/hedge-next", MIB, 16)
    _ = rig.engine.wait(next.spec, next.all(), CLIENT)
    _ = _only(rig, ACTION_GET)
    _ms(rig, HEDGE_MS)
    var h = _only(rig, ACTION_GET)
    assert_equal(h.request.value().key, next.key())
    assert_equal(rig.stats().gets(GET_HEDGE), 2)


def test_a_cell_another_holder_claimed_fails_the_wait_without_a_fetch() raises:
    """A cell of the entry claimed by another holder (not by an op of this
    engine) ends a wait for it in EIO of that cell.
    Catches: a cell claimed elsewhere taken for one of this engine's own
    claims, so its wait waits on forever."""
    var rig = Rig.default_rig()
    var pack = Pack.new("race/claimed", 2 * MIB, 14)
    rig.add_hot(pack)
    var entry = rig.store.open(pack.id(), pack.size())
    assert_true(entry.claim(1))
    var id = rig.engine.wait(pack.spec, pack.all(), CLIENT)
    _ = _drain(rig)
    assert_equal(rig.engine.outcome(id).value(), WaitOutcome.eio(1))


def main() raises:
    test_a_hedge_that_fails_on_its_own_gives_its_hedge_back()
    print("test_a_hedge_that_fails_on_its_own_gives_its_hedge_back: PASS")
    test_a_cell_another_holder_claimed_fails_the_wait_without_a_fetch()
    print("test_a_cell_another_holder_claimed_fails_the_wait_without_a_fetch: PASS")
    test_a_hedge_waiting_for_the_only_buffer_is_taken_back_when_its_op_ends()
    print("test_a_hedge_waiting_for_the_only_buffer_is_taken_back_when_its_op_ends: PASS")
    test_a_hedge_waiting_for_a_permit_is_taken_back_when_its_op_ends()
    print("test_a_hedge_waiting_for_a_permit_is_taken_back_when_its_op_ends: PASS")
    test_a_body_that_fails_after_its_answer_and_before_any_byte_is_refused_and_retried()
    print("test_a_body_that_fails_after_its_answer_and_before_any_byte_is_refused_and_retried: PASS")
    test_an_op_whose_channel_is_full_holds_its_attempt_until_it_takes_an_event()
    print("test_an_op_whose_channel_is_full_holds_its_attempt_until_it_takes_an_event: PASS")
    test_a_wait_dropped_before_its_answer_leaves_its_fetch_to_finish()
    print("test_a_wait_dropped_before_its_answer_leaves_its_fetch_to_finish: PASS")
    test_a_part_is_asked_only_up_to_the_end_of_its_copys_extent()
    print("test_a_part_is_asked_only_up_to_the_end_of_its_copys_extent: PASS")
