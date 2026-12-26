# =============================================================================
# test_hash_plan.mojo: the number of hash threads and the startup measurement
# of a core's SHA-256 rate (hash_plan.mojo), on a scripted clock.
#
# The cases follow the Rust release's crates/tierstore-hashpool/tests/plan.rs:
#   the_thread_count_is_ceil_of_1_2_target_over_core_rate,
#   the_thread_count_is_at_least_one_and_at_most_the_cpus_and_the_queue,
#   the_core_rate_is_the_bytes_hashed_over_the_time_they_took,
#   the_measurement_stops_at_256_cells_on_a_clock_that_does_not_move,
#   a_clock_one_tick_short_of_100_ms_keeps_the_measurement_going.
# `cpus` below 1 counts as 1 here (Rust has `NonZeroUsize`): one case more.
# =============================================================================

from std.atomic import Atomic
from std.memory import ArcPointer
from std.testing import TestSuite, assert_equal

from clock import Clock

from tierstore_cache.hash_plan import (
    BytesPerSec,
    DEFAULT_TARGET_RATE,
    QUEUE_CELLS,
    RECHECK_CELLS,
    hash_threads,
    measure_core_sha_rate,
)

comptime MIB: UInt64 = 1 << 20
comptime MS: UInt64 = 1_000_000


def _threads(target: UInt64, core: UInt64, cpus: Int) -> Int:
    return hash_threads(BytesPerSec(target), BytesPerSec(core), cpus)


struct _Script(Movable):
    """The scripted readings (in milliseconds) and how many were taken."""

    var ms: List[UInt64]
    var reads: Atomic[Int64]

    def __init__(out self, var ms: List[UInt64]):
        self.ms = ms^
        self.reads = Atomic[Int64](Int64(0))


struct Scripted(Clock):
    """A clock that reads the scripted times in order, then its last one
    forever."""

    var _script: ArcPointer[_Script]

    def __init__(out self, var times_ms: List[UInt64]):
        self._script = ArcPointer[_Script](_Script(times_ms^))

    def now_ns(self) -> UInt64:
        var taken = Int(self._script[].reads.fetch_add(Int64(1)))
        var last = len(self._script[].ms) - 1
        if taken > last:
            taken = last
        return self._script[].ms[taken] * MS

    def left(self) -> Int:
        """The readings not yet taken, the last one always counting."""
        var last = len(self._script[].ms) - 1
        var taken = Int(self._script[].reads.load())
        if taken > last:
            taken = last
        return len(self._script[].ms) - taken


def _script(*times_ms: UInt64) -> Scripted:
    var list = List[UInt64]()
    for t in times_ms:
        list.append(t)
    return Scripted(list^)


def test_the_thread_count_is_ceil_of_1_2_target_over_core_rate() raises:
    """500 MB/s on a 290 MB/s core is 3 threads, on a 1.5 GB/s core 1, on a
    150 MB/s core 4; an exact quotient is not rounded up and one byte per
    second less is. Catches: a count rounded down (too few threads for the
    cache write ceiling), or off by one at an exact quotient."""
    assert_equal(_threads(500_000_000, 290_000_000, 88), 3)
    assert_equal(_threads(500_000_000, 1_500_000_000, 88), 1)
    assert_equal(_threads(500_000_000, 150_000_000, 88), 4)
    assert_equal(_threads(500_000_000, 600_000_000, 88), 1)
    assert_equal(_threads(500_000_000, 599_999_999, 88), 2)
    assert_equal(_threads(1_000_000_000, 400_000_000, 88), 3)
    assert_equal(_threads(1_000_000_000, 399_999_999, 88), 4)
    assert_equal(DEFAULT_TARGET_RATE, BytesPerSec(UInt64(500_000_000)))


def test_the_thread_count_is_at_least_one_and_at_most_the_cpus_and_the_queue() raises:
    """No target still gets 1 thread; 2 CPUs cap the count at 2; a zero core
    rate is capped at the queue's 32 cells and not divided by; extreme rates
    do not overflow (u64::MAX target on a 1 B/s core is 32, u64::MAX on
    u64::MAX is 2). Catches: zero threads, more threads than CPUs or than the
    queue's cells, an overflow at extreme rates, a division by a zero rate."""
    assert_equal(_threads(0, 290_000_000, 88), 1)
    assert_equal(_threads(500_000_000, 290_000_000, 2), 2)
    assert_equal(_threads(500_000_000, 0, 88), QUEUE_CELLS)
    assert_equal(_threads(UInt64.MAX, 1, 1000), QUEUE_CELLS)
    assert_equal(_threads(UInt64.MAX, UInt64.MAX, 88), 2)
    assert_equal(QUEUE_CELLS, 32)
    assert_equal(RECHECK_CELLS, 16)


def test_a_cpu_count_below_one_counts_as_one() raises:
    """0 and negative CPU counts give 1 thread however high the target is.
    Catches: a zero or negative thread count, or a cap that fails on the
    value Rust's `NonZeroUsize` rules out."""
    assert_equal(_threads(500_000_000, 290_000_000, 0), 1)
    assert_equal(_threads(UInt64.MAX, 1, -5), 1)


def test_the_core_rate_is_the_bytes_hashed_over_the_time_they_took() raises:
    """Readings 1000, 1050 and 1100 ms (then 5000): two cells in 100 ms is
    2 MiB x 10 per second, and the clock is not read once 100 ms have passed.
    Catches: a rate over the wrong interval, or a measurement that goes on
    reading the clock after its time is up."""
    var clock = _script(1000, 1050, 1100, 5000)
    assert_equal(measure_core_sha_rate(clock), BytesPerSec(2 * MIB * 10))
    assert_equal(clock.left(), 1)


def test_the_measurement_stops_at_256_cells_on_a_clock_that_does_not_move() raises:
    """A clock stuck at one reading ends the measurement at 256 cells, and
    the elapsed 0 ms counts as 1 ms. Catches: a measurement that never stops
    on a clock that does not move, or a division by zero elapsed time."""
    var clock = _script(7)
    assert_equal(measure_core_sha_rate(clock), BytesPerSec(256 * MIB * 1000))


def test_a_clock_one_tick_short_of_100_ms_keeps_the_measurement_going() raises:
    """Readings 0, 99, 99 and 100 ms: 99 ms does not end the measurement, so
    the third cell is hashed and the rate is 3 MiB over 100 ms. Catches: a
    measurement that stops before its 100 ms."""
    var clock = _script(0, 99, 99, 100)
    assert_equal(measure_core_sha_rate(clock), BytesPerSec(3 * MIB * 10))


def main() raises:
    TestSuite.discover_tests[__functions_in_module()]().run()
