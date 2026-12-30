# =============================================================================
# test_stale.mojo: a record of another update, in flight and not committed,
# whose updater is gone: `prepare` (past that update's cutover) and `rollback`
# roll it back first with its own target and releases, or keep it and refuse
# (the Rust release's
# crates/tierstore/src/server/update_hook/systemd_tests/stale_tests.rs; the
# `cutover`, `verify` and `cleanup` of the hook are not in this release, so the
# one case that ran them as a second order is not ported).
# =============================================================================

from std.collections import Optional
from std.testing import assert_equal, assert_false, assert_true

from tierstore_hook.args import Step
from tierstore_hook.ports import Instance, UnitState
from tierstore_hook.record import Marker, Record
from tierstore_hook.report import Reason, debug_option
from tierstore_hook.testing import (
    NEW,
    NEWER,
    OLD,
    FakeSystemd,
    assert_deferred,
    assert_failed,
    assert_ok,
    detail,
    params,
    version_of,
)


def _join(lines: List[String]) -> String:
    """The lines joined by commas, to compare lists in one assertion."""
    var out = String()
    for i in range(len(lines)):
        if i > 0:
            out += ","
        out += lines[i]
    return out


def _letters(instances: List[Instance]) -> String:
    """The letters of the instances, joined by commas."""
    var out = List[String]()
    for instance in instances:
        out.append(instance.letter())
    return _join(out)


def _mentions(lines: List[String], start: Int, text: String) -> Bool:
    """Whether a line of `lines` from index `start` on contains `text`."""
    for i in range(start, len(lines)):
        if text in lines[i]:
            return True
    return False


def _has_line(lines: List[String], line: String) -> Bool:
    """Whether `lines` holds exactly `line`."""
    for item in lines:
        if item == line:
            return True
    return False


def _left_by_a_gone_updater() raises -> FakeSystemd:
    """The host after the update to `NEW` swapped and its updater went away:
    `tierstore@a` serves `OLD` again, `tierstore@b` is inactive, and the
    record still has that update in flight, past its cutover."""
    var fake = FakeSystemd.installed()
    fake.drive(params(NEW, Optional[String](OLD)), [Step.PREPARE, Step.CUTOVER])
    fake.set_unit(Instance.B, UnitState.INACTIVE, Optional[String]())
    fake.set_unit(Instance.A, UnitState.ACTIVE, Optional[String](OLD), True)
    fake.set_installed(Optional[String](OLD))
    var stale = fake.record()
    assert_true(stale.updating)
    assert_true(stale.has(Marker.SWAPPED))
    assert_false(stale.committed())
    return fake^


def _committed() raises -> FakeSystemd:
    """The host after the update to `NEW` verified and its record took the
    `stopping` mark: committed, in flight."""
    var fake = FakeSystemd.installed()
    fake.drive(
        params(NEW, Optional[String](OLD)),
        [Step.PREPARE, Step.CUTOVER, Step.VERIFY],
    )
    fake.set_record(fake.record().with_marker(Marker.STOPPING))
    return fake^


def _whose() -> String:
    """The words that say the record is of the update to `NEW`, and the step
    of the one to `NEWER`."""
    return (
        "the record is of the update to "
        + NEW
        + " "
        + version_of(NEW)
        + ", not "
        + NEWER
        + " "
        + version_of(NEWER)
    )


def _rolled_back_note() -> String:
    """The note that leads the detail of a step that rolled the update to
    `NEW` back."""
    return (
        _whose()
        + ": rolled back with its own target and releases (rolled back:"
        " tierstore@a serves "
        + version_of(OLD)
        + ")"
    )


def _kept(staged: String, previous: String) -> String:
    """The refusal of params of `staged` that name `previous` while the
    update to `NEW`, which started from `OLD`, is on record."""
    return (
        "the params name "
        + staged
        + " "
        + version_of(staged)
        + ", and the update on record is "
        + debug_option(Optional[String](NEW))
        + " "
        + debug_option(Optional[String](version_of(NEW)))
        + ": the update to "
        + version_of(NEW)
        + " returns the host to "
        + OLD
        + ", and the params name "
        + previous
        + " as the release the host runs: it is rolled back only by params"
        " that name the release it started from"
    )


def _world(mut fake: FakeSystemd) raises -> String:
    """The record, the running instances and the markers of the fake in one
    text, to prove that a step touched nothing."""
    return (
        String(fake.record())
        + "|"
        + _letters(fake.running())
        + "|"
        + _letters(fake.markers())
    )


def test_the_rollback_of_the_next_order_rolls_back_a_stale_update_with_its_own_target() raises:
    """The `rollback` of the next order (to `NEWER`, from `OLD`) rolls back the
    update to `NEW` on record with that update's own target and releases: the
    marker of `b` goes, `a` serves on, the record is at rest, the detail says
    whose update it rolled back, nothing of `NEW` is read, and a run again
    finds nothing in flight.
    Catches: the `bad_params` of the record of another update, after which
    hostkeeper halts the service and the host never takes another version by
    itself."""
    var fake = _left_by_a_gone_updater()
    var next = params(NEWER, Optional[String](OLD))
    var before = len(fake.log())
    var done = fake.run(Step.ROLLBACK, next)
    assert_ok(done)
    assert_equal(
        detail(done),
        _rolled_back_note() + "; nothing to roll back: no update is in flight",
    )
    assert_true(done.report.reversible)
    assert_equal(fake.record(), Record.idle(Instance.A))
    assert_equal(_letters(fake.running()), "a")
    assert_equal(_letters(fake.markers()), "a")
    assert_equal(
        _join(fake.binary_acts()),
        _join(
            [
                "host.install_binary " + NEW,
                "units.start b",
                "host.install_binary " + OLD,
            ]
        ),
    )
    assert_false(_mentions(fake.log(), before, NEW))
    var again = fake.run(Step.ROLLBACK, next)
    assert_ok(again)
    assert_equal(detail(again), "nothing to roll back: no update is in flight")


def test_prepare_of_the_next_order_rolls_back_a_stale_update_and_prepares_its_own() raises:
    """The `prepare` of the next order finds the update to `NEW` past its
    cutover on record, rolls it back first, prepares its own update from the
    record at rest, and that update goes through to its verify.
    Catches: the `out_of_order` refusal that made hostkeeper run the
    `rollback` that refused with `bad_params`."""
    var fake = _left_by_a_gone_updater()
    var next = params(NEWER, Optional[String](OLD))
    var done = fake.run(Step.PREPARE, next)
    assert_ok(done)
    assert_equal(
        detail(done),
        _rolled_back_note()
        + "; prepared "
        + version_of(NEWER)
        + ": handover, serving tierstore@a, next tierstore@b",
    )
    var record = fake.record()
    assert_true(record.updating)
    assert_equal(len(record.markers), 0)
    assert_equal(record.to.value(), NEWER)
    assert_equal(record.from_release.value(), OLD)
    assert_equal(record.live.value().letter(), "a")
    assert_equal(record.next.value().letter(), "b")
    assert_equal(_letters(fake.markers()), "a")
    fake.drive(next, [Step.CUTOVER, Step.VERIFY])
    assert_equal(fake.serving().value().letter(), "b")
    assert_true(fake.record().has(Marker.VERIFIED))


def test_a_stale_update_whose_instance_still_serves_is_handed_back_before_the_next_prepare() raises:
    """When the instance the update on record started has drained away and
    `b` still runs `NEW`, the next `prepare` brings `a` back on `OLD`, which
    takes the sockets from `b`, and defers while `b` drains with the record
    kept as it was; the run after `b` has ended rolls the update back and
    prepares the next one.
    Catches: a step that records over an update whose instance still serves,
    or that stops it under its connections."""
    var fake = FakeSystemd.installed()
    fake.drive(params(NEW, Optional[String](OLD)), [Step.PREPARE, Step.CUTOVER])
    fake.set_unit(Instance.A, UnitState.INACTIVE, Optional[String]())
    assert_equal(_letters(fake.running()), "b")
    var stale = fake.record()
    fake.set_drain_looks(100)
    var next = params(NEWER, Optional[String](OLD))
    var waits = fake.run(Step.PREPARE, next)
    assert_deferred(waits, Reason.DRAINING, 10)
    assert_equal(
        detail(waits),
        _whose()
        + ", and its rollback with its own target and releases is not done;"
        " tierstore@a and tierstore@b both run, and one of them drains: the"
        " rollback waits",
    )
    assert_equal(fake.record(), stale)
    assert_equal(_letters(fake.running()), "a,b")
    assert_false(_has_line(fake.actions(), "units.stop b"))

    fake.set_unit(Instance.B, UnitState.INACTIVE, Optional[String]())
    var done = fake.run(Step.PREPARE, next)
    assert_ok(done)
    assert_true(detail(done).startswith(_rolled_back_note()), String(done))
    assert_equal(fake.record().to.value(), NEWER)
    assert_equal(_letters(fake.running()), "a")


def test_a_stale_update_whose_staged_release_is_gone_is_rolled_back_without_it() raises:
    """The steps of the next order read nothing of `NEW` (its directory may be
    gone from the host), so the next update is prepared all the same.
    Catches: a rollback that asks the staged release, or puts its binary in
    place, and fails on a host that no longer has it."""
    var fake = _left_by_a_gone_updater()
    var before = len(fake.log())
    var done = fake.run(Step.PREPARE, params(NEWER, Optional[String](OLD)))
    assert_ok(done)
    assert_false(_mentions(fake.log(), before, NEW))
    assert_equal(fake.record().to.value(), NEWER)


def test_a_committed_stale_update_is_finished_and_never_rolled_back() raises:
    """A committed record of another update still in flight is finished by
    the next `prepare` (the new instance stays live, the old one's marker
    goes) and never rolled back; a `rollback` of params that name the release
    that update started from finds nothing to roll back and touches nothing.
    Catches: a rule that rolls back what `cleanup` has committed."""
    var fake = _committed()
    var before = len(fake.actions())
    var done = fake.run(Step.ROLLBACK, params(NEWER, Optional[String](OLD)))
    assert_ok(done)
    assert_true(detail(done).startswith("nothing to roll back"), String(done))
    assert_equal(len(fake.actions()), before)
    assert_true(fake.record().committed())
    assert_true(fake.record().updating)

    var second = _committed()
    var finished = second.run(Step.PREPARE, params(NEWER, Optional[String](NEW)))
    assert_ok(finished)
    assert_true(
        detail(finished).startswith(
            "finished the committed update to " + version_of(NEW)
        ),
        String(finished),
    )
    assert_false(
        _has_line(second.binary_acts(), "host.install_binary " + OLD)
    )
    assert_equal(second.record().live.value().letter(), "b")
    assert_equal(_letters(second.markers()), "b")


def test_a_committed_update_whose_old_instance_still_runs_is_finished_with_a_note_of_the_drain() raises:
    """A `prepare` that finishes a committed update whose old instance still
    runs (it drains) says which unit still drains and ends by itself, takes
    the old instance's marker away and records the new one as live.

    Catches: a finish that stops the old instance, or says nothing of the one
    that still runs.
    """
    var fake = _committed()
    fake.set_draining(Instance.A, OLD, UInt32(1))
    var done = fake.run(Step.PREPARE, params(NEWER, Optional[String](NEW)))
    assert_ok(done)
    assert_true(
        detail(done).startswith(
            "finished the committed update to "
            + version_of(NEW)
            + "; tierstore@a still drains and ends by itself; "
        ),
        String(done),
    )
    assert_equal(fake.record().live.value().letter(), "b")
    assert_equal(_letters(fake.markers()), "b")
    assert_false(_has_line(fake.actions(), "units.stop a"))


def test_an_order_that_races_an_update_in_its_cutover_is_refused() raises:
    """An order that races an update still in its cutover is refused:
    hostkeeper moved `current` to `NEW` before that cutover, so the second
    order names `NEW` as the release the host runs, its `prepare` is
    `out_of_order` and its `rollback` `bad_params` with why the record is
    kept; the host and the record are as they were.
    Catches: a second order that rolls back an update whose updater is
    alive."""
    var fake = FakeSystemd.installed()
    fake.drive(params(NEW, Optional[String](OLD)), [Step.PREPARE, Step.CUTOVER])
    var before = _world(fake)
    var actions = len(fake.actions())
    var racing = params(NEWER, Optional[String](NEW))
    assert_failed(fake.run(Step.PREPARE, racing), Reason.OUT_OF_ORDER)
    var refused = fake.run(Step.ROLLBACK, racing)
    assert_failed(refused, Reason.BAD_PARAMS)
    assert_equal(detail(refused), _kept(NEWER, NEW))
    assert_equal(_world(fake), before)
    assert_equal(len(fake.actions()), actions)


def test_a_stale_first_install_is_kept() raises:
    """A first install of another update on record is kept: its rollback
    stops the instance it started, which only the params it was written under
    may do, so the next order's `rollback` refuses it with why and its
    `prepare` is `out_of_order`, both touching nothing.
    Catches: a second order that stops the only instance of a first
    install."""
    var fake = FakeSystemd.empty()
    fake.drive(params(NEW, Optional[String]()), [Step.PREPARE, Step.CUTOVER])
    var record = fake.record()
    var actions = len(fake.actions())
    var next = params(NEWER, Optional[String]())
    assert_failed(fake.run(Step.PREPARE, next), Reason.OUT_OF_ORDER)
    var refused = fake.run(Step.ROLLBACK, next)
    assert_failed(refused, Reason.BAD_PARAMS)
    assert_equal(
        detail(refused),
        "the params name "
        + NEWER
        + " "
        + version_of(NEWER)
        + ", and the update on record is "
        + debug_option(Optional[String](NEW))
        + " "
        + debug_option(Optional[String](version_of(NEW)))
        + ": the first install of "
        + version_of(NEW)
        + " is rolled back only with the params it was written under: it"
        " stops the instance it started, which no other order may do",
    )
    assert_equal(fake.record(), record)
    assert_equal(len(fake.actions()), actions)


def test_a_stale_update_is_kept_by_params_with_no_previous_release() raises:
    """The next order whose params name no previous release (a first install)
    keeps the update to `NEW` on record, which started from `OLD`, and says
    so.
    Catches: a rule that takes any release for the one the update started
    from."""
    var fake = _left_by_a_gone_updater()
    var stale = fake.record()
    var refused = fake.run(Step.ROLLBACK, params(NEWER, Optional[String]()))
    assert_failed(refused, Reason.BAD_PARAMS)
    assert_true(
        detail(refused).endswith(
            "and the params name no release as the release the host runs: it"
            " is rolled back only by params that name the release it started"
            " from"
        ),
        String(refused),
    )
    assert_equal(fake.record(), stale)


def test_a_stale_update_before_its_cutover_is_prepared_over() raises:
    """A `prepare` of the next order that finds the update on record before
    its cutover (`prepare` ran, `cutover` never did) prepares over it with no
    rollback of it.
    Catches: a rule that rolls back what never started."""
    var fake = FakeSystemd.installed()
    fake.drive(params(NEW, Optional[String](OLD)), [Step.PREPARE])
    var actions = len(fake.actions())
    var done = fake.run(Step.PREPARE, params(NEWER, Optional[String](OLD)))
    assert_ok(done)
    assert_true(detail(done).startswith("prepared"), String(done))
    assert_equal(len(fake.actions()), actions)
    assert_equal(fake.record().to.value(), NEWER)


def test_a_stale_rollback_that_fails_keeps_the_record() raises:
    """A stale update whose rollback fails is reported with what was asked
    and why, and leaves the record as it was, so that a run again goes on
    from there.
    Catches: a failed rollback that rewrites or drops the record of the
    update, or hides what was asked."""
    var fake = _left_by_a_gone_updater()
    var stale = fake.record()
    fake.fail_on(Optional[String]("host.install_binary"))
    var done = fake.run(Step.ROLLBACK, params(NEWER, Optional[String](OLD)))
    assert_failed(done, Reason.HOST_FAILED)
    assert_true(
        detail(done).startswith(
            _whose()
            + ", and its rollback with its own target and releases is not"
            " done; "
        ),
        String(done),
    )
    assert_equal(fake.record(), stale)
    fake.fail_on(Optional[String]())
    assert_ok(fake.run(Step.ROLLBACK, params(NEWER, Optional[String](OLD))))
    assert_equal(fake.record(), Record.idle(Instance.A))


def test_a_prepare_that_fails_after_the_stale_rollback_leaves_the_record_at_rest() raises:
    """When the next order's own `prepare` fails after the update on record
    was rolled back (its staged release refuses the node's file), the detail
    says both, the record stays at rest, and the `rollback` that follows has
    nothing to roll back.
    Catches: a failure that hides the rollback it follows, or one that leaves
    the record of either update in flight."""
    var fake = _left_by_a_gone_updater()
    fake.set_refusal(NEWER, "unknown key")
    var next = params(NEWER, Optional[String](OLD))
    var done = fake.run(Step.PREPARE, next)
    assert_failed(done, Reason.CONFIG_REFUSED)
    assert_true(
        detail(done).startswith(
            _rolled_back_note() + "; the staged release "
        ),
        String(done),
    )
    assert_equal(fake.record(), Record.idle(Instance.A))
    var back = fake.run(Step.ROLLBACK, next)
    assert_ok(back)
    assert_equal(detail(back), "nothing to roll back: no update is in flight")


def main() raises:
    test_the_rollback_of_the_next_order_rolls_back_a_stale_update_with_its_own_target()
    test_prepare_of_the_next_order_rolls_back_a_stale_update_and_prepares_its_own()
    test_a_stale_update_whose_instance_still_serves_is_handed_back_before_the_next_prepare()
    test_a_stale_update_whose_staged_release_is_gone_is_rolled_back_without_it()
    test_a_committed_stale_update_is_finished_and_never_rolled_back()
    test_a_committed_update_whose_old_instance_still_runs_is_finished_with_a_note_of_the_drain()
    test_an_order_that_races_an_update_in_its_cutover_is_refused()
    test_a_stale_first_install_is_kept()
    test_a_stale_update_is_kept_by_params_with_no_previous_release()
    test_a_stale_update_before_its_cutover_is_prepared_over()
    test_a_stale_rollback_that_fails_keeps_the_record()
    test_a_prepare_that_fails_after_the_stale_rollback_leaves_the_record_at_rest()
