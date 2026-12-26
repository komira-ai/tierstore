# =============================================================================
# test_hash_lane.mojo: the bounded hash lane (hash_lane.mojo).
#
# The cases follow the Rust release's crates/tierstore-hashpool tests
# (tests/verify.rs and src/shared_tests.rs) where they still apply:
#   only_the_corrupt_cells_of_a_pack_fail_whatever_the_order_they_arrive_in,
#   a_cell_is_judged_on_its_exact_bytes_not_a_padded_cell,
#   recheck_cells_are_judged_like_fills_and_counted_apart,
#   a_pool_runs_the_threads_it_was_asked_for_and_stops_them_when_dropped,
#   a_measured_pool_runs_between_one_thread_and_one_per_cpu, and the bound,
#   the order and the counts of shared_tests.rs.
# Not ported: the waiters (`Admit`, `grant`, `pause_wait_ms`): nothing waits in
# the lane, `submit` hands the job back instead, and the cases of the bound
# below say so.
#
# Hashes are held in flight by a `CellHasher` that records the thread that
# called it and waits on a gate the test opens. Waits are spins on an atomic
# with no deadline: a job that never runs is a hang, which the build's test time
# limit stops. No case reads the time. The lanes run on the default backend,
# `PARKING_BACKEND` (epoll on Linux, kqueue on macOS), the one a node runs.
# =============================================================================

from std.atomic import Atomic
from std.memory import ArcPointer
from std.testing import TestSuite, assert_equal, assert_false, assert_true

from clock import ManualClock
from containers.slab import Slab
from crypto import Sha256, hex_lower_array_32, sha256
from libc.posix import _thread_self
from sync import SpinMutex

from tierstore_cache.hash_lane import (
    ByPriority,
    CellHasher,
    CellJob,
    HashLane,
    HashSubmission,
    HashTicket,
    Sha256Cells,
    Verdict,
    VerifyPriority,
    start_measured_lane,
)
from tierstore_cache.hash_plan import (
    QUEUE_CELLS,
    RECHECK_CELLS,
    BytesPerSec,
    DEFAULT_TARGET_RATE,
    hash_threads,
)

comptime CELL: Int = 1 << 20


# -----------------------------------------------------------------------------
# Fixtures
# -----------------------------------------------------------------------------


struct _Probe(Movable):
    """What the test and its gated hasher share: the gate, how many calls
    entered, the thread of each call and the first byte of each cell, in the
    order the calls entered."""

    var lock: SpinMutex
    var open: Atomic[Int32]
    var entered: Atomic[Int64]
    var threads: List[UInt64]
    var order: List[UInt8]

    def __init__(out self, open: Bool):
        self.lock = SpinMutex()
        self.open = Atomic[Int32](Int32(1) if open else Int32(0))
        self.entered = Atomic[Int64](Int64(0))
        self.threads = List[UInt64]()
        self.order = List[UInt8]()


struct _Gated(CellHasher):
    """Hashes with SHA-256 once the gate is open; before that it records the
    calling thread and the cell's first byte and waits."""

    var _probe: ArcPointer[_Probe]

    def __init__(out self, probe: ArcPointer[_Probe]):
        self._probe = ArcPointer[_Probe](copy=probe)

    def digest_of(self, bytes: Span[UInt8, _]) -> Array[UInt8, 32]:
        var probe = ArcPointer[_Probe](copy=self._probe)
        var me = _thread_self()
        probe[].lock.lock()
        var known = False
        for t in probe[].threads:
            if t == me:
                known = True
        if not known:
            probe[].threads.append(me)
        if len(bytes) > 0:
            probe[].order.append(bytes[0])
        else:
            probe[].order.append(UInt8(255))
        probe[].lock.unlock()
        _ = probe[].entered.fetch_add(Int64(1))
        while probe[].open.load() == Int32(0):
            pass
        return sha256(bytes)


def _wait_entered(probe: ArcPointer[_Probe], want: Int64):
    while probe[].entered.load() < want:
        pass


def _open(probe: ArcPointer[_Probe]):
    probe[].open.store(Int32(1))


def _digest(bytes: List[UInt8]) -> Array[UInt8, 32]:
    """The SHA-256 of `bytes` by the streaming hasher, a second path beside
    the one-shot call the lane's hasher makes."""
    var h = Sha256()
    h.update(bytes)
    var out = Array[UInt8, 32](fill=0)
    h.finalize_into(out)
    return out^


def _cell_bytes(label: UInt8, length: Int = 16) -> List[UInt8]:
    """`length` bytes whose first is `label`."""
    var out = List[UInt8]()
    for i in range(length):
        if i == 0:
            out.append(label)
        else:
            out.append(UInt8((i * 7 + Int(label)) % 251))
    return out^


def _job(label: UInt8, priority: VerifyPriority, corrupt: Bool = False) -> CellJob:
    """A cell numbered `label` whose first byte is `label`, with the right
    SHA-256, or one bit off when `corrupt`."""
    var bytes = _cell_bytes(label)
    var expected = _digest(bytes)
    if corrupt:
        expected[0] = expected[0] ^ UInt8(1)
    return CellJob(UInt32(label), expected^, bytes^, priority)


def _judge[
    H: CellHasher
](mut lane: HashLane[H], var job: CellJob) raises -> Verdict:
    """Submits `job` to an idle lane and waits for its verdict."""
    var sub = lane.submit(job^)
    assert_true(sub.accepted())
    return sub.take_ticket().wait().verdict


def _expect(
    mut lane: HashLane[Sha256Cells],
    bytes: List[UInt8],
    digest_of: List[UInt8],
    want: Verdict,
) raises:
    """Judges `bytes` against the digest of `digest_of`."""
    var job = CellJob(
        UInt32(0), _digest(digest_of), bytes.copy(), VerifyPriority.FILL
    )
    assert_equal(_judge(lane, job^), want)


def _submit_all_fills(
    mut lane: HashLane[_Gated], count: Int, mut tickets: Slab[HashTicket]
) raises:
    for i in range(count):
        var sub = lane.submit(_job(UInt8(i), VerifyPriority.FILL))
        assert_true(sub.accepted())
        tickets.append(sub.take_ticket())


def _finish(mut tickets: Slab[HashTicket]) raises:
    """Waits for every ticket and checks each cell matched."""
    while len(tickets) > 0:
        var done = tickets.take_at(0).wait()
        assert_equal(done.verdict, Verdict.MATCH)


def _message_of_take_job(mut sub: HashSubmission) -> String:
    try:
        _ = sub.take_job()
    except e:
        return String(e)
    return String()


def _message_of_take_ticket(mut sub: HashSubmission) -> String:
    try:
        _ = sub.take_ticket()
    except e:
        return String(e)
    return String()


def _start_message(threads: Int) -> String:
    try:
        var lane = HashLane[Sha256Cells].start(threads, Sha256Cells())
        lane.shutdown()
    except e:
        return String(e)
    return String()


def _pack(length: Int) -> List[UInt8]:
    """`length` bytes that differ from cell to cell."""
    var out = List[UInt8]()
    for i in range(length):
        out.append(UInt8(((i % 251) ^ (i // CELL)) & 255))
    return out^


def _slice(bytes: List[UInt8], start: Int, end: Int) -> List[UInt8]:
    var out = List[UInt8]()
    for i in range(start, end):
        out.append(bytes[i])
    return out^


def _end_of(cell: Int, length: Int) -> Int:
    var end = (cell + 1) * CELL
    if end > length:
        return length
    return end


def _pack_job(
    bytes: List[UInt8], digests: List[UInt8], cell: Int
) -> CellJob:
    """The job of `cell` of a pack: `bytes` as given, the digest of the
    table `digests` (32 bytes a cell)."""
    var expected = Array[UInt8, 32](fill=0)
    for i in range(32):
        expected[i] = digests[cell * 32 + i]
    return CellJob(
        UInt32(cell),
        expected^,
        _slice(bytes, cell * CELL, _end_of(cell, len(bytes))),
        VerifyPriority.FILL,
    )


# -----------------------------------------------------------------------------
# Cases
# -----------------------------------------------------------------------------


def test_a_lane_runs_exactly_the_threads_it_was_asked_for() raises:
    """Three threads, 32 cells (the slot bound) submitted while every hash
    waits on a closed gate: all are admitted, exactly three hashes enter (the
    other 29 are queued), and once the gate opens all 32 verdicts are right and
    the hashes ran on exactly three distinct threads, none of them the test's.
    A lane that started a thread per cell would show 32 threads, since all 32
    are in flight at once; the count is 3 before and after. Catches: a lane
    that adds a thread per cell or per burst, runs the hash on the caller's
    thread, or loses a cell."""
    var probe = ArcPointer[_Probe](_Probe(open=False))
    var lane = HashLane[_Gated].start(3, _Gated(probe))
    assert_equal(lane.threads(), 3)
    var tickets = Slab[HashTicket](QUEUE_CELLS)
    _submit_all_fills(lane, QUEUE_CELLS, tickets)
    _wait_entered(probe, Int64(3))
    var held = lane.stats()
    assert_equal(held.busy, 3)
    assert_equal(held.queued, QUEUE_CELLS - 3)
    assert_equal(held.held, QUEUE_CELLS)
    assert_equal(held.high_water, QUEUE_CELLS)
    _open(probe)
    _finish(tickets)
    assert_equal(len(probe[].threads), 3)
    var me = _thread_self()
    for t in probe[].threads:
        assert_true(t != me)
    assert_equal(probe[].entered.load(), Int64(QUEUE_CELLS))
    assert_equal(lane.threads(), 3)
    lane.shutdown()


def test_the_planned_thread_count_sizes_the_lane() raises:
    """500 MB/s on a 290 MB/s core with 88 CPUs plans 3 threads, and a lane
    started with that number runs 3 and judges a cell. Catches: a lane whose
    size is not the plan's, or a plan the lane cannot start."""
    var n = hash_threads(
        DEFAULT_TARGET_RATE, BytesPerSec(UInt64(290_000_000)), 88
    )
    assert_equal(n, 3)
    var lane = HashLane[Sha256Cells].start(n, Sha256Cells())
    assert_equal(lane.threads(), 3)
    assert_equal(_judge(lane, _job(UInt8(1), VerifyPriority.FILL)), Verdict.MATCH)
    lane.shutdown()


def test_a_measured_lane_runs_the_threads_the_measurement_plans() raises:
    """A clock that never moves makes the measurement hash 256 cells in "1
    ms", a rate far above the target, so the plan is one thread, whatever the
    CPUs. Catches: a measured start that ignores the measurement or the
    plan."""
    var clock = ManualClock()
    var lane = start_measured_lane(DEFAULT_TARGET_RATE, clock, 8)
    assert_equal(lane.threads(), 1)
    assert_equal(_judge(lane, _job(UInt8(2), VerifyPriority.FILL)), Verdict.MATCH)
    lane.shutdown()


def test_only_the_corrupt_cells_of_a_pack_fail_whatever_the_order() raises:
    """A pack of 8 whole 1 MiB cells and a short one, with the first byte of
    cell 3, the last byte of cell 5 and the last byte of the short cell 8
    flipped, submitted from the last cell to the first: exactly cells 8, 5 and
    3 mismatch, in the digests of an independent streaming hash; the same three
    cells uncorrupted all match. Catches: a corrupt cell passing, a good cell
    failing next to a corrupt one, a flipped byte at a cell's first or last
    offset missed, the short last cell judged against the wrong length."""
    var good = _pack(8 * CELL + 12_345)
    var digests = List[UInt8]()
    for c in range(9):
        var d = _digest(_slice(good, c * CELL, _end_of(c, len(good))))
        for i in range(32):
            digests.append(d[i])
    var bytes = good.copy()
    bytes[3 * CELL] = bytes[3 * CELL] ^ UInt8(0x80)
    bytes[6 * CELL - 1] = bytes[6 * CELL - 1] ^ UInt8(0x01)
    bytes[len(bytes) - 1] = bytes[len(bytes) - 1] ^ UInt8(0x10)

    var lane = HashLane[Sha256Cells].start(3, Sha256Cells())
    var tickets = Slab[HashTicket](9)
    for c in range(8, -1, -1):
        var sub = lane.submit(_pack_job(bytes, digests, c))
        assert_true(sub.accepted())
        tickets.append(sub.take_ticket())
    var failed = List[UInt32]()
    for _ in range(9):
        var done = tickets.take_at(0).wait()
        if done.verdict == Verdict.MISMATCH:
            failed.append(done.cell)
    assert_equal(len(failed), 3)
    var seen = List[Int]()
    for c in failed:
        seen.append(Int(c))
    for i in range(1, len(seen)):  # three cells: an insertion sort
        var j = i
        while j > 0 and seen[j] < seen[j - 1]:
            var low = seen[j]
            seen[j] = seen[j - 1]
            seen[j - 1] = low
            j -= 1
    assert_equal(seen[0], 3)
    assert_equal(seen[1], 5)
    assert_equal(seen[2], 8)
    var s = lane.stats()
    assert_equal(s.verified, ByPriority(UInt64(9), UInt64(0)))
    assert_equal(s.mismatched, ByPriority(UInt64(3), UInt64(0)))
    assert_equal(s.held, 0)
    assert_equal(s.queued, 0)
    assert_equal(s.busy, 0)

    for c in [3, 5, 8]:
        var sub = lane.submit(_pack_job(good, digests, c))
        assert_equal(sub.take_ticket().wait().verdict, Verdict.MATCH)
    lane.shutdown()


def test_a_cell_is_judged_on_its_exact_bytes_not_a_padded_cell() raises:
    """A short last cell matches the hash of its own bytes and not the hash of
    the same bytes padded with zeros to a whole cell; an empty cell matches the
    SHA-256 of nothing (e3b0c442...b855) and not the SHA-256 of one zero byte.
    Catches: a short or empty cell judged against the wrong length."""
    var lane = HashLane[Sha256Cells].start(1, Sha256Cells())
    var short = List[UInt8]()
    for b in "short last cell".as_bytes():
        short.append(b)
    var padded = short.copy()
    for _ in range(CELL - len(short)):
        padded.append(UInt8(0))
    var none = List[UInt8]()
    var one_zero = List[UInt8]()
    one_zero.append(UInt8(0))
    assert_equal(
        hex_lower_array_32(_digest(none)),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
    )

    _expect(lane, short, short, Verdict.MATCH)
    _expect(lane, short, padded, Verdict.MISMATCH)
    _expect(lane, none, none, Verdict.MATCH)
    _expect(lane, none, one_zero, Verdict.MISMATCH)
    lane.shutdown()


def test_recheck_cells_are_judged_like_fills_and_counted_apart() raises:
    """A fill and two recheck cells (one with a wrong digest): the verdicts
    are match, match, mismatch, and the stats count verified 1 fill and 2
    rechecks, mismatched 0 fills and 1 recheck. Catches: a recheck cell judged
    differently from a fill, or counted under the wrong priority."""
    var lane = HashLane[Sha256Cells].start(2, Sha256Cells())
    var a = lane.submit(_job(UInt8(1), VerifyPriority.FILL))
    var b = lane.submit(_job(UInt8(2), VerifyPriority.RECHECK))
    var c = lane.submit(_job(UInt8(3), VerifyPriority.RECHECK, corrupt=True))
    assert_equal(a.take_ticket().wait().verdict, Verdict.MATCH)
    assert_equal(b.take_ticket().wait().verdict, Verdict.MATCH)
    assert_equal(c.take_ticket().wait().verdict, Verdict.MISMATCH)
    var s = lane.stats()
    assert_equal(s.verified, ByPriority(UInt64(1), UInt64(2)))
    assert_equal(s.mismatched, ByPriority(UInt64(0), UInt64(1)))
    lane.shutdown()


def test_the_counts_by_priority_and_the_idle_lane() raises:
    """Three fills (one corrupt) and two recheck cells (one corrupt) on two
    threads: verified 3 and 2, mismatched 1 and 1, nothing paused, the high
    water between 1 and 32, and busy, queued and held all back to 0 once the
    verdicts are in. Catches: a count kept for the wrong priority, or a slot
    that is never given back."""
    var lane = HashLane[Sha256Cells].start(2, Sha256Cells())
    var tickets = Slab[HashTicket](5)
    for spec in [
        (UInt8(1), False, False),
        (UInt8(2), False, True),
        (UInt8(3), False, False),
        (UInt8(4), True, False),
        (UInt8(5), True, True),
    ]:
        var priority = VerifyPriority.FILL
        if spec[1]:
            priority = VerifyPriority.RECHECK
        var sub = lane.submit(_job(spec[0], priority, corrupt=spec[2]))
        tickets.append(sub.take_ticket())
    for _ in range(5):
        _ = tickets.take_at(0).wait()
    var s = lane.stats()
    assert_equal(s.verified, ByPriority(UInt64(3), UInt64(2)))
    assert_equal(s.mismatched, ByPriority(UInt64(1), UInt64(1)))
    assert_equal(s.paused, ByPriority(UInt64(0), UInt64(0)))
    assert_true(s.high_water >= 1 and s.high_water <= QUEUE_CELLS)
    assert_equal(s.held, 0)
    assert_equal(s.held_recheck, 0)
    assert_equal(s.queued, 0)
    assert_equal(s.busy, 0)
    lane.shutdown()


def test_the_33rd_cell_is_handed_back_full_with_its_bytes() raises:
    """One thread held at the gate: 32 fills are admitted, the 33rd is handed
    back with the reason "full", its number and bytes intact, and counted as
    one paused fill; held and the high water are 32 and no more. Once the
    gate opens and every ticket completes, the same job is admitted and
    judged. The wrong half of a submission raises its own message. Catches: a
    lane that admits more than 32 cells, drops or alters a refused job, or
    keeps a slot after the hash."""
    var probe = ArcPointer[_Probe](_Probe(open=False))
    var lane = HashLane[_Gated].start(1, _Gated(probe))
    var tickets = Slab[HashTicket](QUEUE_CELLS)
    _submit_all_fills(lane, QUEUE_CELLS, tickets)
    var refused = lane.submit(_job(UInt8(200), VerifyPriority.FILL))
    assert_false(refused.accepted())
    assert_false(refused.lane_refused())
    assert_equal(refused.reason(), "full")
    assert_equal(
        _message_of_take_ticket(refused),
        "HashLaneError: take_ticket: the lane did not admit the cell (full)",
    )
    var back = refused.take_job()
    assert_equal(back.cell, UInt32(200))
    assert_equal(len(back.bytes), 16)
    var want = _cell_bytes(UInt8(200))
    for i in range(16):
        assert_equal(back.bytes[i], want[i])
    var s = lane.stats()
    assert_equal(s.held, QUEUE_CELLS)
    assert_equal(s.high_water, QUEUE_CELLS)
    assert_equal(s.paused, ByPriority(UInt64(1), UInt64(0)))
    _open(probe)
    _finish(tickets)
    assert_equal(lane.stats().held, 0)

    var again = lane.submit(back^)
    assert_true(again.accepted())
    assert_equal(again.reason(), "accepted")
    assert_equal(
        _message_of_take_job(again),
        "HashLaneError: take_job: the lane admitted the cell; wait on its"
        " ticket",
    )
    assert_equal(again.take_ticket().wait().verdict, Verdict.MATCH)
    lane.shutdown()


def test_the_17th_recheck_cell_is_handed_back_while_a_fill_still_fits() raises:
    """One thread held at the gate: 16 recheck cells are admitted, the 17th
    is handed back "recheck full" and counted as a paused recheck, yet a fill
    is still admitted (held 17, held_recheck 16), and held_recheck never goes
    above 16. After the gate opens and the tickets complete, the same recheck
    cell is admitted. Catches: recheck cells filling the whole lane, a recheck
    refusal that also refuses fills, or a recheck count that is not given
    back."""
    var probe = ArcPointer[_Probe](_Probe(open=False))
    var lane = HashLane[_Gated].start(1, _Gated(probe))
    var tickets = Slab[HashTicket](RECHECK_CELLS + 2)
    for i in range(RECHECK_CELLS):
        var sub = lane.submit(_job(UInt8(i), VerifyPriority.RECHECK))
        assert_true(sub.accepted())
        tickets.append(sub.take_ticket())
    var refused = lane.submit(_job(UInt8(100), VerifyPriority.RECHECK))
    assert_false(refused.accepted())
    assert_equal(refused.reason(), "recheck full")
    var fill = lane.submit(_job(UInt8(101), VerifyPriority.FILL))
    assert_true(fill.accepted())
    tickets.append(fill.take_ticket())
    var s = lane.stats()
    assert_equal(s.held, RECHECK_CELLS + 1)
    assert_equal(s.held_recheck, RECHECK_CELLS)
    assert_equal(s.high_water, RECHECK_CELLS + 1)
    assert_equal(s.paused, ByPriority(UInt64(0), UInt64(1)))
    _open(probe)
    _finish(tickets)
    var again = lane.submit(refused.take_job())
    assert_true(again.accepted())
    assert_equal(again.take_ticket().wait().verdict, Verdict.MATCH)
    var done = lane.stats()
    assert_equal(done.held_recheck, 0)
    assert_equal(done.held, 0)
    lane.shutdown()


def test_fills_are_hashed_before_the_recheck_cells_queued_earlier() raises:
    """One thread held at the gate on a first cell, then two recheck cells
    and two fills queued in that order: once the gate opens the thread hashes
    the fills (oldest first) before the recheck cells (oldest first), so the
    order of the hashes is first cell, fill 11, fill 12, recheck 1, recheck 2.
    Catches: an order of hashing that is first come first served across the
    priorities, or a recheck sweep that holds up fills."""
    var probe = ArcPointer[_Probe](_Probe(open=False))
    var lane = HashLane[_Gated].start(1, _Gated(probe))
    var tickets = Slab[HashTicket](5)
    var first = lane.submit(_job(UInt8(100), VerifyPriority.FILL))
    tickets.append(first.take_ticket())
    _wait_entered(probe, Int64(1))
    for spec in [
        (UInt8(1), True),
        (UInt8(2), True),
        (UInt8(11), False),
        (UInt8(12), False),
    ]:
        var priority = VerifyPriority.FILL
        if spec[1]:
            priority = VerifyPriority.RECHECK
        var sub = lane.submit(_job(spec[0], priority))
        tickets.append(sub.take_ticket())
    assert_equal(lane.stats().queued, 4)
    _open(probe)
    _finish(tickets)
    assert_equal(len(probe[].order), 5)
    assert_equal(probe[].order[0], UInt8(100))
    assert_equal(probe[].order[1], UInt8(11))
    assert_equal(probe[].order[2], UInt8(12))
    assert_equal(probe[].order[3], UInt8(1))
    assert_equal(probe[].order[4], UInt8(2))
    lane.shutdown()


def test_the_bytes_come_back_unchanged_with_the_verdict() raises:
    """A 100,000 byte cell comes back from its ticket with the same number,
    the same length and the same bytes, whether it matched or not. Catches:
    bytes altered, truncated or swapped on the way through the lane."""
    var lane = HashLane[Sha256Cells].start(2, Sha256Cells())
    for corrupt in [False, True]:
        var bytes = _cell_bytes(UInt8(9), 100_000)
        var expected = _digest(bytes)
        if corrupt:
            expected[31] = expected[31] ^ UInt8(0xFF)
        var sub = lane.submit(
            CellJob(UInt32(77), expected^, bytes.copy(), VerifyPriority.FILL)
        )
        var done = sub.take_ticket().wait()
        assert_equal(done.cell, UInt32(77))
        if corrupt:
            assert_equal(done.verdict, Verdict.MISMATCH)
        else:
            assert_equal(done.verdict, Verdict.MATCH)
        assert_equal(len(done.bytes), 100_000)
        for i in range(100_000):
            assert_equal(done.bytes[i], bytes[i])
    lane.shutdown()


def test_a_ticket_is_done_only_once_its_cell_is_judged() raises:
    """With the hash held at the gate the ticket is not done; after the gate
    opens and the wait returns the cell is judged. Catches: a ticket that
    reports done before the hash."""
    var probe = ArcPointer[_Probe](_Probe(open=False))
    var lane = HashLane[_Gated].start(1, _Gated(probe))
    var sub = lane.submit(_job(UInt8(5), VerifyPriority.FILL))
    var ticket = sub.take_ticket()
    _wait_entered(probe, Int64(1))
    assert_false(ticket.is_done())
    _open(probe)
    var done = ticket^.wait()
    assert_equal(done.verdict, Verdict.MATCH)
    lane.shutdown()


def test_start_refuses_zero_and_too_many_threads_naming_the_number() raises:
    """0 and 33 hash threads are refused with "HashLaneError: <n> hash
    threads asked for: a lane runs 1 to 32"; 1 and 32 start. Catches: a lane
    with no thread (every submission would wait for ever) or with more threads
    than the queue has cells."""
    assert_equal(
        _start_message(0),
        "HashLaneError: 0 hash threads asked for: a lane runs 1 to 32",
    )
    assert_equal(
        _start_message(QUEUE_CELLS + 1),
        "HashLaneError: 33 hash threads asked for: a lane runs 1 to 32",
    )
    assert_equal(_start_message(1), "")
    assert_equal(_start_message(QUEUE_CELLS), "")


def test_shutdown_hashes_every_admitted_cell_before_it_returns() raises:
    """20 cells admitted on one thread held at the gate; the gate opens and
    `shutdown` is called at once: when it returns every ticket is done with a
    matching verdict, the lane holds nothing, and a second `shutdown` changes
    nothing. Catches: a shutdown that joins its threads before the queued cells
    are hashed, leaving tickets that never complete."""
    var probe = ArcPointer[_Probe](_Probe(open=False))
    var lane = HashLane[_Gated].start(1, _Gated(probe))
    var tickets = Slab[HashTicket](20)
    _submit_all_fills(lane, 20, tickets)
    _wait_entered(probe, Int64(1))
    _open(probe)
    lane.shutdown()
    for i in range(20):
        assert_true(tickets[i].is_done())
    assert_equal(probe[].entered.load(), Int64(20))
    assert_equal(lane.stats().held, 0)
    lane.shutdown()
    _finish(tickets)


def test_dropping_a_lane_hashes_the_cells_already_admitted() raises:
    """10 cells of 100,000 bytes admitted on one thread and the lane dropped
    without `shutdown`: every ticket is done, matching, when the drop
    returns. Catches: a lane dropped with admitted cells left unhashed."""
    var tickets = Slab[HashTicket](10)
    var lane = HashLane[Sha256Cells].start(1, Sha256Cells())
    for i in range(10):
        var bytes = _cell_bytes(UInt8(i), 100_000)
        var sub = lane.submit(
            CellJob(UInt32(i), _digest(bytes), bytes^, VerifyPriority.FILL)
        )
        tickets.append(sub.take_ticket())
    _ = lane^
    for i in range(10):
        assert_true(tickets[i].is_done())
    _finish(tickets)


def test_the_names_of_priorities_verdicts_and_counts() raises:
    """The text of `VerifyPriority`, `Verdict` and `ByPriority`, and the
    bump of a count by priority. Catches: a log line that names a priority or
    verdict wrongly."""
    assert_equal(String(VerifyPriority.FILL), "fill")
    assert_equal(String(VerifyPriority.RECHECK), "recheck")
    assert_true(VerifyPriority.FILL != VerifyPriority.RECHECK)
    assert_equal(String(Verdict.MATCH), "match")
    assert_equal(String(Verdict.MISMATCH), "mismatch")
    assert_true(Verdict.MATCH != Verdict.MISMATCH)
    var counts = ByPriority()
    counts.bump(VerifyPriority.FILL)
    counts.bump(VerifyPriority.RECHECK)
    counts.bump(VerifyPriority.RECHECK)
    assert_equal(String(counts), "fill 1, recheck 2")
    assert_true(counts != ByPriority())


def main() raises:
    TestSuite.discover_tests[__functions_in_module()]().run()
