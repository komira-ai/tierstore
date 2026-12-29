# =============================================================================
# test_retries.mojo: stalls and retries of the fetch engine: when a part is
# retried, where the retry goes, what it re-fetches, when it waits, and what
# the budget is told.
#
# Ports crates/tierstore-fetch/tests/retries.rs, one test for one, with the
# same names (prefixed test_) and every assertion. No Rust test is left out.
# Time moves only by `rig.advance(ms)` on the manual clock, and only after the
# engine says (by `Stats.armed`) that it waits on a timer. Where the Rust test
# ran the wait beside a driver task, the test here starts the wait, runs the
# rig to rest and reads the ticket after it. Every rig has one budget permit
# where the order of GETs or charges is asserted. A Rust upstream whose
# headers come only when the test lets them is a `SendStep.hold` on the
# device's first part.
# =============================================================================

from std.testing import assert_equal, assert_true
from tierstore_cache import CellState

from tierstore_fetch import (
    ByteRange,
    Charge,
    Class,
    ClientId,
    DeviceRef,
    DriveSignals,
    EngineConfig,
    GET_GRID_PART,
    GET_RETRY,
    NodeId,
    Observation,
    OBSERVATION_NETWORK,
    OBSERVATION_RESPONSE,
    OUTCOME_BUSY,
    OUTCOME_NOT_LOAD,
    OUTCOME_SERVED,
    OUTCOME_TRANSPORT,
    DRIVE_INDEXING,
    DRIVE_STALLED,
    SOURCE_COLD,
    SOURCE_DEGRADED,
    Source,
    TIMER_BACKOFF,
    TIMER_FIRST_BYTE,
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
    SendStep,
    TestGate,
    cold,
    degraded,
    drive,
    generation,
    hot,
    location,
    same_charge,
)


# ---- Fixtures ----


def _h1() raises -> DeviceRef:
    """The first-choice hot replica of every test."""
    return DeviceRef.hot(1)


def _h2() raises -> DeviceRef:
    """The other hot replica."""
    return DeviceRef.hot(2)


def _pack() raises -> Pack:
    """A pack of four cells: one part, wanted whole by a wait on all of it."""
    return Pack.new("retries/pack-a", 4 * MIB, 3)


def _pack8() raises -> Pack:
    """A pack of eight cells: two parts of four cells."""
    return Pack.new("retries/pack-b", 8 * MIB, 5)


def _config() raises -> EngineConfig:
    """One part at a time through the budget, and no hedge (so every second
    GET is a retry)."""
    var c = EngineConfig()
    c.acquire_slots = 1
    c.hedge_permits = 0
    return c^


def _rig() raises -> Rig:
    return Rig(1, _config())


def _rig_of_two_parts(permits: Int) raises -> Rig:
    """A rig of `permits` budget permits that puts two parts of a pack
    through at once."""
    var c = _config()
    c.acquire_slots = 2
    return Rig(permits, c^)


def _replicas(rig: Rig, pack: Pack) raises:
    """`pack` held by the two hot replicas, `h1` listed first."""
    var size = pack.size()
    var sources = List[Source]()
    sources.append(hot(1, size))
    sources.append(hot(2, size))
    rig.upstream.add(pack, location(generation(1), size, sources^))


def _single(rig: Rig, pack: Pack) raises:
    """`pack` held by `h1` alone."""
    var size = pack.size()
    var sources = List[Source]()
    sources.append(hot(1, size))
    rig.upstream.add(pack, location(generation(1), size, sources^))


def _assert_pack_present(rig: Rig, pack: Pack) raises:
    """Every cell of `pack` present with its bytes."""
    var cells = Int(pack.size() // MIB)
    var want = List[CellState]()
    for _ in range(cells):
        want.append(CellState.PRESENT)
    assert_true(rig.cells(pack) == want, "every cell is present")
    assert_true(rig.entry_bytes(pack, 0, pack.size()) == pack.bytes(), "the entry holds the pack's bytes")


def _devices(rig: Rig) raises -> List[DeviceRef]:
    """The devices GETs went to, in order."""
    var out = List[DeviceRef]()
    var gets = rig.upstream.gets()
    for i in range(len(gets)):
        out.append(gets[i].source.device)
    return out^


def _assert_devices(rig: Rig, want: List[DeviceRef]) raises:
    assert_true(_devices(rig) == want, "the devices GETs went to, in order")


def _charge(n: UInt8) raises -> Charge:
    """The charge of one demand part on hot node `n`."""
    var devices = List[DeviceRef]()
    devices.append(DeviceRef.hot(n))
    return Charge(Class.DEMAND, 1, devices^, Optional[NodeId](NodeId(n)))


def _assert_charges(got: List[Charge], want: List[Charge], msg: String) raises:
    assert_equal(len(got), len(want), msg + ": the count of charges")
    for i in range(len(want)):
        assert_true(same_charge(got[i], want[i]), msg + ": charge " + String(i))


def _unavailable(pack: Pack, device: DeviceRef, retry_after_ms: UInt64, signals: DriveSignals) raises -> Script:
    """The answer 503 with `Retry-After` `retry_after_ms` and these signals,
    from `device`."""
    return Script.fail(UpstreamError.unavailable(pack.key(), device, retry_after_ms, signals))


def _transport(pack: Pack, device: DeviceRef) raises -> Script:
    return Script.fail(UpstreamError.transport(pack.key(), device, "connection reset"))


def _response(
    device: DeviceRef, first_byte_ms: Optional[UInt32], signals: DriveSignals, outcome: UInt8
) -> Observation:
    """A response observation of `device` (size class 0)."""
    return Observation.response(device, 0, first_byte_ms, signals, outcome)


def _network(n: UInt8) raises -> Observation:
    """The network observation of a part served instantly by hot node `n`."""
    return Observation.network(Optional[NodeId](NodeId(n)), 0)


def _no_byte() raises -> Optional[UInt32]:
    return Optional[UInt32]()


def _byte_at(ms: UInt32) raises -> Optional[UInt32]:
    return Optional[UInt32](ms)


def _same_signals(a: DriveSignals, b: DriveSignals) raises -> Bool:
    return (
        a.queue_wait_ms == b.queue_wait_ms
        and a.service_ms == b.service_ms
        and a.drive_queue == b.drive_queue
        and a.drive_state == b.drive_state
    )


def _same_observation(a: Observation, b: Observation) raises -> Bool:
    if a.kind != b.kind:
        return False
    if a.kind == OBSERVATION_RESPONSE:
        return (
            a.device == b.device
            and a.size_class == b.size_class
            and a.first_byte_ms == b.first_byte_ms
            and _same_signals(a.signals, b.signals)
            and a.outcome == b.outcome
        )
    return a.node == b.node and a.ms_per_mib == b.ms_per_mib


def _assert_observations(got: List[Observation], want: List[Observation], msg: String) raises:
    assert_equal(len(got), len(want), msg + ": the count of observations")
    for i in range(len(want)):
        assert_true(_same_observation(got[i], want[i]), msg + ": observation " + String(i))


def _assert_observations_of(
    rig: Rig, a: Observation, b: Observation, c: Observation
) raises:
    """The budget was told exactly these three observations, in order."""
    var want = List[Observation]()
    want.append(a.copy())
    want.append(b.copy())
    want.append(c.copy())
    _assert_observations(rig.budget.observations(), want, "the budget's observations")


def _assert_gets_armed(rig: Rig, gets: UInt64, kind: UInt8, armed: UInt32, msg: String) raises:
    """The GETs issued and the timers of `kind` armed are exactly these."""
    var s = rig.stats()
    assert_equal(s.total_gets(), gets, msg + ": total GETs")
    assert_equal(s.armed(kind), armed, msg + ": timers armed")


def _finish(mut rig: Rig, id: WaitId) raises -> WaitOutcome:
    """The ended outcome of a wait, and the wait ended."""
    var out = rig.outcome(id)
    assert_true(Bool(out), "the wait has an outcome")
    rig.engine.end_wait(id)
    return out.value()


def _wait_all(mut rig: Rig, pack: Pack) raises -> WaitOutcome:
    """A wait on all of `pack`, run to rest."""
    return rig.read(pack, pack.all(), ClientId(1))


def _ranges(*pairs: UInt64) raises -> List[ByteRange]:
    """The ranges of (offset, len) pairs given flat."""
    var out = List[ByteRange]()
    var i = 0
    while i + 1 < len(pairs):
        out.append(ByteRange(pairs[i], pairs[i + 1]))
        i += 2
    return out^


struct _OffDev(Copyable, Movable):
    var offset: UInt64
    var device: DeviceRef

    def __init__(out self, offset: UInt64, device: DeviceRef):
        self.offset = offset
        self.device = device


def _sorted_offdevs(rig: Rig, skip: Int) raises -> List[_OffDev]:
    """The (offset, device) of the GETs after the first `skip`, sorted."""
    var out = List[_OffDev]()
    var gets = rig.upstream.gets()
    for i in range(skip, len(gets)):
        out.append(_OffDev(gets[i].range.offset, gets[i].source.device))
    for i in range(1, len(out)):
        var j = i
        while j > 0 and (
            out[j].offset < out[j - 1].offset
            or (out[j].offset == out[j - 1].offset and out[j].device < out[j - 1].device)
        ):
            var t = out[j].copy()
            out[j] = out[j - 1].copy()
            out[j - 1] = t^
            j -= 1
    return out^


def _assert_offdevs(got: List[_OffDev], want: List[_OffDev], msg: String) raises:
    assert_equal(len(got), len(want), msg + ": the count of GETs")
    for i in range(len(want)):
        assert_equal(got[i].offset, want[i].offset, msg + ": offset " + String(i))
        assert_true(got[i].device == want[i].device, msg + ": device " + String(i))


def _hold_h1_headers(rig: Rig, gate: TestGate) raises:
    """The headers of the first GET to `h1` come only when `gate` has a
    permit."""
    var steps = List[SendStep]()
    steps.append(SendStep.hold(gate))
    rig.upstream.script_sends(_h1(), steps^)


# ---- The tests ----


def test_a_stall_before_the_first_byte_is_not_retried_before_the_pre_first_byte_timeout() raises:
    """A GET that has not answered is still alone at 1999 ms; at 2000 ms the
    retry goes to the other hot replica, whole, takes its own budget permit,
    and the stalled attempt is told to the budget.
    Catches: a retry before the pre-first-byte timeout or never, a retry that
    asks for less than the whole part, a retry without its own charge, or a
    wrong observation of the stalled or the retried attempt."""
    var rig = _rig()
    var pack = _pack()
    _replicas(rig, pack)
    rig.upstream.script(_h1(), Script.no_answer())
    var id = rig.wait(pack, pack.all(), ClientId(1))
    rig.run()
    _assert_gets_armed(rig, 1, TIMER_FIRST_BYTE, 1, "first byte timer pending")
    rig.advance(1_999)
    _assert_gets_armed(rig, 1, TIMER_FIRST_BYTE, 1, "no retry yet, the timeout is still pending")
    rig.advance(1)

    assert_equal(_finish(rig, id), WaitOutcome.ready())
    _assert_pack_present(rig, pack)
    _assert_devices(rig, [_h1(), _h2()])
    assert_true(
        rig.get_ranges(pack) == _ranges(0, 4 * MIB, 0, 4 * MIB),
        "the retry asks for the whole part again",
    )
    var stats = rig.stats()
    assert_equal(stats.gets(GET_GRID_PART), 1)
    assert_equal(stats.gets(GET_RETRY), 1)
    assert_equal(stats.stall_retries, 1)
    _assert_charges(
        rig.budget.charges(),
        [_charge(1), _charge(2)],
        "the retry took a budget permit for the other replica",
    )
    _assert_observations_of(
        rig,
        _response(_h1(), _no_byte(), DriveSignals.none(), OUTCOME_TRANSPORT),
        _response(_h2(), _byte_at(0), DriveSignals.none(), OUTCOME_SERVED),
        _network(2),
    )


def test_headers_with_a_queue_wait_restart_the_pre_first_byte_clock() raises:
    """Headers that carry a queue wait restart the pre-first-byte clock at the
    headers: the headers come at 1500 ms, so the stall is not retried at the
    original deadline of 2000 ms but at 3500 ms.
    Catches: a headers answer that says the request queued still timing out at
    the old deadline, or a restarted clock that fires early."""
    var rig = _rig()
    var pack = _pack()
    _replicas(rig, pack)
    var gate = TestGate()
    _hold_h1_headers(rig, gate)
    rig.upstream.script(_h1(), Script.hang(DriveSignals.queue_wait(50)))
    var id = rig.wait(pack, pack.all(), ClientId(1))
    rig.run()
    _assert_gets_armed(rig, 1, TIMER_FIRST_BYTE, 1, "first byte timer pending")
    rig.advance(1_500)
    gate.add(1)
    rig.run()
    assert_equal(rig.stats().armed(TIMER_FIRST_BYTE), 1)
    rig.advance(500)
    assert_equal(
        rig.stats().total_gets(), 1, "2000 ms is past the original deadline and the GET is still waited on"
    )
    rig.advance(1_499)
    assert_equal(rig.stats().total_gets(), 1, "3499 ms: not yet")
    rig.advance(1)
    assert_equal(rig.stats().gets(GET_RETRY), 1)

    assert_equal(_finish(rig, id), WaitOutcome.ready())
    _assert_pack_present(rig, pack)
    _assert_devices(rig, [_h1(), _h2()])


def test_headers_without_a_queue_wait_keep_the_original_pre_first_byte_deadline() raises:
    """The same late headers without a queue wait do not restart the clock:
    the part is retried at the original deadline of 2000 ms.
    Catches: headers without a queue wait that restart the pre-first-byte
    clock, and so retry late."""
    var rig = _rig()
    var pack = _pack()
    _replicas(rig, pack)
    var gate = TestGate()
    _hold_h1_headers(rig, gate)
    rig.upstream.script(_h1(), Script.hang(DriveSignals.none()))
    var id = rig.wait(pack, pack.all(), ClientId(1))
    rig.run()
    _assert_gets_armed(rig, 1, TIMER_FIRST_BYTE, 1, "first byte timer pending")
    rig.advance(1_500)
    gate.add(1)
    rig.run()
    assert_equal(rig.stats().armed(TIMER_FIRST_BYTE), 1)
    rig.advance(500)
    assert_equal(rig.stats().gets(GET_RETRY), 1)

    assert_equal(_finish(rig, id), WaitOutcome.ready())
    _assert_pack_present(rig, pack)
    _assert_devices(rig, [_h1(), _h2()])


def test_with_a_single_source_the_stall_retry_goes_to_the_same_source() raises:
    """With one source the retry goes to the same source again (a fresh
    connection), and the part is a retry in the counts.
    Catches: a stalled part with one source that is not retried, or a retry
    that goes to another source or is not counted as a retry."""
    var rig = _rig()
    var pack = _pack()
    _single(rig, pack)
    rig.upstream.script(_h1(), Script.no_answer())
    var id = rig.wait(pack, pack.all(), ClientId(1))
    rig.run()
    _assert_gets_armed(rig, 1, TIMER_FIRST_BYTE, 1, "first byte timer pending")
    rig.advance(2_000)

    assert_equal(_finish(rig, id), WaitOutcome.ready())
    _assert_pack_present(rig, pack)
    var gets = rig.upstream.gets()
    assert_equal(len(gets), 2)
    assert_true(gets[0].source == gets[1].source, "the same source twice")
    assert_equal(rig.stats().gets(GET_RETRY), 1)


def test_a_response_from_a_stalled_drive_is_retried_at_once() raises:
    """A drive whose headers say stalled ends the GET at once: the part is
    retried on the other replica without the clock moving at all.
    Catches: a drive that says stalled being waited on until a timeout, or a
    retry that needs the clock to move."""
    var rig = _rig()
    var pack = _pack()
    _replicas(rig, pack)
    rig.upstream.script(_h1(), Script.hang(DriveSignals.state(DRIVE_STALLED)))

    var outcome = _wait_all(rig, pack)

    assert_equal(outcome, WaitOutcome.ready())
    _assert_pack_present(rig, pack)
    _assert_devices(rig, [_h1(), _h2()])
    assert_equal(rig.clock.now_ns(), 0, "the clock never moved")
    assert_equal(rig.stats().stall_retries, 1)


def test_a_stall_after_the_first_byte_retries_after_the_stall_timeout_for_the_missing_cells() raises:
    """After the first byte a stall is timed out after the 500 ms floor, not
    2000 ms, and the retry asks only for the cells not yet delivered,
    beginning at the first missing cell.
    Catches: a stall after the first byte timed out at the pre-first-byte
    deadline or too early, or a retry that fetches again the cells already
    delivered."""
    var rig = _rig()
    var pack = _pack()
    _replicas(rig, pack)
    rig.upstream.script(_h1(), Script.stall_after(Int(MIB)))
    var id = rig.wait(pack, pack.all(), ClientId(1))
    rig.run()
    assert_equal(rig.stats().cells_published, 1)
    assert_equal(rig.stats().armed(TIMER_STALL), 1)
    rig.advance(499)
    _assert_gets_armed(rig, 1, TIMER_STALL, 1, "499 ms of silence is below the stall timeout")
    rig.advance(1)

    assert_equal(_finish(rig, id), WaitOutcome.ready())
    _assert_pack_present(rig, pack)
    _assert_devices(rig, [_h1(), _h2()])
    assert_true(
        rig.get_ranges(pack) == _ranges(0, 4 * MIB, MIB, 3 * MIB),
        "the retry begins at the first missing cell",
    )
    var stats = rig.stats()
    assert_equal(stats.stall_retries, 1)
    assert_equal(stats.cells_published, 4, "no cell was published twice")
    assert_equal(stats.bytes_fetched, 4 * MIB, "no delivered cell was fetched again")
    assert_equal(stats.bytes_wasted, 0)
    _assert_observations_of(
        rig,
        _response(_h1(), _byte_at(0), DriveSignals.none(), OUTCOME_SERVED),
        _response(_h2(), _byte_at(0), DriveSignals.none(), OUTCOME_SERVED),
        _network(2),
    )


def test_a_truncated_body_is_retried_at_once_for_the_missing_cells() raises:
    """A stream that ends with a transport error after some bytes is retried
    at once, for the cells not yet delivered only; the partly received cell
    is dropped and counted wasted.
    Catches: a truncated body that waits for a timer, a retry that re-fetches
    delivered cells, or a dropped half cell that is not counted wasted."""
    var rig = _rig()
    var pack = _pack()
    _replicas(rig, pack)
    rig.upstream.script(_h1(), Script.truncate(Int(MIB) + 1_000))

    var outcome = _wait_all(rig, pack)

    assert_equal(outcome, WaitOutcome.ready())
    _assert_pack_present(rig, pack)
    _assert_devices(rig, [_h1(), _h2()])
    assert_true(rig.get_ranges(pack) == _ranges(0, 4 * MIB, MIB, 3 * MIB))
    var stats = rig.stats()
    assert_equal(stats.bytes_wasted, 1_000, "the half cell was dropped")
    assert_equal(stats.cells_published, 4)
    assert_equal(rig.clock.now_ns(), 0, "the clock never moved")
    _assert_observations_of(
        rig,
        _response(_h1(), _byte_at(0), DriveSignals.none(), OUTCOME_SERVED),
        _response(_h2(), _byte_at(0), DriveSignals.none(), OUTCOME_SERVED),
        _network(2),
    )


def test_a_transport_error_is_retried_at_once_on_the_other_replica() raises:
    """A transport error before any byte is retried at once on the other
    replica, and told to the budget as a transport outcome.
    Catches: a transport error that waits on a timer, a retry on the same
    replica, or a transport error told to the budget as another outcome."""
    var rig = _rig()
    var pack = _pack()
    _replicas(rig, pack)
    rig.upstream.script(_h1(), _transport(pack, _h1()))

    var outcome = _wait_all(rig, pack)

    assert_equal(outcome, WaitOutcome.ready())
    _assert_pack_present(rig, pack)
    _assert_devices(rig, [_h1(), _h2()])
    assert_true(rig.get_ranges(pack) == _ranges(0, 4 * MIB, 0, 4 * MIB))
    assert_equal(rig.clock.now_ns(), 0, "the clock never moved")
    _assert_observations_of(
        rig,
        _response(_h1(), _no_byte(), DriveSignals.none(), OUTCOME_TRANSPORT),
        _response(_h2(), _byte_at(0), DriveSignals.none(), OUTCOME_SERVED),
        _network(2),
    )


def test_a_503_waits_its_retry_after_before_the_retry() raises:
    """A 503 with `Retry-After` 3000 ms is not retried before 3000 ms (a
    backoff timer is armed), is told to the budget as busy, and is retried on
    the other replica once the time has passed.
    Catches: a 503 retried before its Retry-After, a 503 counted as a stall,
    or a 503 not told to the budget as busy."""
    var rig = _rig()
    var pack = _pack()
    _replicas(rig, pack)
    rig.upstream.script(_h1(), _unavailable(pack, _h1(), 3_000, DriveSignals.none()))
    var id = rig.wait(pack, pack.all(), ClientId(1))
    rig.run()
    _assert_gets_armed(rig, 1, TIMER_BACKOFF, 1, "the backoff is armed")
    rig.advance(2_999)
    _assert_gets_armed(rig, 1, TIMER_BACKOFF, 1, "no retry before the Retry-After")
    rig.advance(1)

    assert_equal(_finish(rig, id), WaitOutcome.ready())
    _assert_pack_present(rig, pack)
    _assert_devices(rig, [_h1(), _h2()])
    assert_equal(rig.stats().stall_retries, 0, "a 503 is not a stall")
    _assert_observations_of(
        rig,
        _response(_h1(), _no_byte(), DriveSignals.none(), OUTCOME_BUSY),
        _response(_h2(), _byte_at(0), DriveSignals.none(), OUTCOME_SERVED),
        _network(2),
    )


def test_a_503_marks_the_device_busy_so_the_next_part_avoids_it_until_the_busy_window_ends() raises:
    """A device that answered 503 is the last choice for the next part until
    the busy window (2 s) has passed: at 1000 ms a new pack goes first to the
    other replica, at 2000 ms the first listed replica is the first choice
    again.
    Catches: a 503 that does not mark the device busy, or a busy mark that
    outlasts its window."""
    var rig = _rig()
    var a = Pack.new("retries/busy-a", 4 * MIB, 7)
    var b = Pack.new("retries/busy-b", 4 * MIB, 8)
    var c = Pack.new("retries/busy-c", 4 * MIB, 9)
    _replicas(rig, a)
    _replicas(rig, b)
    _replicas(rig, c)
    rig.upstream.script(_h1(), _unavailable(a, _h1(), 1_000, DriveSignals.none()))
    var id = rig.wait(a, a.all(), ClientId(1))
    rig.run()
    _assert_gets_armed(rig, 1, TIMER_BACKOFF, 1, "the backoff is armed")
    rig.advance(1_000)
    assert_equal(_finish(rig, id), WaitOutcome.ready())
    assert_equal(_wait_all(rig, b), WaitOutcome.ready())
    rig.advance(1_000)
    assert_equal(_wait_all(rig, c), WaitOutcome.ready())

    var gets = rig.upstream.gets()
    var keys: List[String] = [a.key(), a.key(), b.key(), c.key()]
    var devices: List[DeviceRef] = [_h1(), _h2(), _h2(), _h1()]
    assert_equal(len(gets), 4)
    for i in range(4):
        assert_equal(gets[i].key, keys[i], "b avoids the busy h1; c, after the window, goes to h1 again")
        assert_true(
            gets[i].source.device == devices[i], "b avoids the busy h1; c, after the window, goes to h1 again"
        )


def _not_load_503(drive_state: UInt8) raises:
    var rig = _rig()
    var pack = _pack()
    _replicas(rig, pack)
    var signals = DriveSignals.state(drive_state)
    rig.upstream.script(_h1(), _unavailable(pack, _h1(), 5_000, signals))

    var outcome = _wait_all(rig, pack)

    assert_equal(outcome, WaitOutcome.ready())
    _assert_pack_present(rig, pack)
    _assert_devices(rig, [_h1(), _h2()])
    assert_equal(rig.clock.now_ns(), 0, "the clock never moved")
    _assert_observations_of(
        rig,
        _response(_h1(), _no_byte(), signals, OUTCOME_NOT_LOAD),
        _response(_h2(), _byte_at(0), DriveSignals.none(), OUTCOME_SERVED),
        _network(2),
    )


def test_a_503_from_a_stalled_drive_is_retried_at_once_and_is_not_a_load_signal() raises:
    """A 503 whose drive says stalled is not a load signal and not waited on:
    it is retried at once on the other replica (its Retry-After is ignored)
    and told to the budget as not load.
    Catches: a 503 from a stalled drive that waits its Retry-After, or one
    taken for load."""
    _not_load_503(DRIVE_STALLED)


def test_a_503_from_an_indexing_drive_is_retried_at_once_and_is_not_a_load_signal() raises:
    """A 503 whose drive says indexing is not a load signal and not waited
    on: it is retried at once on the other replica and told to the budget as
    not load.
    Catches: a 503 from an indexing drive that waits its Retry-After, or one
    taken for load."""
    _not_load_503(DRIVE_INDEXING)


def _decrease_state_then(pack: Pack, var second: Script) raises:
    var rig = _rig()
    _single(rig, pack)
    rig.upstream.script(_h1(), _unavailable(pack, _h1(), 1_000, DriveSignals.none()))
    rig.upstream.script(_h1(), second^)
    var id = rig.wait(pack, pack.all(), ClientId(1))
    rig.run()
    _assert_gets_armed(rig, 1, TIMER_BACKOFF, 1, "the backoff is armed")
    rig.advance(1_000)

    assert_equal(_finish(rig, id), WaitOutcome.ready())
    _assert_pack_present(rig, pack)
    _assert_devices(rig, [_h1(), _h1(), _h1()])
    assert_equal(rig.clock.now_ns(), 1_000 * 1_000_000, "only the Retry-After was waited for")


def test_in_a_decrease_state_a_transport_error_is_retried_at_once() raises:
    """While the only drive is in a decrease state (it answered 503 1000 ms
    ago, the busy window is 2000 ms) a transport error is still retried at
    once: the clock moves only for the Retry-After.
    Catches: a transport error that waits while its drive is in a decrease
    state."""
    var pack = _pack()
    _decrease_state_then(pack, _transport(pack, _h1()))


def test_in_a_decrease_state_a_stalled_response_is_retried_at_once() raises:
    """While the only drive is in a decrease state a response that says
    stalled is still retried at once.
    Catches: a stalled response that waits while its drive is in a decrease
    state."""
    var pack = _pack()
    _decrease_state_then(pack, Script.hang(DriveSignals.state(DRIVE_STALLED)))


def test_two_parts_stalling_on_one_drive_get_one_stall_retry_per_window() raises:
    """Two parts stalling on the same drive at the same moment: the first is
    retried at once, the second waits for the 2 s window (a backoff timer)
    and is retried when it has passed.
    Catches: two stall retries on one drive inside the window, or a second
    retry that is dropped instead of waiting."""
    var rig = _rig_of_two_parts(2)
    var pack = _pack8()
    _replicas(rig, pack)
    rig.upstream.script(_h1(), Script.no_answer())
    rig.upstream.script(_h1(), Script.no_answer())
    var id = rig.wait(pack, pack.all(), ClientId(1))
    rig.run()
    _assert_gets_armed(rig, 2, TIMER_FIRST_BYTE, 2, "two GETs wait on their first byte")
    rig.advance(2_000)
    assert_equal(rig.stats().gets(GET_RETRY), 1)
    assert_equal(rig.stats().armed(TIMER_BACKOFF), 1)
    rig.advance(1_999)
    assert_equal(rig.stats().gets(GET_RETRY), 1, "the second stall retry waits for the window")
    assert_equal(rig.stats().armed(TIMER_BACKOFF), 1, "the second stall retry waits for the window")
    rig.advance(1)

    assert_equal(_finish(rig, id), WaitOutcome.ready())
    _assert_pack_present(rig, pack)
    _assert_offdevs(
        _sorted_offdevs(rig, 2),
        [_OffDev(0, _h2()), _OffDev(4 * MIB, _h2())],
        "both parts were retried on the other replica",
    )
    assert_equal(rig.stats().stall_retries, 2)


def test_stalls_on_two_different_drives_are_each_retried_at_once() raises:
    """The window belongs to a drive: parts stalling on two different drives
    are both retried at once, on their own source again (each holds a
    different half of the object).
    Catches: a stall window that spans drives, so the second drive's retry
    waits."""
    var rig = _rig_of_two_parts(2)
    var pack = _pack8()
    var second_half = hot(2, 0)
    second_half.extent = ByteRange(4 * MIB, 4 * MIB)
    var sources = List[Source]()
    sources.append(hot(1, 4 * MIB))
    sources.append(second_half^)
    rig.upstream.add(pack, location(generation(1), pack.size(), sources^))
    rig.upstream.script(_h1(), Script.no_answer())
    rig.upstream.script(_h2(), Script.no_answer())
    var id = rig.wait(pack, pack.all(), ClientId(1))
    rig.run()
    _assert_gets_armed(rig, 2, TIMER_FIRST_BYTE, 2, "two GETs wait on their first byte")
    rig.advance(2_000)

    assert_equal(_finish(rig, id), WaitOutcome.ready())
    _assert_pack_present(rig, pack)
    _assert_offdevs(
        _sorted_offdevs(rig, 0),
        [
            _OffDev(0, _h1()), _OffDev(0, _h1()), _OffDev(4 * MIB, _h2()), _OffDev(4 * MIB, _h2())
        ],
        "every part retried on its own source",
    )
    assert_equal(rig.stats().stall_retries, 2)
    assert_equal(rig.stats().armed(TIMER_BACKOFF), 0)


def test_a_stall_retry_on_a_drive_is_not_delayed_once_its_window_has_passed() raises:
    """A second stall on the same drive exactly one window after its last
    stall retry is retried at once: the window is a floor between two stall
    retries of a drive, not a penalty.
    Catches: a second stall retry on a drive that is delayed (a backoff
    timer) although the window has passed."""
    var rig = _rig()
    var pack = _pack()
    _single(rig, pack)
    rig.upstream.script(_h1(), Script.no_answer())
    rig.upstream.script(_h1(), Script.no_answer())
    var id = rig.wait(pack, pack.all(), ClientId(1))
    rig.run()
    _assert_gets_armed(rig, 1, TIMER_FIRST_BYTE, 1, "first byte timer pending")
    rig.advance(2_000)
    _assert_gets_armed(rig, 2, TIMER_FIRST_BYTE, 1, "the retry waits on its first byte")
    rig.advance(2_000)

    assert_equal(_finish(rig, id), WaitOutcome.ready())
    _assert_pack_present(rig, pack)
    _assert_devices(rig, [_h1(), _h1(), _h1()])
    var stats = rig.stats()
    assert_equal(stats.stall_retries, 2)
    assert_equal(stats.armed(TIMER_BACKOFF), 0)


def test_a_stalled_cold_shard_is_retried_as_a_degraded_read() raises:
    """A cold shard part that stalls is retried as a degraded read (the
    reconstructor on another node reading the stripe's other drives), which
    takes one charge per source drive.
    Catches: a cold shard that retries on the same drive instead of a
    degraded read, or a degraded retry charged to the wrong devices."""
    var rig = Rig(4, _config())
    var pack = _pack()
    var size = pack.size()
    var sources = List[DeviceRef]()
    sources.append(drive(2, 6))
    sources.append(drive(3, 7))
    var locations = List[Source]()
    locations.append(cold(1, 5, 0, size))
    locations.append(degraded(9, sources, 0, size))
    rig.upstream.add(pack, location(generation(1), size, locations^))
    rig.upstream.script(drive(1, 5), Script.no_answer())
    var id = rig.wait(pack, pack.all(), ClientId(1))
    rig.run()
    _assert_gets_armed(rig, 1, TIMER_FIRST_BYTE, 1, "first byte timer pending")
    rig.advance(2_000)

    assert_equal(_finish(rig, id), WaitOutcome.ready())
    _assert_pack_present(rig, pack)
    var gets = rig.upstream.gets()
    assert_equal(len(gets), 2)
    assert_equal(gets[0].source.kind, SOURCE_COLD)
    assert_equal(gets[1].source.kind, SOURCE_DEGRADED)
    assert_true(gets[1].range == gets[0].range, "the whole part again")
    var first_devices = List[DeviceRef]()
    first_devices.append(drive(1, 5))
    var want = List[Charge]()
    want.append(Charge(Class.DEMAND, 1, first_devices^, Optional[NodeId](NodeId(1))))
    want.append(Charge(Class.DEMAND, 2, sources.copy(), Optional[NodeId](NodeId(9))))
    _assert_charges(rig.budget.charges(), want, "the degraded retry is charged to the stripe's source drives")


def test_after_max_attempts_the_engine_asks_locate_again_and_continues_when_found() raises:
    """After three failed attempts the engine asks LOCATE again, and on a hit
    continues: the fourth GET (a retry like the others) succeeds and the part
    completes.
    Catches: no LOCATE after the attempts ran out, or a part that does not
    continue once the location is found."""
    var rig = _rig()
    var pack = _pack()
    _replicas(rig, pack)
    rig.upstream.script(_h1(), _transport(pack, _h1()))
    rig.upstream.script(_h1(), _transport(pack, _h1()))
    rig.upstream.script(_h2(), _transport(pack, _h2()))

    var outcome = _wait_all(rig, pack)

    assert_equal(outcome, WaitOutcome.ready())
    _assert_pack_present(rig, pack)
    _assert_devices(rig, [_h1(), _h2(), _h1(), _h2()])
    var stats = rig.stats()
    assert_equal(stats.gets(GET_GRID_PART), 1)
    assert_equal(stats.gets(GET_RETRY), 3)
    assert_equal(stats.locates, 2, "the first LOCATE and the one after three failures")
    var locates = rig.upstream.locates()
    assert_equal(len(locates), 2)
    assert_equal(locates[0], pack.key())
    assert_equal(locates[1], pack.key())


def test_attempts_that_keep_failing_past_unavailable_wait_end_in_eio_and_the_entry_resumes() raises:
    """Attempts that keep failing past `unavailable_wait` (10 minutes) end in
    EIO for the waiter while the location keeps being found (one more LOCATE
    after the first three failures), and the entry stays resumable: a later
    wait fetches the cells again and is Ready.
    Catches: a fill that retries past unavailable_wait, or one that cannot
    resume after its EIO, or cells lost instead of released."""
    var rig = _rig()
    var pack = _pack()
    _single(rig, pack)
    for _ in range(6):
        rig.upstream.script(_h1(), _unavailable(pack, _h1(), 300_000, DriveSignals.none()))
    var id = rig.wait(pack, pack.all(), ClientId(1))
    rig.run()
    var gets_at: List[UInt64] = [1, 2, 4, 5]
    for i in range(len(gets_at)):
        _assert_gets_armed(rig, gets_at[i], TIMER_BACKOFF, 1, "a backoff after GET " + String(gets_at[i]))
        rig.advance(300_000)

    assert_equal(_finish(rig, id), WaitOutcome.eio(0))
    var stats = rig.stats()
    assert_equal(stats.total_gets(), 6)
    assert_equal(stats.locates, 2, "one LOCATE when the attempts first ran out")
    assert_equal(stats.cells_published, 0)
    var absent = List[CellState]()
    for _ in range(4):
        absent.append(CellState.ABSENT)
    assert_true(rig.cells(pack) == absent, "the cells are released, not lost")

    assert_equal(_wait_all(rig, pack), WaitOutcome.ready())
    _assert_pack_present(rig, pack)
    assert_equal(rig.stats().total_gets(), 7)


def test_a_served_part_is_observed_with_its_first_byte_time() raises:
    """The first-byte time of a served part is told to the budget in ms of the
    injected clock (40 ms here), with the part's signals, and the finished
    part's network time follows.
    Catches: a first-byte time told in the wrong unit or not at all, wrong
    signals or outcome in the observation, or a missing network sample."""
    var rig = _rig()
    var pack = _pack()
    _replicas(rig, pack)
    var gate = TestGate()
    rig.upstream.script(_h1(), Script.gated(gate))
    var id = rig.wait(pack, pack.all(), ClientId(1))
    rig.run()
    _assert_gets_armed(rig, 1, TIMER_FIRST_BYTE, 1, "first byte timer pending")
    rig.advance(40)
    gate.add(1)
    rig.run()

    assert_equal(_finish(rig, id), WaitOutcome.ready())
    _assert_pack_present(rig, pack)
    _assert_devices(rig, [_h1()])
    var want = List[Observation]()
    want.append(_response(_h1(), _byte_at(40), DriveSignals.none(), OUTCOME_SERVED))
    want.append(_network(1))
    _assert_observations(rig.budget.observations(), want, "the budget's observations")


def test_a_retry_waits_for_a_budget_permit_behind_a_part_already_waiting() raises:
    """A retry waits for a budget permit like any part: with one permit, the
    part of the pack's other half that was already waiting is served first,
    and only then the retry of the stalled part.
    Catches: a retry that does not take a budget permit, or one that goes
    ahead of a part already waiting for the permit."""
    var rig = _rig_of_two_parts(1)
    var pack = _pack8()
    _replicas(rig, pack)
    rig.upstream.script(_h1(), Script.no_answer())
    var id = rig.wait(pack, pack.all(), ClientId(1))
    rig.run()
    _assert_gets_armed(rig, 1, TIMER_FIRST_BYTE, 1, "first byte timer pending")
    _assert_charges(
        rig.budget.charges(),
        [_charge(1), _charge(1)],
        "the second part queued for the permit the stalled one holds",
    )
    rig.advance(2_000)

    assert_equal(_finish(rig, id), WaitOutcome.ready())
    _assert_pack_present(rig, pack)
    _assert_devices(rig, [_h1(), _h1(), _h2()])
    assert_true(
        rig.get_ranges(pack) == _ranges(0, 4 * MIB, 4 * MIB, 4 * MIB, 0, 4 * MIB),
        "the waiting part went before the retry",
    )
    _assert_charges(
        rig.budget.charges(),
        [_charge(1), _charge(1), _charge(2)],
        "the retry was charged after the part already waiting",
    )
    var stats = rig.stats()
    assert_equal(stats.gets(GET_GRID_PART), 2)
    assert_equal(stats.gets(GET_RETRY), 1)


def main() raises:
    test_a_stall_before_the_first_byte_is_not_retried_before_the_pre_first_byte_timeout()
    print("a_stall_before_the_first_byte_is_not_retried_before_the_pre_first_byte_timeout: PASS")
    test_headers_with_a_queue_wait_restart_the_pre_first_byte_clock()
    print("headers_with_a_queue_wait_restart_the_pre_first_byte_clock: PASS")
    test_headers_without_a_queue_wait_keep_the_original_pre_first_byte_deadline()
    print("headers_without_a_queue_wait_keep_the_original_pre_first_byte_deadline: PASS")
    test_with_a_single_source_the_stall_retry_goes_to_the_same_source()
    print("with_a_single_source_the_stall_retry_goes_to_the_same_source: PASS")
    test_a_response_from_a_stalled_drive_is_retried_at_once()
    print("a_response_from_a_stalled_drive_is_retried_at_once: PASS")
    test_a_stall_after_the_first_byte_retries_after_the_stall_timeout_for_the_missing_cells()
    print("a_stall_after_the_first_byte_retries_after_the_stall_timeout_for_the_missing_cells: PASS")
    test_a_truncated_body_is_retried_at_once_for_the_missing_cells()
    print("a_truncated_body_is_retried_at_once_for_the_missing_cells: PASS")
    test_a_transport_error_is_retried_at_once_on_the_other_replica()
    print("a_transport_error_is_retried_at_once_on_the_other_replica: PASS")
    test_a_503_waits_its_retry_after_before_the_retry()
    print("a_503_waits_its_retry_after_before_the_retry: PASS")
    test_a_503_marks_the_device_busy_so_the_next_part_avoids_it_until_the_busy_window_ends()
    print("a_503_marks_the_device_busy_so_the_next_part_avoids_it_until_the_busy_window_ends: PASS")
    test_a_503_from_a_stalled_drive_is_retried_at_once_and_is_not_a_load_signal()
    print("a_503_from_a_stalled_drive_is_retried_at_once_and_is_not_a_load_signal: PASS")
    test_a_503_from_an_indexing_drive_is_retried_at_once_and_is_not_a_load_signal()
    print("a_503_from_an_indexing_drive_is_retried_at_once_and_is_not_a_load_signal: PASS")
    test_in_a_decrease_state_a_transport_error_is_retried_at_once()
    print("in_a_decrease_state_a_transport_error_is_retried_at_once: PASS")
    test_in_a_decrease_state_a_stalled_response_is_retried_at_once()
    print("in_a_decrease_state_a_stalled_response_is_retried_at_once: PASS")
    test_two_parts_stalling_on_one_drive_get_one_stall_retry_per_window()
    print("two_parts_stalling_on_one_drive_get_one_stall_retry_per_window: PASS")
    test_stalls_on_two_different_drives_are_each_retried_at_once()
    print("stalls_on_two_different_drives_are_each_retried_at_once: PASS")
    test_a_stall_retry_on_a_drive_is_not_delayed_once_its_window_has_passed()
    print("a_stall_retry_on_a_drive_is_not_delayed_once_its_window_has_passed: PASS")
    test_a_stalled_cold_shard_is_retried_as_a_degraded_read()
    print("a_stalled_cold_shard_is_retried_as_a_degraded_read: PASS")
    test_after_max_attempts_the_engine_asks_locate_again_and_continues_when_found()
    print("after_max_attempts_the_engine_asks_locate_again_and_continues_when_found: PASS")
    test_attempts_that_keep_failing_past_unavailable_wait_end_in_eio_and_the_entry_resumes()
    print("attempts_that_keep_failing_past_unavailable_wait_end_in_eio_and_the_entry_resumes: PASS")
    test_a_served_part_is_observed_with_its_first_byte_time()
    print("a_served_part_is_observed_with_its_first_byte_time: PASS")
    test_a_retry_waits_for_a_budget_permit_behind_a_part_already_waiting()
    print("a_retry_waits_for_a_budget_permit_behind_a_part_already_waiting: PASS")
