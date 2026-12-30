# =============================================================================
# test_units.mojo: the small modules of the package on their own: the
# baselines the timeouts are relative to (baseline.mojo), the default
# configuration (config.mojo) and the counters' accessors (stats.mojo).
#
# The cases are the Rust release's crates/tierstore-fetch/tests/units.rs, one
# for one, with the same expected values. Left out, because they test Rust's
# own timers and have no Mojo counterpart (the engine reads its clock
# directly and keeps its timers in its own table):
#   a_manual_sleep_completes_only_when_the_clock_reaches_its_deadline,
#   a_manual_sleep_to_a_deadline_in_the_past_completes_on_first_poll,
#   a_manual_timer_follows_and_shares_its_clock,
#   advancing_the_clock_wakes_only_the_sleeps_that_are_due,
#   the_tokio_timer_time_does_not_go_backward,
#   a_tokio_sleep_to_a_deadline_already_passed_completes_on_first_poll,
#   a_tokio_sleep_to_a_deadline_already_passed_completes_when_awaited,
#   a_tokio_sleep_to_a_deadline_ahead_completes_when_awaited.
# Two cases are added that have no Rust counterpart, so every line of
# config.mojo and stats.mojo runs:
#   the_ceiling_sets_the_buffer_pool_and_the_dirty_cap,
#   the_counters_arm_disarm_and_take_in_the_levels.
# =============================================================================

from std.testing import assert_equal, assert_true

from tierstore_fetch import (
    Baselines,
    DEFAULT_CEILING_BYTES,
    DIRTY_CAP_MAX_BYTES,
    EngineConfig,
    GET_DEMAND_SUB,
    GET_GRID_PART,
    GET_HEDGE,
    GET_RETRY,
    Level,
    SAMPLES,
    Stats,
    TIMER_BACKOFF,
    TIMER_BAD_CELL,
    TIMER_EVICT_POLL,
    TIMER_FIRST_BYTE,
    TIMER_HEDGE,
    TIMER_LOCATE,
    TIMER_LOST_TTL,
    TIMER_STALL,
    buffer_bytes_for,
    dirty_cap_for,
    timeout,
)

comptime MIB = UInt64(1) << 20


def _v(o: Optional[UInt64]) raises -> Int:
    """The value of a quantile, or -1 when there is none."""
    return Int(o.value()) if o else -1


def test_a_baseline_with_no_samples_has_no_quantile() raises:
    """With no sample every quantile is absent, in every size class. Catches: a
    quantile invented from no sample."""
    var b = Baselines()
    for c in range(3):
        var sc = UInt8(c)
        assert_equal(_v(b.first_byte_p50(sc)), -1)
        assert_equal(_v(b.first_byte_p99(sc)), -1)
        assert_equal(_v(b.ms_per_mib_p50(sc)), -1)


def test_first_byte_quantiles_are_the_nearest_rank_of_the_samples() raises:
    """The p50 and p99 of the samples 1 to 100 are 50 and 99 (nearest rank),
    whatever the order they arrived in. Catches: a quantile that is not the
    nearest rank."""
    var b = Baselines()
    for i in range(100):
        b.first_byte(0, UInt32(100 - i))
    assert_equal(_v(b.first_byte_p50(0)), 50)
    assert_equal(_v(b.first_byte_p99(0)), 99)


def test_a_single_sample_is_every_quantile() raises:
    """One sample is every quantile. Catches: a quantile of one sample that is
    not that sample."""
    var b = Baselines()
    b.first_byte(1, 42)
    b.ms_per_mib(1, 17)
    assert_equal(_v(b.first_byte_p50(1)), 42)
    assert_equal(_v(b.first_byte_p99(1)), 42)
    assert_equal(_v(b.ms_per_mib_p50(1)), 17)


def test_only_the_last_samples_are_kept() raises:
    """Only the last SAMPLES samples count: after 200 samples the oldest 72 are
    gone. Catches: a quantile taken over samples that should have been
    dropped."""
    var b = Baselines()
    for i in range(1, 201):
        b.first_byte(0, UInt32(i))
        b.ms_per_mib(0, UInt32(i))
    assert_equal(SAMPLES, 128)
    assert_equal(_v(b.first_byte_p50(0)), 136)
    assert_equal(_v(b.first_byte_p99(0)), 199)
    assert_equal(_v(b.ms_per_mib_p50(0)), 136)


def test_the_network_baseline_is_the_median_of_its_samples() raises:
    """The network median of a class is the nearest-rank median of its samples.
    Catches: a network median that is not the nearest rank."""
    var b = Baselines()
    var samples: List[UInt32] = [30, 10, 20, 50, 40]
    for i in range(len(samples)):
        b.ms_per_mib(2, samples[i])
    assert_equal(_v(b.ms_per_mib_p50(2)), 30)


def test_classes_and_signals_are_kept_apart() raises:
    """The size classes are separate, and a sample of one signal does not show
    in the other. Catches: samples of one class or signal read in another."""
    var b = Baselines()
    b.first_byte(0, 7)
    b.ms_per_mib(1, 9)
    assert_equal(_v(b.first_byte_p50(0)), 7)
    assert_equal(_v(b.first_byte_p50(1)), -1)
    assert_equal(_v(b.first_byte_p50(2)), -1)
    assert_equal(_v(b.ms_per_mib_p50(0)), -1)
    assert_equal(_v(b.ms_per_mib_p50(1)), 9)
    assert_equal(_v(b.ms_per_mib_p50(2)), -1)


def test_size_classes_above_two_clamp_to_the_last_class() raises:
    """A size class above the last shares the last class's samples. Catches: a
    size class above the last that does not clamp."""
    var b = Baselines()
    b.first_byte(2, 11)
    b.ms_per_mib(200, 13)
    assert_equal(_v(b.first_byte_p50(3)), 11)
    assert_equal(_v(b.first_byte_p99(255)), 11)
    assert_equal(_v(b.ms_per_mib_p50(2)), 13)
    assert_equal(_v(b.first_byte_p50(1)), -1)


def test_a_timeout_is_the_larger_of_the_floor_and_the_factor_times_the_baseline() raises:
    """A timeout is the larger of its floor and the factor times the baseline;
    with no baseline it is the floor; a huge baseline saturates instead of
    wrapping. Catches: a timeout that is not max(floor, factor x baseline),
    or that overflows."""
    var got: List[UInt64] = [
        timeout(2_000, 8, Optional[UInt64]()),
        timeout(2_000, 8, Optional[UInt64](10)),
        timeout(2_000, 8, Optional[UInt64](250)),
        timeout(2_000, 8, Optional[UInt64](300)),
        timeout(500, 0, Optional[UInt64](1_000)),
        timeout(500, 8, Optional[UInt64](UInt64.MAX)),
        timeout(500, 8, Optional[UInt64](UInt64.MAX // 8 + 1)),
    ]
    assert_equal(got, [2_000, 2_000, 2_000, 2_400, 500, UInt64.MAX, UInt64.MAX])


def test_the_default_configuration_is_the_designs_starting_values() raises:
    """The default configuration holds the design's starting values (4.4 to
    4.6). Catches: a default constant that drifts from the design."""
    var c = EngineConfig()
    assert_equal(c.small_pack_max, 32 * MIB)
    assert_equal(c.first_piece_min_cells, UInt32(2))
    assert_equal(c.first_piece_max_cells, UInt32(4))
    assert_equal(c.ramp_first_cells, UInt32(4))
    assert_equal(c.sub_range_max_cells, UInt32(4))
    assert_equal(c.window_packs, 3)
    assert_equal(c.max_attempts, UInt32(3))
    assert_equal(c.stall_floor_ms, UInt64(500))
    assert_equal(c.stall_factor, UInt64(8))
    assert_equal(c.first_byte_floor_ms, UInt64(2_000))
    assert_equal(c.first_byte_factor, UInt64(8))
    assert_equal(c.hedge_floor_ms, UInt64(30))
    assert_equal(c.hedge_factor, UInt64(2))
    assert_equal(c.degraded_hedge_max, 4 * MIB)
    assert_equal(c.hedge_permits, 1)
    assert_equal(c.stall_retry_window_ms, UInt64(2_000))
    assert_equal(c.unavailable_wait_ms, UInt64(600_000))
    assert_equal(c.bad_cell_ms, UInt64(60_000))


def test_a_configuration_compares_by_value() raises:
    """A configuration equals its copy and differs when one value does.
    Catches: a comparison that ignores a value or compares identity."""
    var c = EngineConfig()
    var changed = c.copy()
    changed.max_attempts = 4
    assert_true(c.copy() == c)
    assert_true(not (changed == c))


def test_gets_are_counted_by_kind_and_summed() raises:
    """Each kind of GET reads its own slot of the counters, and the total is
    their sum. Catches: a counter accessor that reads the wrong slot."""
    var s = Stats()
    s.gets_by_kind = [1, 20, 300, 4_000]
    assert_equal(s.gets(GET_GRID_PART), UInt64(1))
    assert_equal(s.gets(GET_DEMAND_SUB), UInt64(20))
    assert_equal(s.gets(GET_RETRY), UInt64(300))
    assert_equal(s.gets(GET_HEDGE), UInt64(4_000))
    assert_equal(s.total_gets(), UInt64(4_321))


def test_armed_timers_are_read_by_kind() raises:
    """Each kind of timer reads its own slot of the armed timers; a new Stats
    has none armed and no GET. Catches: a counter accessor that reads the
    wrong slot."""
    var s = Stats()
    s.timers = [1, 2, 3, 4, 5, 6, 7, 8]
    var kinds: List[UInt8] = [
        TIMER_FIRST_BYTE,
        TIMER_STALL,
        TIMER_HEDGE,
        TIMER_BACKOFF,
        TIMER_LOCATE,
        TIMER_BAD_CELL,
        TIMER_LOST_TTL,
        TIMER_EVICT_POLL,
    ]
    var armed = List[UInt32]()
    var fresh_total = UInt32(0)
    var fresh = Stats()
    for i in range(len(kinds)):
        armed.append(s.armed(kinds[i]))
        fresh_total += fresh.armed(kinds[i])
    assert_equal(armed, [1, 2, 3, 4, 5, 6, 7, 8])
    assert_equal(fresh_total, UInt32(0))
    assert_equal(fresh.total_gets(), UInt64(0))


def test_the_ceiling_sets_the_buffer_pool_and_the_dirty_cap() raises:
    """The dirty cap of a ceiling is min(256 MiB, 2 x ceiling), its buffer pool
    is the ceiling plus 32 MiB (saturating), and with_ceiling applies both
    to a copy (no Rust counterpart: config.rs has no test of its own).
    Catches: a dirty cap above 256 MiB or below twice a small ceiling, a
    pool without its headroom, or a wrapping sum."""
    assert_equal(dirty_cap_for(0), UInt64(0))
    assert_equal(dirty_cap_for(64 * MIB), 128 * MIB)
    assert_equal(dirty_cap_for(128 * MIB), 256 * MIB)
    assert_equal(dirty_cap_for(200 * MIB), DIRTY_CAP_MAX_BYTES)
    assert_equal(dirty_cap_for(UInt64.MAX), DIRTY_CAP_MAX_BYTES)
    assert_equal(buffer_bytes_for(DEFAULT_CEILING_BYTES), 416 * MIB)
    assert_equal(buffer_bytes_for(UInt64.MAX), UInt64.MAX)
    var c = EngineConfig()
    assert_equal(c.buffer_bytes, 416 * MIB)
    assert_equal(c.dirty_cap_bytes, 256 * MIB)
    var small = c.with_ceiling(64 * MIB)
    assert_equal(small.buffer_bytes, 96 * MIB)
    assert_equal(small.dirty_cap_bytes, 128 * MIB)
    assert_equal(c.buffer_bytes, 416 * MIB)


def test_the_counters_arm_disarm_and_take_in_the_levels() raises:
    """A timer armed is counted and a timer ended is taken off, never below
    zero; a GET is counted in its kind; memory and wants take in the gate
    levels and the want counts (no Rust counterpart: stats.rs has no test of
    its own). Catches: a timer count that wraps below zero, a GET counted in
    another kind, or a level read into the wrong counter."""
    var s = Stats()
    s.arm(TIMER_STALL)
    s.arm(TIMER_STALL)
    s.disarm(TIMER_STALL)
    s.disarm(TIMER_HEDGE)
    assert_equal(s.armed(TIMER_STALL), UInt32(1))
    assert_equal(s.armed(TIMER_HEDGE), UInt32(0))
    s.count_get(GET_HEDGE)
    s.count_get(GET_HEDGE)
    assert_equal(s.gets(GET_HEDGE), UInt64(2))
    assert_equal(s.total_gets(), UInt64(2))
    s.memory(Level(3, 4, 5, 6, 7), Level(10, 20, 30, 40, 50))
    assert_equal(s.buffers, UInt64(3))
    assert_equal(s.buffers_peak, UInt64(4))
    assert_equal(s.buffers_waiting, UInt64(6))
    assert_equal(s.dirty_bytes, UInt64(10))
    assert_equal(s.dirty_bytes_peak, UInt64(20))
    assert_equal(s.dirty_bytes_admitted, UInt64(30))
    assert_equal(s.dirty_waiting, UInt64(40))
    assert_equal(s.dirty_stalls, UInt64(50))
    s.wants(1, 2, 3, 4)
    assert_equal(s.wants_held, UInt64(1))
    assert_equal(s.wants_limit, UInt64(2))
    assert_equal(s.wants_declined, UInt64(3))
    assert_equal(s.fills_held, UInt64(4))


def main() raises:
    test_a_baseline_with_no_samples_has_no_quantile()
    print("test_a_baseline_with_no_samples_has_no_quantile: PASS")
    test_first_byte_quantiles_are_the_nearest_rank_of_the_samples()
    print("test_first_byte_quantiles_are_the_nearest_rank_of_the_samples: PASS")
    test_a_single_sample_is_every_quantile()
    print("test_a_single_sample_is_every_quantile: PASS")
    test_only_the_last_samples_are_kept()
    print("test_only_the_last_samples_are_kept: PASS")
    test_the_network_baseline_is_the_median_of_its_samples()
    print("test_the_network_baseline_is_the_median_of_its_samples: PASS")
    test_classes_and_signals_are_kept_apart()
    print("test_classes_and_signals_are_kept_apart: PASS")
    test_size_classes_above_two_clamp_to_the_last_class()
    print("test_size_classes_above_two_clamp_to_the_last_class: PASS")
    test_a_timeout_is_the_larger_of_the_floor_and_the_factor_times_the_baseline()
    print("test_a_timeout_is_the_larger_of_the_floor_and_the_factor_times_the_baseline: PASS")
    test_the_default_configuration_is_the_designs_starting_values()
    print("test_the_default_configuration_is_the_designs_starting_values: PASS")
    test_a_configuration_compares_by_value()
    print("test_a_configuration_compares_by_value: PASS")
    test_gets_are_counted_by_kind_and_summed()
    print("test_gets_are_counted_by_kind_and_summed: PASS")
    test_armed_timers_are_read_by_kind()
    print("test_armed_timers_are_read_by_kind: PASS")
    test_the_ceiling_sets_the_buffer_pool_and_the_dirty_cap()
    print("test_the_ceiling_sets_the_buffer_pool_and_the_dirty_cap: PASS")
    test_the_counters_arm_disarm_and_take_in_the_levels()
    print("test_the_counters_arm_disarm_and_take_in_the_levels: PASS")
