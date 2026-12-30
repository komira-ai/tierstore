# =============================================================================
# test_verify.mojo: per-cell verification failure and its failover (design
# 4.6, section 9): a cell whose bytes fail the client's digest, or that the
# serving node reports as corrupt, is refetched once at demand from the
# alternative source; a second failure marks only that cell `bad` for
# `bad_cell_ms`.
#
# A port of crates/tierstore-fetch/tests/verify.rs, one test for one, on the
# Rig of tierstore_fetch.testing (the engine and its doubles on a manual
# clock). No Rust test is left out. The Rust helper that waits for the
# reports of the upstream is not needed: the rig has handed out every report
# when `run` returns. A Rust `until` of a counter or a timer is `run`, and
# `clock.advance(ms)` is `rig.advance(ms)`.
# =============================================================================

from std.testing import assert_equal, assert_true

from tierstore_cache import CellState
from tierstore_fetch import (
    ByteRange,
    ClientId,
    DeviceRef,
    Digest,
    GET_RETRY,
    REPORT_BITROT,
    TIMER_BAD_CELL,
    UpstreamError,
    WaitOutcome,
)
from tierstore_fetch.testing import (
    MIB,
    Pack,
    Rig,
    Script,
    cold,
    degraded,
    digests_of,
    drive,
    generation,
    hot,
    location,
    pattern,
)

comptime CLIENT = ClientId(1)
comptime BAD_AT = UInt64(2) * MIB + 17
"""A byte inside cell 2."""


def _h1() raises -> DeviceRef:
    return DeviceRef.hot(1)


def _h2() raises -> DeviceRef:
    return DeviceRef.hot(2)


def _cell_2() raises -> ByteRange:
    return ByteRange(2 * MIB, MIB)


struct _Got(Copyable, Movable):
    """A GET of one pack: its device and its range."""

    var device: DeviceRef
    var offset: UInt64
    var len: UInt64

    def __init__(out self, device: DeviceRef, offset: UInt64, len: UInt64):
        self.device = device
        self.offset = offset
        self.len = len

    def is_(self, device: DeviceRef, offset: UInt64, len: UInt64) -> Bool:
        return self.device == device and self.offset == offset and self.len == len


def _gets_of(rig: Rig, pack: Pack) raises -> List[_Got]:
    var out = List[_Got]()
    var gets = rig.upstream.gets()
    for i in range(len(gets)):
        if gets[i].key == pack.key():
            out.append(_Got(gets[i].source.device, gets[i].range.offset, gets[i].range.len))
    return out^


def _corrupt(pack: Pack, device: DeviceRef) raises -> Script:
    return Script.fail(UpstreamError.corrupt(pack.key(), device, BAD_AT))


def _cells_are(got: List[CellState], want: List[CellState]) raises -> Bool:
    if len(got) != len(want):
        return False
    for i in range(len(got)):
        if got[i] != want[i]:
            return False
    return True


def _is_bad_at_2(cells: List[CellState]) raises -> Bool:
    return _cells_are(cells, [CellState.PRESENT, CellState.PRESENT, CellState.BAD, CellState.PRESENT])


def test_a_corrupt_cell_is_refetched_once_from_the_other_hot_replica() raises:
    """A 4-cell pack with two hot replicas, the first serving cell 2 corrupt:
    one part, then the refetch of exactly the corrupt cell from the other
    replica, which is dropped and never written, and the serving node is told
    which source served which range.
    Catches: a corrupt cell published; a refetch of more than the one cell, or
    from the same replica when another exists; no bitrot report to the serving
    node, or one naming another source or range."""
    var rig = Rig.default_rig()
    var pack = Pack.new("two-replicas", 4 * MIB, 1)
    var size = pack.size()
    rig.upstream.add(pack, location(generation(1), size, [hot(1, size), hot(2, size)]))
    rig.upstream.script(_h1(), Script.corrupt(BAD_AT))
    var out = rig.read(pack, pack.all(), CLIENT)
    assert_true(out == WaitOutcome.ready())
    var gets = _gets_of(rig, pack)
    assert_equal(len(gets), 2, "one part, then the refetch of exactly the corrupt cell from the other replica")
    assert_true(gets[0].is_(_h1(), 0, 4 * MIB), "one part")
    assert_true(gets[1].is_(_h2(), 2 * MIB, MIB), "the refetch of exactly the corrupt cell from the other replica")
    var stats = rig.stats()
    assert_equal(stats.cells_mismatched, 1)
    assert_equal(stats.cells_bad, 0)
    assert_equal(stats.gets_by_kind[Int(GET_RETRY)], 1)
    assert_equal(stats.bytes_published, size)
    assert_equal(stats.bytes_wasted, MIB, "the corrupt cell is dropped, never written")
    var seen = rig.upstream.reports()
    assert_equal(len(seen), 1, "the serving node is told which source served which range")
    assert_equal(seen[0].key, pack.key())
    assert_true(seen[0].source == hot(1, size), "the serving node is told which source served which range")
    assert_true(seen[0].range == _cell_2(), "the serving node is told which source served which range")
    assert_equal(seen[0].report, REPORT_BITROT)
    assert_true(rig.entry_bytes(pack, 0, size) == pack.bytes())


def test_a_corrupt_cell_from_a_cold_source_is_refetched_by_a_degraded_read() raises:
    """A cold block whose data shard serves a corrupt cell is refetched by a
    degraded read of that cell, and the shard's node is told.
    Catches: a cold block not falling back to a degraded read, or a report
    naming another source or range."""
    var rig = Rig.default_rig()
    var pack = Pack.new("cold-block", 4 * MIB, 2)
    var size = pack.size()
    var reconstruct = degraded(9, [drive(1, 1), drive(2, 2)], 0, size)
    rig.upstream.add(pack, location(generation(1), size, [cold(1, 1, 0, size), reconstruct.copy()]))
    rig.upstream.script(drive(1, 1), Script.corrupt(BAD_AT))
    var out = rig.read(pack, pack.all(), CLIENT)
    assert_true(out == WaitOutcome.ready())
    var gets = rig.upstream.gets()
    assert_equal(len(gets), 2)
    assert_true(gets[0].source == cold(1, 1, 0, size))
    assert_true(gets[1].source == reconstruct)
    assert_true(gets[1].range == _cell_2())
    assert_equal(rig.stats().cells_mismatched, 1)
    var seen = rig.upstream.reports()
    assert_true(len(seen) >= 1)
    assert_true(seen[0].source == cold(1, 1, 0, size))
    assert_true(seen[0].range == _cell_2())
    assert_true(rig.entry_bytes(pack, 0, size) == pack.bytes())


def _single_copy_corrupt_twice(mut rig: Rig, pack: Pack) raises -> WaitOutcome:
    """A pack with one copy that serves cell 2 corrupt twice; returns, with the
    rig run, after the cell is `bad` and the others are published."""
    var size = pack.size()
    rig.upstream.add(pack, location(generation(1), size, [hot(1, size)]))
    rig.upstream.script(_h1(), Script.corrupt(BAD_AT))
    rig.upstream.script(_h1(), Script.corrupt(BAD_AT))
    var out = rig.read(pack, pack.all(), CLIENT)
    assert_equal(rig.stats().cells_published, 3)
    return out


def test_a_second_corruption_with_no_alternative_marks_only_that_cell_bad() raises:
    """With no other copy a second corruption marks only that cell `bad`: the
    wait covering it gets EIO of that cell, the other cells are present and
    readable, and no read starts another GET.
    Catches: a second failure that is retried again, or that takes the other
    cells down with it."""
    var rig = Rig.default_rig()
    var pack = Pack.new("single-copy", 4 * MIB, 3)
    var out = _single_copy_corrupt_twice(rig, pack)
    assert_true(out == WaitOutcome.eio(2))
    assert_true(_is_bad_at_2(rig.cells(pack)))
    var stats = rig.stats()
    assert_equal(stats.cells_mismatched, 2)
    assert_equal(stats.cells_bad, 1)
    var gets = _gets_of(rig, pack)
    assert_equal(len(gets), 2, "the cell is fetched twice and not again")
    assert_true(gets[0].is_(_h1(), 0, 4 * MIB), "the cell is fetched twice and not again")
    assert_true(gets[1].is_(_h1(), 2 * MIB, MIB), "the cell is fetched twice and not again")
    var before = len(rig.upstream.gets())
    var first = rig.read(pack, pack.range(0, 2 * MIB), CLIENT)
    var last = rig.read(pack, pack.range(3 * MIB, MIB), CLIENT)
    var bad = rig.read(pack, pack.range(2 * MIB, MIB), CLIENT)
    assert_true(first == WaitOutcome.ready())
    assert_true(last == WaitOutcome.ready())
    assert_true(bad == WaitOutcome.eio(2))
    assert_equal(len(rig.upstream.gets()), before, "no read starts a GET")
    assert_true(rig.entry_bytes(pack, 0, 2 * MIB) == pack.slice(0, 2 * MIB))


def test_a_cell_corrupt_on_both_replicas_is_reported_against_each_and_marked_bad() raises:
    """Both replicas serve the cell corrupt: each is told, and the cell
    becomes `bad`.
    Catches: a bitrot report missing for one of the replicas, or a cell
    corrupt on both replicas that does not become bad."""
    var rig = Rig.default_rig()
    var pack = Pack.new("both-corrupt", 4 * MIB, 4)
    var size = pack.size()
    rig.upstream.add(pack, location(generation(1), size, [hot(1, size), hot(2, size)]))
    rig.upstream.script(_h1(), Script.corrupt(BAD_AT))
    rig.upstream.script(_h2(), Script.corrupt(BAD_AT))
    var out = rig.read(pack, pack.all(), CLIENT)
    assert_true(out == WaitOutcome.eio(2))
    var seen = rig.upstream.reports()
    assert_equal(len(seen), 2)
    # Sorted by device: the two reports name H1 and H2, each for cell 2.
    var first = 0 if seen[0].source.device < seen[1].source.device else 1
    var second = 1 - first
    assert_true(seen[first].source.device == _h1())
    assert_true(seen[first].range == _cell_2())
    assert_true(seen[second].source.device == _h2())
    assert_true(seen[second].range == _cell_2())
    var stats = rig.stats()
    assert_equal(stats.cells_mismatched, 2)
    assert_equal(stats.cells_bad, 1)
    assert_true(rig.cells(pack)[2] == CellState.BAD)


def test_a_bad_cell_is_absent_again_after_the_bad_cell_time_and_a_new_wait_refetches_it() raises:
    """After `bad_cell_ms` the cell is absent again and a new wait fetches
    exactly that cell.
    Catches: a bad cell that never expires, or whose expiry does not allow a
    new fetch."""
    var rig = Rig.default_rig()
    var pack = Pack.new("single-copy", 4 * MIB, 3)
    _ = _single_copy_corrupt_twice(rig, pack)
    assert_true(rig.cells(pack)[2] == CellState.BAD)
    assert_equal(rig.stats().timers[Int(TIMER_BAD_CELL)], 1)
    rig.advance(60_000)
    assert_equal(rig.stats().timers[Int(TIMER_BAD_CELL)], 0)
    assert_true(rig.cells(pack)[2] == CellState.ABSENT)
    var out = rig.read(pack, pack.range(2 * MIB, MIB), CLIENT)
    assert_true(out == WaitOutcome.ready())
    var gets = _gets_of(rig, pack)
    assert_true(gets[len(gets) - 1].is_(_h1(), 2 * MIB, MIB), "the one cell is fetched again")
    assert_true(rig.entry_bytes(pack, 0, pack.size()) == pack.bytes())
    assert_equal(rig.stats().cells_bad, 1)


def test_a_crc_failure_reported_by_the_node_for_a_digest_none_object_goes_to_the_other_replica() raises:
    """A digest=none object: the serving node's crc failure is a verification
    failure, the cell is told to the node and the part is retried on the other
    replica.
    Catches: a node-reported crc failure of a digest=none object not treated
    as a verification failure, or a retry that does not cover the corrupt
    cell or goes to the same replica."""
    var rig = Rig.default_rig()
    var pack = Pack.etag("etag-two-replicas", 4 * MIB, 5, generation(7))
    var size = pack.size()
    rig.upstream.add(pack, location(generation(7), size, [hot(1, size), hot(2, size)]))
    rig.upstream.script(_h1(), _corrupt(pack, _h1()))
    var out = rig.read(pack, pack.all(), CLIENT)
    assert_true(out == WaitOutcome.ready())
    var gets = _gets_of(rig, pack)
    assert_equal(len(gets), 2)
    assert_true(gets[0].is_(_h1(), 0, 4 * MIB))
    assert_true(gets[1].device == _h2(), "the retry goes to the other replica")
    assert_true(
        gets[1].offset <= 2 * MIB and gets[1].offset + gets[1].len >= 3 * MIB, "the retry covers the corrupt cell"
    )
    assert_equal(rig.stats().cells_mismatched, 1)
    var seen = rig.upstream.reports()
    assert_equal(len(seen), 1)
    assert_equal(seen[0].key, pack.key())
    assert_true(seen[0].source == hot(1, size))
    assert_true(seen[0].range == _cell_2())
    assert_equal(seen[0].report, REPORT_BITROT)
    assert_true(rig.entry_bytes(pack, 0, size) == pack.bytes())


def test_a_crc_failure_on_a_cold_digest_none_object_is_served_by_degraded_read() raises:
    """A digest=none object on a cold block: the data shard's drive reports a
    crc failure and the cell comes from a degraded read.
    Catches: a crc failure of a cold digest=none object that is not answered
    by a degraded read."""
    var rig = Rig.default_rig()
    var pack = Pack.etag("etag-cold", 4 * MIB, 6, generation(7))
    var size = pack.size()
    var reconstruct = degraded(9, [drive(1, 1), drive(2, 2)], 0, size)
    rig.upstream.add(pack, location(generation(7), size, [cold(1, 1, 0, size), reconstruct.copy()]))
    rig.upstream.script(drive(1, 1), _corrupt(pack, drive(1, 1)))
    var out = rig.read(pack, pack.all(), CLIENT)
    assert_true(out == WaitOutcome.ready())
    var gets = rig.upstream.gets()
    assert_equal(len(gets), 2)
    assert_true(gets[1].source == reconstruct)
    assert_true(rig.entry_bytes(pack, 0, size) == pack.bytes())


def test_a_digest_none_cell_the_node_reports_corrupt_twice_is_bad_and_the_others_are_present() raises:
    """A digest=none object with one copy whose node reports the crc failure
    twice: that cell is `bad`, the other cells are fetched and present.
    Catches: a second node-reported failure that is retried again, or that
    takes the other cells down with it."""
    var rig = Rig.default_rig()
    var pack = Pack.etag("etag-single", 4 * MIB, 7, generation(7))
    var size = pack.size()
    rig.upstream.add(pack, location(generation(7), size, [hot(1, size)]))
    rig.upstream.script(_h1(), _corrupt(pack, _h1()))
    rig.upstream.script(_h1(), _corrupt(pack, _h1()))
    var out = rig.read(pack, pack.all(), CLIENT)
    assert_true(out == WaitOutcome.eio(2))
    assert_equal(rig.stats().cells_published, 3)
    assert_true(_is_bad_at_2(rig.cells(pack)))
    var stats = rig.stats()
    assert_equal(stats.cells_mismatched, 2)
    assert_equal(stats.cells_bad, 1)


def _restore_recheck(rig: Rig, pack: Pack, bytes: List[UInt8]) raises:
    """Opens the entry of `pack` and restores its cell 0 as `recheck` with
    `bytes`."""
    _ = rig.store.open(pack.id(), pack.size())
    rig.store.get(pack.id()).value().restore_as_recheck(0, bytes)


def test_a_recheck_cell_with_matching_bytes_becomes_present_without_a_get() raises:
    """A `recheck` cell whose bytes match the list's digest becomes present
    with no GET.
    Catches: a recheck cell with matching bytes that is refetched, or not
    trusted."""
    var rig = Rig.default_rig()
    var pack = Pack.new("recheck-match", 2 * MIB, 8)
    var size = pack.size()
    rig.upstream.add(pack, location(generation(1), size, [hot(1, size)]))
    _restore_recheck(rig, pack, pack.slice(0, MIB))
    var out = rig.read(pack, pack.range(0, MIB), CLIENT)
    assert_true(out == WaitOutcome.ready())
    assert_true(_cells_are(rig.cells(pack), [CellState.PRESENT, CellState.ABSENT]))
    assert_equal(len(rig.upstream.gets()), 0)
    assert_true(rig.entry_bytes(pack, 0, MIB) == pack.slice(0, MIB))


def test_a_recheck_cell_with_wrong_bytes_is_fetched_again() raises:
    """A `recheck` cell whose bytes do not match becomes absent and is
    fetched.
    Catches: a recheck cell trusted when its bytes do not match."""
    var rig = Rig.default_rig()
    var pack = Pack.new("recheck-wrong", 2 * MIB, 9)
    var size = pack.size()
    rig.upstream.add(pack, location(generation(1), size, [hot(1, size)]))
    _restore_recheck(rig, pack, pattern(MIB, 200))
    var out = rig.read(pack, pack.range(0, MIB), CLIENT)
    assert_true(out == WaitOutcome.ready())
    var gets = _gets_of(rig, pack)
    assert_equal(len(gets), 1)
    assert_true(gets[0].is_(_h1(), 0, MIB))
    assert_true(rig.entry_bytes(pack, 0, MIB) == pack.slice(0, MIB))
    assert_equal(rig.stats().cells_published, 1)


def test_a_recheck_cell_of_a_digest_none_pack_is_fetched_again() raises:
    """A digest=none pack has nothing to re-hash against: a `recheck` cell is
    fetched again even when its bytes are right.
    Catches: a recheck cell trusted on a pack with no digests."""
    var rig = Rig.default_rig()
    var pack = Pack.etag("etag-recheck", 2 * MIB, 10, generation(7))
    var size = pack.size()
    rig.upstream.add(pack, location(generation(7), size, [hot(1, size)]))
    _restore_recheck(rig, pack, pack.slice(0, MIB))
    var out = rig.read(pack, pack.range(0, MIB), CLIENT)
    assert_true(out == WaitOutcome.ready())
    var gets = _gets_of(rig, pack)
    assert_equal(len(gets), 1)
    assert_true(gets[0].is_(_h1(), 0, MIB))
    assert_true(rig.entry_bytes(pack, 0, MIB) == pack.slice(0, MIB))


def test_a_cell_the_list_has_no_digest_for_fails_verification() raises:
    """A list that lacks a cell's digest cannot verify that cell: it fails
    verification (twice, so it is `bad`) while the cells the list covers are
    accepted.
    Catches: a cell the list has no digest for accepted."""
    var full = digests_of(Pack.new("short-list", 4 * MIB, 11).bytes())
    var shorter = List[Digest]()
    shorter.append(full[0].copy())
    shorter.append(full[1].copy())
    var pack = Pack.with_digests("short-list", 4 * MIB, 11, shorter^)
    var size = pack.size()
    var rig = Rig.default_rig()
    rig.upstream.add(pack, location(generation(1), size, [hot(1, size)]))
    var two = rig.wait(pack, pack.range(2 * MIB, MIB), CLIENT)
    var three = rig.wait(pack, pack.range(3 * MIB, MIB), CLIENT)
    rig.run()
    assert_true(rig.outcome(two).value() == WaitOutcome.eio(2))
    assert_true(rig.outcome(three).value() == WaitOutcome.eio(3))
    rig.engine.end_wait(two)
    rig.engine.end_wait(three)
    var cells = rig.cells(pack)
    assert_true(cells[2] == CellState.BAD)
    assert_true(cells[3] == CellState.BAD)
    var stats = rig.stats()
    assert_equal(stats.cells_mismatched, 4)
    assert_equal(stats.cells_bad, 2)
    assert_equal(stats.cells_published, 0)


def main() raises:
    test_a_corrupt_cell_is_refetched_once_from_the_other_hot_replica()
    print("a_corrupt_cell_is_refetched_once_from_the_other_hot_replica: PASS")
    test_a_corrupt_cell_from_a_cold_source_is_refetched_by_a_degraded_read()
    print("a_corrupt_cell_from_a_cold_source_is_refetched_by_a_degraded_read: PASS")
    test_a_second_corruption_with_no_alternative_marks_only_that_cell_bad()
    print("a_second_corruption_with_no_alternative_marks_only_that_cell_bad: PASS")
    test_a_cell_corrupt_on_both_replicas_is_reported_against_each_and_marked_bad()
    print("a_cell_corrupt_on_both_replicas_is_reported_against_each_and_marked_bad: PASS")
    test_a_bad_cell_is_absent_again_after_the_bad_cell_time_and_a_new_wait_refetches_it()
    print("a_bad_cell_is_absent_again_after_the_bad_cell_time_and_a_new_wait_refetches_it: PASS")
    test_a_crc_failure_reported_by_the_node_for_a_digest_none_object_goes_to_the_other_replica()
    print("a_crc_failure_reported_by_the_node_for_a_digest_none_object_goes_to_the_other_replica: PASS")
    test_a_crc_failure_on_a_cold_digest_none_object_is_served_by_degraded_read()
    print("a_crc_failure_on_a_cold_digest_none_object_is_served_by_degraded_read: PASS")
    test_a_digest_none_cell_the_node_reports_corrupt_twice_is_bad_and_the_others_are_present()
    print("a_digest_none_cell_the_node_reports_corrupt_twice_is_bad_and_the_others_are_present: PASS")
    test_a_recheck_cell_with_matching_bytes_becomes_present_without_a_get()
    print("a_recheck_cell_with_matching_bytes_becomes_present_without_a_get: PASS")
    test_a_recheck_cell_with_wrong_bytes_is_fetched_again()
    print("a_recheck_cell_with_wrong_bytes_is_fetched_again: PASS")
    test_a_recheck_cell_of_a_digest_none_pack_is_fetched_again()
    print("a_recheck_cell_of_a_digest_none_pack_is_fetched_again: PASS")
    test_a_cell_the_list_has_no_digest_for_fails_verification()
    print("a_cell_the_list_has_no_digest_for_fails_verification: PASS")
