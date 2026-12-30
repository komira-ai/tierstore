# =============================================================================
# test_rollback.mojo: the systemd arm's `rollback`: the way back in each mode,
# the waits for a drain, the first install's way back, and what it refuses
# (the Rust release's
# crates/tierstore/src/server/update_hook/systemd_tests/rollback_tests.rs, and
# the rollback cases of drain_tests.rs and first_install_tests.rs).
#
# The steps `cutover` and `verify` are driven through the fake's own model of
# them (`drive`), since only `prepare` and `rollback` are in this release.
# Not ported: the two cases that run `cleanup` first (a rollback after a
# failed `prepare` on an update that was cleaned up, and a `prepare` and
# `rollback` while the old instance drains after `cleanup`), because
# `cleanup` is not in this release.
# =============================================================================

from std.collections import Optional
from std.testing import assert_equal, assert_false, assert_true

from tierstore_hook.args import Step
from tierstore_hook.params import Params
from tierstore_hook.ports import Instance, UnitState
from tierstore_hook.record import Marker, Record
from tierstore_hook.report import Reason
from tierstore_hook.systemd import run_step
from tierstore_hook.testing import (
    CONFIG,
    FakeSystemd,
    NEW,
    NEWER,
    OLD,
    assert_deferred,
    assert_failed,
    assert_ok,
    detail,
    params,
    params_with,
    version_of,
)


def _letters(instances: List[Instance]) -> String:
    """The letters of `instances`, comma separated."""
    var out = String("")
    for i in range(len(instances)):
        if i > 0:
            out += ","
        out += instances[i].letter()
    return out


def _letter_of(instance: Optional[Instance]) -> String:
    """The letter of `instance`, or `none`."""
    if instance:
        return instance.value().letter()
    return String("none")


def _since(lines: List[String], start: Int) -> String:
    """The lines from `start` on, joined with `|`."""
    var out = String("")
    for i in range(start, len(lines)):
        if i > start:
            out += "|"
        out += lines[i]
    return out


def _restart_params() raises -> Params:
    """The params of an update from OLD to NEW in restart mode."""
    return params_with(
        String(NEW),
        Optional[String](String(OLD)),
        String('config_file = "') + CONFIG + '"\nmode = "restart"\n',
    )


def _bytes_of(text: String) -> List[UInt8]:
    """The bytes of `text`."""
    var out = List[UInt8]()
    out.extend(text.as_bytes())
    return out^


def test_a_restart_rollback_stops_the_new_instance_and_starts_the_old() raises:
    """In restart mode the rollback stops the new instance, lays down the
    marker of the old one and starts it, and records nothing in flight with the
    old instance live.

    Catches: a restart rollback that starts the old instance before the new one
    is stopped, or leaves its marker or the record behind.
    """
    var fake = FakeSystemd.installed()
    var p = _restart_params()
    fake.drive(p, [Step.PREPARE, Step.CUTOVER])
    var before = len(fake.actions())
    assert_ok(fake.run_as_hostkeeper(Step.ROLLBACK, p))
    assert_equal(
        _since(fake.actions(), before),
        "units.stop b|markers.set a|units.start a|markers.clear b",
    )
    assert_equal(fake.record(), Record.idle(Optional[Instance](Instance.A)))
    assert_equal(_letters(fake.running()), "a")
    assert_equal(_letters(fake.markers()), "a")


def test_a_rollback_after_prepare_starts_nothing() raises:
    """A rollback after `prepare` alone finds the old instance serving, starts
    nothing and clears the record.

    Catches: a rollback that touches a unit when nothing was started.
    """
    var fake = FakeSystemd.installed()
    var p = params(String(NEW), Optional[String](String(OLD)))
    fake.drive(p, [Step.PREPARE])
    assert_ok(fake.run_as_hostkeeper(Step.ROLLBACK, p))
    for line in fake.actions():
        assert_false(line.startswith("units."), String(line))
    assert_equal(fake.record(), Record.idle(Optional[Instance](Instance.A)))


def test_a_hand_over_rollback_waits_for_both_drains_and_then_finishes() raises:
    """A hand-over rollback waits while the old instance still drains (exit 75,
    reason draining, still reversible), then starts it again, waits while the
    new one drains in turn, and finishes with the old release serving on the old
    letter and nothing in flight.

    Catches: a rollback that starts an instance on top of one that still runs.
    """
    var fake = FakeSystemd.installed()
    fake.set_drain_looks(UInt32(3))
    var p = params(String(NEW), Optional[String](String(OLD)))
    fake.drive(p, [Step.PREPARE, Step.CUTOVER, Step.VERIFY])

    var waits = 0
    var done = fake.run_as_hostkeeper(Step.ROLLBACK, p)
    while done.outcome.code() == 75:
        assert_deferred(done, Reason.DRAINING, UInt64(10))
        assert_true(done.report.reversible)
        waits += 1
        assert_true(waits < 20, "the rollback never finished")
        done = fake.run_as_hostkeeper(Step.ROLLBACK, p)
    assert_ok(done)
    assert_true(waits >= 2, "both drains were waited for: " + String(waits))
    assert_equal(fake.record(), Record.idle(Optional[Instance](Instance.A)))
    assert_equal(_letters(fake.running()), "a")
    assert_equal(_letters(fake.markers()), "a")
    assert_true(fake.peek(Instance.B) == UnitState.INACTIVE)


def test_a_rollback_defers_while_the_old_instance_runs_but_does_not_serve() raises:
    """When the new instance died and the old one runs but does not serve (it
    handed over to an instance that died, and exits), the rollback defers with
    `draining`, still reversible, and the update stays on record.

    Catches: a rollback that fails for good, or starts a second instance, while
    the old one is only exiting.
    """
    var fake = FakeSystemd.installed()
    var p = params(String(NEW), Optional[String](String(OLD)))
    fake.drive(p, [Step.PREPARE, Step.CUTOVER])
    fake.set_unit(Instance.B, UnitState.FAILED, Optional[String]())
    fake.set_unit(Instance.A, UnitState.ACTIVE, Optional[String](String(OLD)))
    var done = fake.run_as_hostkeeper(Step.ROLLBACK, p)
    assert_deferred(done, Reason.DRAINING, UInt64(10))
    assert_true(done.report.reversible)
    assert_true(fake.record().updating)


def test_a_rollback_with_nothing_running_cold_starts_the_old_instance() raises:
    """When neither instance runs the rollback cold-starts the old one on the
    previous release.

    Catches: a rollback that waits or fails when nothing runs.
    """
    var fake = FakeSystemd.installed()
    var p = params(String(NEW), Optional[String](String(OLD)))
    fake.drive(p, [Step.PREPARE, Step.CUTOVER])
    fake.set_unit(Instance.A, UnitState.INACTIVE, Optional[String]())
    fake.set_unit(Instance.B, UnitState.FAILED, Optional[String]())
    var done = fake.run_as_hostkeeper(Step.ROLLBACK, p)
    assert_ok(done)
    assert_true("tierstore@a" in detail(done), String(done))
    assert_equal(_letters(fake.running()), "a")
    assert_equal(_letters(fake.markers()), "a")
    assert_equal(fake.record(), Record.idle(Optional[Instance](Instance.A)))


def test_a_rollback_whose_previous_release_does_not_serve_fails_with_not_ready() raises:
    """A rollback whose previous release does not serve after it started (the
    release is mute) fails with `not_ready` and leaves the update on record.

    Catches: a rollback that clears the record although the old release never
    served.
    """
    var fake = FakeSystemd.installed()
    var p = params(String(NEW), Optional[String](String(OLD)))
    fake.drive(p, [Step.PREPARE, Step.CUTOVER])
    fake.mute(String(OLD))
    var done = fake.run_as_hostkeeper(Step.ROLLBACK, p)
    assert_failed(done, Reason.NOT_READY)
    assert_true(fake.record().updating)


def test_a_rollback_without_a_previous_release_in_the_params_is_bad_params() raises:
    """A rollback of an update whose params name no previous release is
    `bad_params`.

    Catches: a rollback that starts an instance with no release to run.
    """
    var fake = FakeSystemd.installed()
    fake.drive(
        params(String(NEW), Optional[String](String(OLD))), [Step.PREPARE]
    )
    var done = fake.run(Step.ROLLBACK, params(String(NEW), Optional[String]()))
    assert_failed(done, Reason.BAD_PARAMS)


def test_a_rollback_whose_ports_fail_reports_the_port() raises:
    """Each failing port of `rollback` is reported with the reason of its kind:
    the start and the state of a unit, the marker's set and clear, the save of
    the record, and (in restart mode) the stop of the new instance.

    Catches: a port failure that is swallowed or reported with another reason.
    """
    var prefixes = List[String]()
    var reasons = List[Reason]()
    prefixes.append("units.start")
    reasons.append(Reason.UNIT_FAILED)
    prefixes.append("markers.set")
    reasons.append(Reason.STATE_IO)
    prefixes.append("markers.clear")
    reasons.append(Reason.STATE_IO)
    prefixes.append("state.save")
    reasons.append(Reason.STATE_IO)
    prefixes.append("units.state")
    reasons.append(Reason.UNIT_FAILED)
    for i in range(len(prefixes)):
        var fake = FakeSystemd.installed()
        var p = params(String(NEW), Optional[String](String(OLD)))
        fake.drive(p, [Step.PREPARE, Step.CUTOVER])
        fake.fail_on(Optional[String](prefixes[i]))
        assert_failed(fake.run_as_hostkeeper(Step.ROLLBACK, p), reasons[i])

    var fake = FakeSystemd.installed()
    var p = _restart_params()
    fake.drive(p, [Step.PREPARE, Step.CUTOVER])
    fake.fail_on(Optional[String]("units.stop"))
    assert_failed(fake.run_as_hostkeeper(Step.ROLLBACK, p), Reason.UNIT_FAILED)


def test_the_rollback_of_a_first_install_reports_the_port_that_fails() raises:
    """The rollback of a first install reports the ports that fail: the stop of
    the instance, the removal of its marker and the write of the cleared record.

    Catches: a first-install rollback that ignores a failed stop, marker clear
    or save.
    """
    var prefixes = List[String]()
    var reasons = List[Reason]()
    prefixes.append("units.stop")
    reasons.append(Reason.UNIT_FAILED)
    prefixes.append("markers.clear")
    reasons.append(Reason.STATE_IO)
    prefixes.append("state.save")
    reasons.append(Reason.STATE_IO)
    for i in range(len(prefixes)):
        var fake = FakeSystemd.empty()
        var p = params(String(NEW), Optional[String]())
        fake.drive(p, [Step.PREPARE, Step.CUTOVER])
        fake.fail_on(Optional[String](prefixes[i]))
        assert_failed(fake.run(Step.ROLLBACK, p), reasons[i])


def test_the_rollback_of_a_first_install_whose_unit_is_gone_declines_without_stopping_it() raises:
    """The rollback of a first install whose instance is no longer running
    (hostkeeper took the package and its unit file off the host before the
    step, so stopping the unit would fail) stops nothing and still declines with
    `no_previous_release`, so that the install ends failed and not in a halt.

    Catches: a first-install rollback that stops a unit that is not running.
    """
    var fake = FakeSystemd.empty()
    var p = params(String(NEW), Optional[String]())
    fake.drive(p, [Step.PREPARE, Step.CUTOVER])
    var next = fake.running()[0]
    fake.set_unit(next, UnitState.INACTIVE, Optional[String]())
    fake.fail_on(Optional[String]("units.stop"))
    assert_failed(fake.run(Step.ROLLBACK, p), Reason.NO_PREVIOUS_RELEASE)
    assert_equal(len(fake.running()), 0)
    assert_equal(len(fake.markers()), 0)


def test_a_rollback_of_an_update_that_began_with_no_live_instance_starts_the_other_letter() raises:
    """An update that began on a host where nothing served (no record, no
    instance) is rolled back onto the other letter than the one `cutover`
    started: it has no live instance to return to, so the previous release
    starts on b.

    Catches: a rollback that starts the letter `cutover` started, or fails for
    want of a live instance.
    """
    var fake = FakeSystemd.empty()
    var p = params(String(NEW), Optional[String](String(OLD)))
    fake.drive(p, [Step.PREPARE, Step.CUTOVER])
    assert_equal(_letter_of(fake.record().live), "none")
    assert_equal(_letter_of(fake.record().next), "a")

    assert_ok(fake.run_as_hostkeeper(Step.ROLLBACK, p))
    assert_equal(fake.record(), Record.idle(Optional[Instance](Instance.B)))
    assert_equal(_letters(fake.running()), "b")
    assert_equal(_letters(fake.markers()), "b")


def test_rollback_of_another_update_leaves_the_record_left_in_flight_alone() raises:
    """A `rollback` of another update, which hostkeeper runs after a `prepare`
    that failed or was deferred, finds nothing to roll back in the record an
    earlier `cleanup` left in flight (committed, still updating), is reversible,
    and touches nothing.

    Catches: a rollback that fails such params as `bad_params` after the commit,
    which hostkeeper reports as a failed update.
    """
    var fake = FakeSystemd.installed()
    var p = params(String(NEW), Optional[String](String(OLD)))
    fake.drive(p, [Step.PREPARE, Step.CUTOVER, Step.VERIFY])
    var text = String(
        '{\n  "from": "', OLD, '",\n  "fs_live": "a",\n  "fs_next": "b",\n',
        '  "kind": "single",\n  "live": "a",\n  "markers": [\n',
        '    "swapped",\n    "verified",\n    "stopping"\n  ],\n',
        '  "mode": "handover",\n  "next": "b",\n  "schema": 1,\n',
        '  "to": "', NEW, '",\n  "updating": true,\n',
        '  "version": "', version_of(String(NEW)), '"\n}\n',
    )
    fake.set_record_bytes(Optional[List[UInt8]](_bytes_of(text)))
    fake.set_marker(Instance.A, False)
    fake.set_unit(Instance.A, UnitState.INACTIVE, Optional[String]())
    assert_equal(_letters(fake.markers()), "b")
    assert_equal(_letters(fake.running()), "b")

    var left = fake.record()
    var done = fake.run(
        Step.ROLLBACK, params(String(NEWER), Optional[String](String(NEW)))
    )
    assert_ok(done)
    assert_true(done.report.reversible)
    var tail = String(
        "the record is committed, and still in flight, on the last update (",
        NEW, " ", version_of(String(NEW)), ")",
    )
    assert_true(detail(done).endswith(tail), detail(done))
    assert_equal(fake.record(), left)


def test_a_restart_rollback_after_prepare_alone_leaves_the_running_old_instance_running() raises:
    """In restart mode a rollback after `prepare` alone stops the new instance
    (not running), lays down the marker of the old one and starts it, which
    changes nothing for an instance that already runs: the old release keeps
    serving and the record is idle on it.

    Catches: a restart rollback that starts a second copy of a running
    instance, or leaves it stopped.
    """
    var fake = FakeSystemd.installed()
    var p = _restart_params()
    fake.drive(p, [Step.PREPARE])
    assert_ok(fake.run_as_hostkeeper(Step.ROLLBACK, p))
    assert_equal(_letters(fake.running()), "a")
    assert_equal(_letters(fake.markers()), "a")
    assert_equal(fake.record(), Record.idle(Optional[Instance](Instance.A)))
    assert_equal(String(fake.serving_version().value()), version_of(String(OLD)))


def test_a_hand_over_rollback_waits_for_the_old_release_to_take_the_sockets() raises:
    """When the old release opens its cache slowly, the hand-over rollback
    starts it while the new release still answers, looks until the old release
    answers on the public port, and finishes with it serving on its letter and
    the new instance gone.

    Catches: a rollback that takes the answer of the new release for the old
    one, or gives up before the old release took the sockets.
    """
    var fake = FakeSystemd.installed()
    var p = params(String(NEW), Optional[String](String(OLD)))
    fake.drive(p, [Step.PREPARE, Step.CUTOVER])
    fake.set_takeover_looks(UInt32(2))
    assert_ok(fake.run_as_hostkeeper(Step.ROLLBACK, p))
    assert_equal(_letter_of(fake.serving()), "a")
    assert_equal(String(fake.serving_version().value()), version_of(String(OLD)))
    assert_equal(_letters(fake.running()), "a")
    assert_equal(fake.record(), Record.idle(Optional[Instance](Instance.A)))


def _hand_over_to_roll_back() raises -> FakeSystemd:
    """A host after `prepare` and `cutover` of a hand-over from `OLD` to `NEW`:
    `b` serves `NEW`, `a` has ended."""
    var fake = FakeSystemd.installed()
    fake.drive(params(String(NEW), Optional[String](String(OLD))), [Step.PREPARE, Step.CUTOVER])
    return fake^


def _log_has(fake: FakeSystemd, line: String) -> Bool:
    """Whether the fake logged exactly `line`."""
    for item in fake.log():
        if item == line:
            return True
    return False


def test_a_rollback_whose_old_instance_cannot_start_fails_with_probe_failed() raises:
    """A rollback whose old instance fails to start leaves the update on
    record, the instance failed, and fails with `probe_failed`, whatever the
    reason it did not start: the release it runs refuses the node's file, the
    link `current` names no release, the link names a release that cannot hand
    the sockets over, or the node has no file to hand over by.

    Catches: a rollback that clears the record although the old instance never
    started.
    """
    var p = params(String(NEW), Optional[String](String(OLD)))

    var refusing = _hand_over_to_roll_back()
    refusing.set_refusal(String(OLD), "bad key")
    assert_failed(refusing.run(Step.ROLLBACK, p), Reason.PROBE_FAILED)
    assert_true(refusing.peek(Instance.A) == UnitState.FAILED)
    assert_true(_log_has(refusing, String("failed a: ", OLD, " refuses the file: bad key")))
    assert_true(refusing.record().updating)

    var unlinked = _hand_over_to_roll_back()
    unlinked.set_current(Optional[String]())
    assert_failed(run_step(Step.ROLLBACK, p, unlinked), Reason.PROBE_FAILED)
    assert_true(unlinked.peek(Instance.A) == UnitState.FAILED)
    assert_true(_log_has(unlinked, "failed a: current names no release"))
    assert_true(unlinked.record().updating)

    var unknown = _hand_over_to_roll_back()
    unknown.set_current(Optional[String]("/var/lib/hostkeeper/packages/tierstore/0.9.0"))
    assert_failed(run_step(Step.ROLLBACK, p, unknown), Reason.PROBE_FAILED)
    assert_true(unknown.peek(Instance.A) == UnitState.FAILED)
    assert_true(_log_has(unknown, "failed a: cannot bind: the other instance serves"))
    assert_true(unknown.record().updating)

    var fileless = _hand_over_to_roll_back()
    fileless.set_config(Optional[String]())
    assert_failed(fileless.run(Step.ROLLBACK, p), Reason.PROBE_FAILED)
    assert_true(fileless.peek(Instance.A) == UnitState.FAILED)
    assert_true(_log_has(fileless, "failed a: cannot bind: the other instance serves"))
    assert_true(fileless.record().updating)


def test_a_rollback_of_a_committed_update_is_refused_as_committed() raises:
    """A `rollback` of the update whose record took the `stopping` mark fails
    with `committed`, says cleanup has begun, is no longer reversible, and
    touches no unit or marker.

    Catches: a rollback that undoes an update `cleanup` has begun to commit.
    """
    var fake = _hand_over_to_roll_back()
    fake.drive(params(String(NEW), Optional[String](String(OLD))), [Step.VERIFY])
    fake.set_record(fake.record().with_marker(Marker.STOPPING))
    var before = len(fake.actions())
    var done = fake.run(Step.ROLLBACK, params(String(NEW), Optional[String](String(OLD))))
    assert_failed(done, Reason.COMMITTED)
    assert_equal(detail(done), "cleanup has begun: nothing can be rolled back")
    assert_false(done.report.reversible)
    assert_equal(len(fake.actions()), before)
    assert_true(fake.record().committed())


def main() raises:
    test_a_restart_rollback_stops_the_new_instance_and_starts_the_old()
    test_a_rollback_after_prepare_starts_nothing()
    test_a_hand_over_rollback_waits_for_both_drains_and_then_finishes()
    test_a_rollback_defers_while_the_old_instance_runs_but_does_not_serve()
    test_a_rollback_with_nothing_running_cold_starts_the_old_instance()
    test_a_rollback_whose_previous_release_does_not_serve_fails_with_not_ready()
    test_a_rollback_without_a_previous_release_in_the_params_is_bad_params()
    test_a_rollback_whose_ports_fail_reports_the_port()
    test_the_rollback_of_a_first_install_reports_the_port_that_fails()
    test_the_rollback_of_a_first_install_whose_unit_is_gone_declines_without_stopping_it()
    test_a_rollback_of_an_update_that_began_with_no_live_instance_starts_the_other_letter()
    test_rollback_of_another_update_leaves_the_record_left_in_flight_alone()
    test_a_restart_rollback_after_prepare_alone_leaves_the_running_old_instance_running()
    test_a_hand_over_rollback_waits_for_the_old_release_to_take_the_sockets()
    test_a_rollback_whose_old_instance_cannot_start_fails_with_probe_failed()
    test_a_rollback_of_a_committed_update_is_refused_as_committed()
