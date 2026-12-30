# =============================================================================
# test_health.mojo: the health table of the endpoints (health.mojo) alone, at
# instants the tests choose: which endpoint each pick gives, how long an
# endpoint is set aside, when a probe is due, and what an answer clears.
#
# The cases are the Rust release's crates/objstore-s3/src/s3/health/tests.rs,
# one for one:
#   picks_go_round_the_endpoints_in_turn_and_skip_one_set_aside,
#   the_time_aside_doubles_from_two_seconds_to_thirty_shortened_by_at_most_a_quarter,
#   the_last_endpoint_in_turn_is_never_set_aside,
#   a_failure_of_an_endpoint_already_aside_changes_nothing,
#   a_probe_is_started_once_when_the_time_is_up_and_again_after_its_hold,
#   an_answer_puts_the_endpoint_back_and_clears_its_failures,
#   a_failed_probe_of_an_endpoint_back_in_turn_changes_nothing.
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true

from tierstore_upstream import (
    FIRST_ASIDE_NS,
    Health,
    MAX_ASIDE_NS,
    VERDICT_ALREADY_ASIDE,
    VERDICT_LAST_IN_TURN,
    VERDICT_SET_ASIDE,
    Verdict,
    mix,
)

comptime HOLD = UInt64(62_000_000_000)
comptime T0 = UInt64(1_000_000_000_000)
comptime SECOND = UInt64(1_000_000_000)


def _picks(mut health: Health, now: UInt64, count: Int) -> List[Int]:
    var out = List[Int]()
    for _ in range(count):
        out.append(health.pick(now).index)
    return out^


def _flags(aside: List[Bool]) -> String:
    var out = String()
    for i in range(len(aside)):
        out += "a" if aside[i] else "-"
    return out^


def _count(picks: List[Int], index: Int) -> Int:
    var n = 0
    for i in range(len(picks)):
        if picks[i] == index:
            n += 1
    return n


def test_picks_go_round_the_endpoints_in_turn_and_skip_one_set_aside() raises:
    """The picks go round the endpoints in turn, and, once one is set aside,
    round the others alone, each as often, with no probe before its time is
    up. Catches: a pick that stays on one endpoint, or one that still picks an
    endpoint set aside."""
    var health = Health(3, 7, HOLD)
    assert_equal(_picks(health, T0, 6), [0, 1, 2, 0, 1, 2])
    assert_equal(health.failed(1, T0).kind, VERDICT_SET_ASIDE)
    var after = _picks(health, T0 + 1, 6)
    assert_equal(_count(after, 1), 0)
    assert_equal(_count(after, 0), 3)
    assert_equal(len(health.pick(T0 + 1).probes), 0)
    assert_equal(_flags(health.aside()), "-a-")


def test_the_time_aside_doubles_from_two_seconds_to_thirty_shortened_by_at_most_a_quarter() raises:
    """The time aside is 2 s after the first failure, doubles with each
    failure after it (a failed probe counts as one), and stops at 30 s; each
    time is shortened by at most a quarter of it; and the cut differs between
    upstreams. Catches: a fixed time aside, one that grows without bound, or
    every client of a store coming back to it at the same moment."""
    var full: List[UInt64] = [2, 4, 8, 16, 30, 30, 30, 30]
    var firsts = List[UInt64]()
    for seed in range(64):
        var health = Health(2, UInt64(seed), HOLD)
        var verdict = health.failed(0, T0)
        assert_equal(verdict.kind, VERDICT_SET_ASIDE)
        var times: List[UInt64] = [verdict.aside_ns]
        for _ in range(1, len(full)):
            times.append(health.probe_failed(0, T0).value())
        for n in range(len(full)):
            var whole = full[n] * SECOND
            assert_true(times[n] <= whole and times[n] >= whole - whole // 4)
        var seen = False
        for i in range(len(firsts)):
            seen = seen or firsts[i] == verdict.aside_ns
        if not seen:
            firsts.append(verdict.aside_ns)
    assert_true(len(firsts) > 32)
    assert_equal(FIRST_ASIDE_NS, 2 * SECOND)
    assert_equal(MAX_ASIDE_NS, 30 * SECOND)


def test_the_last_endpoint_in_turn_is_never_set_aside() raises:
    """The last endpoint in turn is never set aside, with two endpoints and
    with one, however often it fails, and the picks then all go to it.
    Catches: every endpoint set aside, leaving none to send to."""
    var two = Health(2, 1, HOLD)
    assert_equal(two.failed(0, T0).kind, VERDICT_SET_ASIDE)
    for _ in range(3):
        assert_equal(two.failed(1, T0).kind, VERDICT_LAST_IN_TURN)
    assert_equal(_flags(two.aside()), "a-")
    assert_equal(_picks(two, T0, 4), [1, 1, 1, 1])

    var one = Health(1, 1, HOLD)
    for _ in range(3):
        assert_equal(one.failed(0, T0).kind, VERDICT_LAST_IN_TURN)
    assert_equal(_flags(one.aside()), "-")
    assert_equal(_picks(one, T0, 2), [0, 0])
    assert_false(Verdict(VERDICT_LAST_IN_TURN, 0).aside())
    assert_true(Verdict(VERDICT_ALREADY_ASIDE, 0).aside())


def test_a_failure_of_an_endpoint_already_aside_changes_nothing() raises:
    """A failure of an endpoint already set aside (a request that was on its
    way to it) changes nothing: its probe is due when the first failure said,
    to the nanosecond, not later. Catches: one stall seen by many requests
    counted as many failures."""
    var health = Health(2, 3, HOLD)
    var aside = health.failed(0, T0).aside_ns
    assert_equal(health.failed(0, T0 + aside // 2).kind, VERDICT_ALREADY_ASIDE)
    assert_equal(len(health.pick(T0 + aside - 1).probes), 0)
    assert_equal(health.pick(T0 + aside).probes, [0])
    assert_equal(health.aside_until(0).value(), T0 + aside + HOLD)


def test_a_probe_is_started_once_when_the_time_is_up_and_again_after_its_hold() raises:
    """A probe is named once when the time aside is up, the endpoint stays
    aside while it is out, and another is named when the probe's hold is up
    with no word of it. Catches: a probe per request, or an endpoint kept
    aside for good by a probe that never reported."""
    var health = Health(3, 5, HOLD)
    var aside = health.failed(2, T0).aside_ns
    var due = T0 + aside
    var first = health.pick(due)
    assert_equal(first.probes, [2])
    assert_true(first.index != 2)
    assert_equal(len(health.pick(due).probes), 0)
    assert_equal(_count(_picks(health, due + HOLD - 1, 4), 2), 0)
    assert_equal(_flags(health.aside()), "--a")
    assert_equal(health.pick(due + HOLD).probes, [2])


def test_an_answer_puts_the_endpoint_back_and_clears_its_failures() raises:
    """An answer puts an endpoint back in turn and clears its failures, so its
    next failure sets it aside for the first time again (at most 2 s), and an
    answer of an endpoint in turn says it was not aside. Catches: failures
    counted across an answer, so a store that blinked once is set aside for
    30 s."""
    var health = Health(2, 9, HOLD)
    assert_equal(health.failed(0, T0).kind, VERDICT_SET_ASIDE)
    for _ in range(3):
        assert_true(Bool(health.probe_failed(0, T0)))
    assert_true(health.answered(0))
    assert_equal(_flags(health.aside()), "--")
    assert_false(health.answered(0))
    var again = health.failed(0, T0)
    assert_equal(again.kind, VERDICT_SET_ASIDE)
    assert_true(again.aside_ns <= FIRST_ASIDE_NS)
    assert_equal(_picks(health, T0, 3), [1, 1, 1])


def test_a_failed_probe_of_an_endpoint_back_in_turn_changes_nothing() raises:
    """A probe with no answer changes nothing for an endpoint another answer
    put back in turn while the probe was out, even when that endpoint is by
    then the last one in turn. Catches: a late probe setting aside the last
    endpoint in turn."""
    var health = Health(2, 11, HOLD)
    var aside = health.failed(0, T0).aside_ns
    assert_equal(health.pick(T0 + aside).probes, [0])
    assert_true(health.answered(0))
    assert_equal(health.failed(1, T0 + aside).kind, VERDICT_SET_ASIDE)
    assert_false(Bool(health.probe_failed(0, T0 + aside)))
    assert_equal(_flags(health.aside()), "-a")
    assert_equal(_picks(health, T0 + aside, 2), [0, 0])


def test_a_table_of_no_endpoint_is_refused_and_mix_spreads_its_input() raises:
    """An upstream of no endpoint is refused by name; `mix` gives SplitMix64's
    values (the first output of the generator seeded 0 is the mix of its
    first step). Catches: a table with nothing to pick, or a mix that is not
    SplitMix64's."""
    var refused = String()
    try:
        _ = Health(0, 1, HOLD)
    except e:
        refused = String(e)
    assert_equal(refused, "UpstreamError: an upstream has at least one endpoint")
    assert_equal(mix(0), UInt64(0xE220A8397B1DCDAF))
    assert_true(mix(1) != mix(2))


def main() raises:
    test_picks_go_round_the_endpoints_in_turn_and_skip_one_set_aside()
    test_the_time_aside_doubles_from_two_seconds_to_thirty_shortened_by_at_most_a_quarter()
    test_the_last_endpoint_in_turn_is_never_set_aside()
    test_a_failure_of_an_endpoint_already_aside_changes_nothing()
    test_a_probe_is_started_once_when_the_time_is_up_and_again_after_its_hold()
    test_an_answer_puts_the_endpoint_back_and_clears_its_failures()
    test_a_failed_probe_of_an_endpoint_back_in_turn_changes_nothing()
    test_a_table_of_no_endpoint_is_refused_and_mix_spreads_its_input()
    print("test_health: PASS")
