# =============================================================================
# test_session.mojo: what every step of the systemd arm does before it acts:
# the lock and the record (the Rust release's
# crates/tierstore/src/server/update_hook/systemd_tests/session_tests.rs, for
# the steps this release has, `prepare` and `rollback`; the cases of the other
# steps and of `uninstall` are not ported).
# =============================================================================

from std.collections import Optional
from std.testing import assert_equal, assert_false, assert_true

from tierstore_hook.args import Step
from tierstore_hook.ports import Instance
from tierstore_hook.record import Marker, Mode, Record
from tierstore_hook.report import Reason
from tierstore_hook.testing import (
    FakeSystemd,
    NEW,
    OLD,
    assert_failed,
    assert_ok,
    detail,
    params,
    version_of,
)


def _bytes_of(text: String) -> List[UInt8]:
    """The bytes of `text`."""
    var out = List[UInt8]()
    out.extend(text.as_bytes())
    return out^


def _steps() -> List[Step]:
    """The steps of this release's systemd arm."""
    var steps = List[Step]()
    steps.append(Step.PREPARE)
    steps.append(Step.ROLLBACK)
    return steps^


def test_every_step_fails_with_locked_when_another_step_holds_the_lock() raises:
    """A step that finds the lock of the state directory taken fails with
    `locked` and makes no other call.

    Catches: a step that reads or writes the record without the lock.
    """
    for step in _steps():
        var fake = FakeSystemd.installed()
        fake.set_busy(True)
        var done = fake.run(step, params(String(NEW), Optional[String](String(OLD))))
        assert_failed(done, Reason.LOCKED)
        assert_equal(len(fake.log()), 1, step.name())
        assert_equal(fake.log()[0], "state.lock")


def test_a_corrupt_record_fails_every_step_with_state_invalid() raises:
    """A record that is not JSON of the hook's schema fails `prepare` and
    `rollback` with `state_invalid` and the record's own words, and nothing is
    saved.

    Catches: a step that acts, or overwrites the record, over bytes it cannot
    read.
    """
    for step in _steps():
        var fake = FakeSystemd.installed()
        fake.set_record_bytes(Optional[List[UInt8]](_bytes_of("{ not json")))
        var done = fake.run(step, params(String(NEW), Optional[String](String(OLD))))
        assert_failed(done, Reason.STATE_INVALID)
        assert_true(detail(done).startswith("the record is not readable: "), detail(done))
        for line in fake.log():
            assert_false(line == "state.save", step.name())


def test_a_record_out_of_rule_is_state_invalid_and_one_that_cannot_be_read_is_state_io() raises:
    """A record that breaks its own rules (`verified` without `swapped`) fails
    `prepare` and `rollback` with `state_invalid` and the rule it breaks; a
    record that cannot be read from the state directory fails them with
    `state_io`.

    Catches: a step that acts on a record that holds to no rule, or reports a
    failed read of the state directory as a bad record.
    """
    for step in _steps():
        var fake = FakeSystemd.installed()
        fake.set_record(Record.idle(Optional[Instance](Instance.A)).with_marker(Marker.VERIFIED))
        var done = fake.run(step, params(String(NEW), Optional[String](String(OLD))))
        assert_failed(done, Reason.STATE_INVALID)
        assert_equal(detail(done), "verified is set but swapped is not")

        var unreadable = FakeSystemd.installed()
        unreadable.fail_on(Optional[String]("state.load"))
        assert_failed(unreadable.run(step, params(String(NEW), Optional[String](String(OLD)))), Reason.STATE_IO)


def test_a_rollback_of_an_update_that_names_no_instance_to_start_is_state_invalid() raises:
    """A `rollback` over the record of an update in flight that names no
    instance to start fails with `state_invalid` and says so.

    Catches: a rollback that starts an instance the record does not name.
    """
    var fake = FakeSystemd.installed()
    var record = Record.idle(Optional[Instance](Instance.A))
    record.updating = True
    record.from_release = Optional[String](String(OLD))
    record.to = Optional[String](String(NEW))
    record.version = Optional[String](version_of(String(NEW)))
    record.mode = Optional[Mode](Mode.HANDOVER)
    fake.set_record(record)
    var done = fake.run(Step.ROLLBACK, params(String(NEW), Optional[String](String(OLD))))
    assert_failed(done, Reason.STATE_INVALID)
    assert_equal(detail(done), "the record of the update in flight names no instance to start")
    assert_equal(len(fake.actions()), 0)


def test_a_rollback_with_no_record_has_nothing_to_roll_back() raises:
    """A `rollback` on a host with no record succeeds, says no update is
    recorded and touches no unit or marker.

    Catches: a rollback that fails, or starts an instance, on a host that
    never had an update.
    """
    var fake = FakeSystemd.empty()
    var done = fake.run(Step.ROLLBACK, params(String(NEW), Optional[String](String(OLD))))
    assert_ok(done)
    assert_equal(detail(done), "nothing to roll back: no update is recorded")
    assert_equal(len(fake.actions()), 0)


def test_a_save_that_fails_after_it_reached_the_disk_is_still_a_failure() raises:
    """A `prepare` whose save of the record fails after its effect fails with
    `state_io` and says the failure came after the effect; the record is on
    disk all the same, and the step run again succeeds.

    Catches: a step that takes a save that raised for one that did not
    happen, or the other way round.
    """
    var fake = FakeSystemd.installed()
    var p = params(String(NEW), Optional[String](String(OLD)))
    fake.late_on(Optional[String]("state.save"))
    var done = fake.run(Step.PREPARE, p)
    assert_failed(done, Reason.STATE_IO)
    assert_true("injected failure after its effect" in detail(done), detail(done))
    assert_true(fake.record().updating)
    fake.late_on(Optional[String]())
    assert_ok(fake.run(Step.PREPARE, p))


def test_a_step_this_release_does_not_have_is_refused_before_the_lock() raises:
    """`cutover`, `verify`, `cleanup`, `uninstall` and `restore` of the systemd
    arm fail with `bad_args`, the detail naming the step and that only
    `prepare` and `rollback` are in this release, by exact equality; the lock
    is not taken, the record is not read and nothing is started or stopped.
    Catches: a step this release has no code for that is answered as a success,
    or that takes the lock and changes the host before it is refused."""
    for step in Step.all():
        if step == Step.PREPARE or step == Step.ROLLBACK:
            continue
        var fake = FakeSystemd.installed()
        var record = fake.record()
        var done = fake.run(step, params(NEW, OLD))
        assert_failed(done, Reason.BAD_ARGS)
        assert_equal(
            detail(done),
            String(
                "update-hook ",
                step.name(),
                " of the systemd arm is not in this release of the Mojo tierstore: only prepare and rollback are",
            ),
        )
        assert_equal(len(fake.log()), 0)
        assert_true(fake.record() == record)


def main() raises:
    test_every_step_fails_with_locked_when_another_step_holds_the_lock()
    test_a_corrupt_record_fails_every_step_with_state_invalid()
    test_a_record_out_of_rule_is_state_invalid_and_one_that_cannot_be_read_is_state_io()
    test_a_rollback_of_an_update_that_names_no_instance_to_start_is_state_invalid()
    test_a_rollback_with_no_record_has_nothing_to_roll_back()
    test_a_save_that_fails_after_it_reached_the_disk_is_still_a_failure()
    test_a_step_this_release_does_not_have_is_refused_before_the_lock()
