# =============================================================================
# test_after_force.mojo: a record of another update, in flight and not
# committed, that a force ended: with `updater.after_force` in the params a
# `prepare` and a `rollback` set that record at rest on the instance that
# serves, with no rollback of it; without the key it is kept and refused (the
# Rust release's
# crates/tierstore/src/server/update_hook/systemd_tests/after_force_tests.rs;
# the boot step a force runs is the `restore` of the hook, which is not in this
# release, so its cases are not ported).
# =============================================================================

from std.collections import Optional
from std.testing import assert_equal, assert_false, assert_true

from tierstore_hook.args import Step
from tierstore_hook.params import Params
from tierstore_hook.ports import (
    CACHE_HANDOFF_CAPABILITY,
    HANDOFF_CAPABILITY,
    HANDOFF_STATE_DIR_CAPABILITY,
    Instance,
    UnitState,
)
from tierstore_hook.record import Marker, Record
from tierstore_hook.report import Reason, debug_option
from tierstore_hook.testing import (
    CONFIG,
    NEW,
    NEWER,
    OLD,
    FakeSystemd,
    assert_failed,
    assert_ok,
    detail,
    params,
    params_with,
    version_of,
)

comptime FORCED = "/var/lib/hostkeeper/packages/tierstore/0.4.7"
"""The release a force put the host on, between the update on record (to
`NEW`) and the next order (to `NEWER`)."""

comptime AFTER_FORCE = "\"updater.after_force\" = true\n"
"""The line of the params file that says a force ran since the hook last ran a
step to its exit."""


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


def _next_order(after_force: Bool) raises -> Params:
    """The params of the next order, to `NEWER` from `FORCED` (the release
    `current` names), with `updater.after_force` set or not."""
    var key = AFTER_FORCE if after_force else String()
    return params_with(
        NEWER,
        Optional[String](FORCED),
        "config_file = \"" + CONFIG + "\"\n" + key,
    )


def _set_aside(live: String) -> String:
    """What a step says first when it set aside the update to `NEW`, with
    `live` the instance the record at rest names."""
    return (
        "a force ended the update to "
        + NEW
        + " "
        + version_of(NEW)
        + " from "
        + OLD
        + " (updater.after_force): its record is set at rest and its rollback"
        " is not run, "
        + live
        + " live"
    )


def _handoff_words() -> List[String]:
    """The capabilities the forced release has: the socket hand-over, the
    cache hand-over and the state directory."""
    var words = List[String]()
    words.append(HANDOFF_CAPABILITY)
    words.append(CACHE_HANDOFF_CAPABILITY)
    words.append(HANDOFF_STATE_DIR_CAPABILITY)
    return words^


def _short_handoff_words() -> List[String]:
    """The capabilities of a forced release without the cache hand-over."""
    var words = List[String]()
    words.append(HANDOFF_CAPABILITY)
    words.append(HANDOFF_STATE_DIR_CAPABILITY)
    return words^


def _left_by_a_force() raises -> FakeSystemd:
    """The host after the update to `NEW` swapped (`b` serves it, `a` drained
    away) and a force moved it to `FORCED` with no step of the hook: the force
    started `b` again on the binary of `FORCED`. The record still has the
    update to `NEW` in flight, from `OLD`."""
    var fake = FakeSystemd.installed()
    fake.drive(params(NEW, Optional[String](OLD)), [Step.PREPARE, Step.CUTOVER])
    fake.set_capabilities(FORCED, _handoff_words())
    fake.set_unit(Instance.A, UnitState.INACTIVE, Optional[String]())
    fake.set_unit(Instance.B, UnitState.ACTIVE, Optional[String](FORCED), True)
    fake.set_installed(Optional[String](FORCED))
    var stale = fake.record()
    assert_true(stale.updating)
    assert_true(stale.has(Marker.SWAPPED))
    assert_false(stale.committed())
    assert_equal(stale.from_release.value(), OLD)
    return fake^


def _acts_since(mut fake: FakeSystemd, before: Int) -> List[String]:
    """The lines of the log that start or stop an instance, or put a binary in
    place, since `before`."""
    var out = List[String]()
    var log = fake.log()
    for i in range(before, len(log)):
        var line = log[i]
        if (
            line.startswith("units.start")
            or line.startswith("units.stop")
            or line.startswith("host.install_binary")
        ):
            out.append(line)
    return out^


def test_prepare_and_rollback_after_a_force_set_another_updates_record_at_rest_and_succeed() raises:
    """A `rollback` and a `prepare` with `updater.after_force` true, over the
    record of the update to `NEW` (in flight, past its cutover, not committed)
    whose `from` is not the params' previous release, set that record at rest
    on `b`, the instance that serves: the `rollback` starts, stops and copies
    nothing and reads nothing of `NEW`; the `prepare` prepares the update to
    `NEWER` from `b`, which then goes through to its verify.
    Catches: the `bad_params` halt of every update after a force: the record
    of the update the force moved the host away from was refused by every
    later order."""
    var fake = _left_by_a_force()
    var before = len(fake.log())
    var done = fake.run(Step.ROLLBACK, _next_order(True))
    assert_ok(done)
    assert_equal(
        detail(done),
        _set_aside("tierstore@b")
        + "; nothing to roll back: no update is in flight",
    )
    assert_equal(fake.record(), Record.idle(Instance.B))
    assert_equal(_letters(fake.markers()), "b")
    assert_equal(_letters(fake.running()), "b")
    assert_equal(len(_acts_since(fake, before)), 0)
    assert_false(_mentions(fake.log(), before, NEW))

    var second = _left_by_a_force()
    var next = _next_order(True)
    var prepared = second.run(Step.PREPARE, next)
    assert_ok(prepared)
    assert_equal(
        detail(prepared),
        _set_aside("tierstore@b")
        + "; prepared "
        + version_of(NEWER)
        + ": handover, serving tierstore@b, next tierstore@a",
    )
    var record = second.record()
    assert_true(record.updating)
    assert_equal(record.from_release.value(), FORCED)
    assert_equal(record.to.value(), NEWER)
    assert_equal(record.live.value().letter(), "b")
    assert_equal(record.next.value().letter(), "a")
    # hostkeeper hands the key to the next update only until a step of it has
    # exited.
    second.drive(_next_order(False), [Step.CUTOVER, Step.VERIFY])
    assert_equal(second.serving().value().letter(), "a")
    assert_true(second.record().has(Marker.VERIFIED))
    assert_equal(second.record().to.value(), NEWER)


def test_prepare_and_rollback_without_the_key_still_refuse_another_updates_record() raises:
    """The same two steps with `updater.after_force` false keep the record of
    the update to `NEW` and refuse: the `prepare` is `out_of_order`, the
    `rollback` hostkeeper then runs is `bad_params` saying why the record is
    kept; the host and the record are as they were.
    Catches: a set-aside without the key, which would drop the record of an
    update whose updater is alive."""
    var fake = _left_by_a_force()
    var record = fake.record()
    var running = _letters(fake.running())
    var markers = _letters(fake.markers())
    var actions = len(fake.actions())
    assert_failed(fake.run(Step.PREPARE, _next_order(False)), Reason.OUT_OF_ORDER)
    var refused = fake.run(Step.ROLLBACK, _next_order(False))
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
        + ": the update to "
        + version_of(NEW)
        + " returns the host to "
        + OLD
        + ", and the params name "
        + FORCED
        + " as the release the host runs: it is rolled back only by params"
        " that name the release it started from",
    )
    assert_equal(fake.record(), record)
    assert_equal(_letters(fake.running()), running)
    assert_equal(_letters(fake.markers()), markers)
    assert_equal(len(fake.actions()), actions)


def test_an_update_that_never_swapped_is_set_aside_on_the_instance_that_served() raises:
    """When the update on record never swapped (its `prepare` ran, its
    `cutover` did not), a `prepare` with the key names live the instance that
    runs (`a`, which a force started again on `FORCED`) and prepares from it.
    Catches: a set-aside that names an instance that serves nothing."""
    var fake = FakeSystemd.installed()
    fake.drive(params(NEW, Optional[String](OLD)), [Step.PREPARE])
    fake.set_capabilities(FORCED, _short_handoff_words())
    fake.set_installed(Optional[String](FORCED))
    fake.set_unit(Instance.A, UnitState.ACTIVE, Optional[String](FORCED), True)
    var done = fake.run(Step.PREPARE, _next_order(True))
    assert_ok(done)
    assert_true(
        detail(done).startswith(
            _set_aside("tierstore@a") + "; prepared " + version_of(NEWER) + ": "
        ),
        String(done),
    )
    assert_equal(fake.record().live.value().letter(), "a")
    assert_equal(fake.record().next.value().letter(), "b")


def test_a_set_aside_while_both_instances_run_names_the_one_the_boot_step_starts() raises:
    """When both instances run (a force started both, each with its marker),
    the set-aside names the one the boot step would start (`b`, as the update
    swapped) and removes the other's marker, stopping nothing.
    Catches: a set-aside that stops an instance a force started, or leaves
    both markers for the next boot."""
    var fake = _left_by_a_force()
    fake.set_unit(Instance.A, UnitState.ACTIVE, Optional[String](FORCED))
    fake.set_marker(Instance.A, True)
    var before = len(fake.log())
    var done = fake.run(Step.ROLLBACK, _next_order(True))
    assert_ok(done)
    assert_true(detail(done).startswith(_set_aside("tierstore@b")), String(done))
    assert_equal(_letters(fake.markers()), "b")
    assert_equal(_letters(fake.running()), "a,b")
    assert_equal(len(_acts_since(fake, before)), 0)


def test_a_set_aside_with_both_instances_running_before_the_swap_names_the_live_one_on_record() raises:
    """When the update on record never swapped and both instances run, the
    set-aside names the instance the record has as live (`a`), not the one the
    update was to start, and stops nothing.
    Catches: a set-aside that names `b`, which serves nothing yet."""
    var fake = FakeSystemd.installed()
    fake.drive(params(NEW, Optional[String](OLD)), [Step.PREPARE])
    fake.set_unit(Instance.B, UnitState.ACTIVE, Optional[String](FORCED))
    fake.set_unit(Instance.A, UnitState.ACTIVE, Optional[String](FORCED))
    var before = len(fake.log())
    var done = fake.run(Step.ROLLBACK, _next_order(True))
    assert_ok(done)
    assert_true(detail(done).startswith(_set_aside("tierstore@a")), String(done))
    assert_equal(fake.record(), Record.idle(Instance.A))
    assert_equal(_letters(fake.running()), "a,b")
    assert_equal(len(_acts_since(fake, before)), 0)


def test_a_step_with_the_key_keeps_a_first_install_a_commit_and_its_own_update() raises:
    """With the key, a first install of another update (its rollback stops
    the only instance, which only its own params may do) is refused by
    `prepare` and `rollback`; a committed record is finished by `prepare`, not
    set aside; the update the params name is rolled back by its own
    `rollback`; and a record of an update that moved the fs process is kept
    and refused (`bad_params`).
    Catches: a key that widens the set-aside past an update a force ended."""
    var first_fake = FakeSystemd.empty()
    first_fake.drive(params(NEW, Optional[String]()), [Step.PREPARE, Step.CUTOVER])
    var kept = first_fake.record()
    var first = params_with(
        NEWER,
        Optional[String](),
        "config_file = \"" + CONFIG + "\"\n" + AFTER_FORCE,
    )
    assert_failed(first_fake.run(Step.PREPARE, first), Reason.OUT_OF_ORDER)
    assert_failed(first_fake.run(Step.ROLLBACK, first), Reason.BAD_PARAMS)
    assert_equal(first_fake.record(), kept)

    var committed = FakeSystemd.installed()
    committed.drive(
        params(NEW, Optional[String](OLD)),
        [Step.PREPARE, Step.CUTOVER, Step.VERIFY],
    )
    committed.set_record(committed.record().with_marker(Marker.STOPPING))
    committed.set_capabilities(FORCED, _short_handoff_words())
    var done = committed.run(Step.PREPARE, _next_order(True))
    assert_ok(done)
    assert_true(
        detail(done).startswith(
            "finished the committed update to " + version_of(NEW)
        ),
        String(done),
    )

    var own_fake = FakeSystemd.installed()
    var own = params_with(
        NEW,
        Optional[String](OLD),
        "config_file = \"" + CONFIG + "\"\n" + AFTER_FORCE,
    )
    own_fake.drive(own, [Step.PREPARE, Step.CUTOVER])
    own_fake.set_unit(Instance.A, UnitState.INACTIVE, Optional[String]())
    own_fake.set_unit(Instance.B, UnitState.FAILED, Optional[String]())
    var rolled = own_fake.run(Step.ROLLBACK, own)
    assert_ok(rolled)
    assert_equal(
        detail(rolled), "rolled back: tierstore@a serves " + version_of(OLD)
    )

    var moved_fake = _left_by_a_force()
    var moved = moved_fake.record().copy()
    moved.fs_live = Optional[Instance](Instance.A)
    moved.fs_next = Optional[Instance](Instance.B)
    moved_fake.set_record(moved)
    assert_failed(moved_fake.run(Step.ROLLBACK, _next_order(True)), Reason.BAD_PARAMS)
    assert_equal(moved_fake.record(), moved)


def test_a_set_aside_whose_save_fails_keeps_the_record() raises:
    """A set-aside whose save fails leaves the record as it was and fails the
    step, and the run again sets it aside.
    Catches: a step that reports a set-aside it did not store."""
    var fake = _left_by_a_force()
    var stale = fake.record()
    fake.fail_on(Optional[String]("state.save"))
    var done = fake.run(Step.ROLLBACK, _next_order(True))
    assert_failed(done, Reason.STATE_IO)
    assert_equal(fake.record(), stale)
    fake.fail_on(Optional[String]())
    assert_ok(fake.run(Step.ROLLBACK, _next_order(True)))
    assert_equal(fake.record(), Record.idle(Instance.B))


def test_a_prepare_that_fails_after_the_set_aside_leaves_the_record_at_rest() raises:
    """When the next order's own `prepare` fails after the set-aside (the
    node's file is gone), the detail says both, the record stays at rest, and
    the `rollback` that follows has nothing to roll back.
    Catches: a failure that hides the set-aside it follows, or one that puts
    the update a force ended back in flight."""
    var fake = _left_by_a_force()
    fake.set_config(Optional[String]())
    var done = fake.run(Step.PREPARE, _next_order(True))
    assert_failed(done, Reason.CONFIG_MISSING)
    assert_equal(
        detail(done),
        _set_aside("tierstore@b")
        + "; there is no configuration file at "
        + CONFIG,
    )
    assert_equal(fake.record(), Record.idle(Instance.B))
    var back = fake.run(Step.ROLLBACK, _next_order(True))
    assert_ok(back)
    assert_equal(detail(back), "nothing to roll back: no update is in flight")


def main() raises:
    test_prepare_and_rollback_after_a_force_set_another_updates_record_at_rest_and_succeed()
    test_prepare_and_rollback_without_the_key_still_refuse_another_updates_record()
    test_an_update_that_never_swapped_is_set_aside_on_the_instance_that_served()
    test_a_set_aside_while_both_instances_run_names_the_one_the_boot_step_starts()
    test_a_set_aside_with_both_instances_running_before_the_swap_names_the_live_one_on_record()
    test_a_step_with_the_key_keeps_a_first_install_a_commit_and_its_own_update()
    test_a_set_aside_whose_save_fails_keeps_the_record()
    test_a_prepare_that_fails_after_the_set_aside_leaves_the_record_at_rest()
