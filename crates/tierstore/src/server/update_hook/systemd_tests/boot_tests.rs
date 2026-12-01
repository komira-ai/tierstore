//! `restore`, the boot step, and `uninstall`; and the unit file the boot rests on: both instances
//! start by themselves, and `restore` never stops the one that serves.

use crate::server::update_hook::{
    Instance, Marker, Reason, Record, SERVICE_BINARY, Step, UnitState,
};

use super::fake::{
    NEW, OLD, SystemdFake, assert_failed, assert_ok, detail, params, unit_conditions, unit_pre,
};

use Step::{Cutover, Prepare, Restore, Uninstall, Verify};

/// Asserts that after a reboot of a host whose update finished, both instances start by
/// themselves and exactly one serves (the later one took the sockets of the earlier), and that
/// `restore` then starts the unit the record names, which runs already, and leaves the other no
/// marker.
#[test]
fn restore_after_a_reboot_starts_exactly_one_unit() {
    let fake = SystemdFake::installed();
    let p = params(NEW, Some(OLD));
    fake.complete(&p);
    fake.reboot();
    assert_eq!(fake.serving(), Some(Instance::B));

    let before = fake.actions().len();
    let done = fake.run(Restore, &p);
    assert_ok(&done);
    assert_eq!(detail(&done), "tierstore@b started");
    assert_eq!(
        fake.actions()[before..],
        ["markers.clear a", "markers.set b", "units.start b"]
    );
    assert_eq!(fake.running(), [Instance::B]);
    assert_eq!(fake.markers(), [Instance::B]);
}

/// Asserts that `restore` with no record, or with a record that names no serving instance (a
/// host after `uninstall`), starts nothing.
#[test]
fn restore_with_nothing_recorded_starts_nothing() {
    let p = params(NEW, None);
    let fake = SystemdFake::empty();
    assert_ok(&fake.run(Restore, &p));
    assert!(fake.actions().is_empty());

    let fake = SystemdFake::installed();
    assert_ok(&fake.run(Uninstall, &p));
    let done = fake.run(Restore, &p);
    assert_ok(&done);
    assert!(detail(&done).contains("nothing recorded"), "{done:?}");
    assert!(fake.running().is_empty());
}

/// Asserts that `restore` adopts the instance that serves when the record names the other one,
/// which does not run: nothing is stopped, the record is saved naming the instance that runs
/// (`live` is its letter), the markers follow, and the start of the running unit is the one call
/// that touches it. Catches a boot step that stops the serving instance to start the one the
/// record names, which is a gap in serving and, with a mount, a dropped mount.
#[test]
fn restore_adopts_an_instance_that_serves_and_the_record_does_not_name() {
    let fake = SystemdFake::installed();
    fake.set_unit(Instance::A, UnitState::Inactive, None, false);
    fake.set_unit(Instance::B, UnitState::Active, Some(OLD), true);
    let done = fake.run(Restore, &params(NEW, None));
    assert_ok(&done);
    assert_eq!(
        detail(&done),
        "tierstore@b serves and is kept: the record named tierstore@a, and now names tierstore@b"
    );
    assert_eq!(
        fake.actions(),
        ["markers.clear a", "markers.set b", "units.start b"]
    );
    assert_eq!(fake.record(), Record::idle(Some(Instance::B)));
    assert_eq!(fake.running(), [Instance::B]);
    assert_eq!(fake.markers(), [Instance::B]);
}

/// Asserts that a reboot with no hook step starts both units, one serves, and `restore` then
/// stops nothing and saves a record that names the one that serves. The record names `a`, which
/// started first and handed its sockets to `b`. Catches a boot that needs a marker to start an
/// instance, and a boot step that stops the instance that serves.
#[test]
fn a_reboot_with_no_hook_starts_both_units_and_restore_adopts_the_one_that_serves() {
    let fake = SystemdFake::installed();
    fake.reboot();
    assert_eq!(fake.serving(), Some(Instance::B));
    assert_eq!(fake.record(), Record::idle(Some(Instance::A)));

    let done = fake.run(Restore, &params(NEW, None));
    assert_ok(&done);
    assert!(
        !fake
            .actions()
            .iter()
            .any(|line| line.starts_with("units.stop")),
        "{:?}",
        fake.actions()
    );
    assert_eq!(fake.record(), Record::idle(Some(Instance::B)));
    assert_eq!(fake.running(), [Instance::B]);
    assert_eq!(fake.serving(), Some(Instance::B));
    assert_eq!(fake.markers(), [Instance::B]);
}

/// Asserts that a record whose update is prepared and not begun (no marker) is left as it is when
/// a reboot left the other instance serving: the record, the markers and the units are not
/// changed, and nothing is stopped. A `cutover` that ended before it saved `swapped` leaves the
/// same record with `next` running the staged release, which no step can tell apart from this one,
/// and exchanging the letters there would send the update's `rollback` to that instance. Catches a
/// boot step that exchanges the letters of any update in flight.
#[test]
fn restore_leaves_an_update_that_is_only_prepared_to_its_own_steps() {
    let p = params(NEW, Some(OLD));
    let fake = SystemdFake::installed();
    fake.drive(&p, &[Step::Prepare]);
    fake.reboot();
    assert_eq!(fake.serving(), Some(Instance::B));
    let (record, markers) = (fake.record(), fake.markers());
    let actions = fake.actions().len();
    let done = fake.run(Step::Restore, &p);
    assert_ok(&done);
    assert_eq!(
        detail(&done),
        "tierstore@b runs and tierstore@a does not: the update on record is not finished, and \
         its own steps decide which instance serves; nothing is changed"
    );
    // The old instance `a` ends its drain on its own while the step runs; what the step decides is
    // the record, the markers, and that it only reads: it neither starts, stops nor saves anything.
    assert_eq!((fake.record(), fake.markers()), (record, markers));
    let acted: Vec<_> = fake.actions()[actions..]
        .iter()
        .filter(|line| {
            !["units.state", "state.lock", "state.load"]
                .iter()
                .any(|read| line.starts_with(read))
        })
        .cloned()
        .collect();
    assert_eq!(acted, Vec::<String>::new());
    assert_eq!(fake.serving(), Some(Instance::B));
}

/// Asserts that an instance that only drains (deactivating) is not adopted: with no update in
/// flight, the record names `b`, which does not run, and `a` deactivates, `restore` starts `b` and
/// keeps the record, stopping nothing. Catches a boot step that names the old instance of a
/// finished hand-over as the one that serves, which then ends by itself and leaves nothing serving.
#[test]
fn restore_starts_the_named_instance_beside_one_that_only_drains() {
    let fake = SystemdFake::installed();
    fake.set_record(&Record::idle(Some(Instance::B)));
    fake.set_unit(Instance::A, UnitState::Deactivating, Some(OLD), false);
    fake.set_unit(Instance::B, UnitState::Failed, None, false);
    let done = fake.run(Restore, &params(NEW, None));
    assert_ok(&done);
    assert_eq!(detail(&done), "tierstore@b started");
    assert_eq!(fake.record(), Record::idle(Some(Instance::B)));
    assert_eq!(fake.markers(), [Instance::B]);
    assert!(
        fake.actions().iter().any(|line| line == "units.start b"),
        "{:?}",
        fake.actions()
    );
    assert!(
        !fake
            .actions()
            .iter()
            .any(|line| line.starts_with("units.stop")),
        "{:?}",
        fake.actions()
    );
}

/// Asserts that a record of an update that `cutover` has begun and `cleanup` has not committed
/// is left as it is, with the markers and the units, when the instance it names does not run and
/// the other one does: the update's own steps decide, and `rollback` still starts the instance
/// the record names as `live`. Catches a boot step that exchanges the letters of an update in
/// flight, which would send its `rollback` to the instance that runs the staged release.
#[test]
fn restore_leaves_an_update_in_its_cutover_to_its_own_steps() {
    let p = params(NEW, Some(OLD));
    let fake = SystemdFake::installed();
    fake.drive(&p, &[Prepare, Cutover]);
    fake.set_unit(Instance::A, UnitState::Active, Some(OLD), true);
    fake.set_unit(Instance::B, UnitState::Failed, None, false);
    let before = fake.snapshot();
    let actions = fake.actions().len();
    let done = fake.run(Restore, &p);
    assert_ok(&done);
    assert_eq!(
        detail(&done),
        "tierstore@a runs and tierstore@b does not: the update on record is not finished, and \
         its own steps decide which instance serves; nothing is changed"
    );
    assert_eq!(fake.snapshot(), before);
    assert_eq!(fake.actions().len(), actions);
}

/// Asserts that a committed update that is still in flight is finished by `restore` even when
/// the instance it names, `next`, does not run and the old instance does: the old instance is not
/// stopped, `next` is started (it takes the sockets of the old one) and the record is finished.
#[test]
fn restore_finishes_a_committed_update_whose_new_instance_does_not_run() {
    let p = params(NEW, Some(OLD));
    let fake = SystemdFake::installed();
    fake.drive(&p, &[Prepare, Cutover, Verify]);
    fake.set_record(&fake.record().with(Marker::Stopping));
    fake.set_unit(Instance::A, UnitState::Active, Some(OLD), true);
    fake.set_unit(Instance::B, UnitState::Failed, None, false);
    let before = fake.actions().len();
    let done = fake.run(Restore, &p);
    assert_ok(&done);
    assert!(
        detail(&done).contains("the committed update is finished"),
        "{done:?}"
    );
    assert!(
        !fake.actions()[before..]
            .iter()
            .any(|line| line.starts_with("units.stop"))
    );
    assert!(fake.actions()[before..].contains(&"units.start b".to_owned()));
    let record = fake.record();
    assert_eq!((record.updating, record.live), (false, Some(Instance::B)));
    assert_eq!(fake.serving(), Some(Instance::B));
}

/// Asserts that during an update the boot step follows the record: after `cutover` it keeps the
/// new instance, and after `prepare` alone the old one.
#[test]
fn restore_during_an_update_keeps_the_instance_the_record_says_serves() {
    let p = params(NEW, Some(OLD));
    let fake = SystemdFake::installed();
    fake.drive(&p, &[Prepare, Cutover]);
    fake.reboot();
    assert_ok(&fake.run(Restore, &p));
    assert_eq!(fake.running(), [Instance::B]);
    assert_eq!(fake.markers(), [Instance::B]);

    let fake = SystemdFake::installed();
    fake.drive(&p, &[Prepare]);
    assert_ok(&fake.run(Restore, &p));
    assert_eq!(fake.running(), [Instance::A]);
    assert_eq!(fake.markers(), [Instance::A]);
}

/// Asserts that each failing port of `restore` is reported with the reason of its kind.
#[test]
fn restore_reports_the_port_that_fails() {
    for (prefix, reason) in [
        ("units.state", Reason::UnitFailed),
        ("markers.clear", Reason::StateIo),
        ("markers.set", Reason::StateIo),
        ("units.start", Reason::UnitFailed),
    ] {
        let fake = SystemdFake::installed();
        fake.fail_on(Some(prefix));
        assert_failed(&fake.run(Restore, &params(NEW, None)), reason);
    }
    // The save of the record that adopts the instance that serves.
    let fake = SystemdFake::installed();
    fake.set_unit(Instance::A, UnitState::Inactive, None, false);
    fake.set_unit(Instance::B, UnitState::Active, Some(OLD), true);
    fake.fail_on(Some("state.save"));
    assert_failed(&fake.run(Restore, &params(NEW, None)), Reason::StateIo);
    assert_eq!(fake.record(), Record::idle(Some(Instance::A)));
}

/// Asserts that the unit file the package ships has no start condition, so that a unit starts
/// whether or not a marker is there, and that its `ExecStartPre=` lines are the root install of
/// the binary of the release `current` names, then the check of the node's file by the copy the
/// unit runs, in that order. Catches a template that waits for a marker the hook lays down, which
/// leaves a node with no hook step to start nothing.
#[test]
fn the_unit_file_has_no_condition_and_prepares_its_start_with_currents_binary() {
    assert_eq!(unit_conditions(), Vec::<String>::new());
    let pre = unit_pre();
    assert_eq!(pre.len(), 2, "{pre:?}");
    let install: Vec<&str> = pre[0].split_whitespace().collect();
    assert!(
        install[0].starts_with('+'),
        "the install runs as root: {pre:?}"
    );
    assert!(install[0].ends_with("/current/bin/tierstore"), "{pre:?}");
    assert_eq!(install[1..3], ["update-hook", "install-binary"]);
    let check: Vec<&str> = pre[1].split_whitespace().collect();
    assert_eq!(check[0], SERVICE_BINARY);
    assert!(check.contains(&"--check-config"), "{pre:?}");
}

/// Asserts that at boot, with both instances enabled and no marker anywhere, both start and
/// exactly one serves: the one that started later took the sockets of the earlier, which ends.
#[test]
fn at_boot_both_instances_start_and_exactly_one_serves() {
    let fake = SystemdFake::installed();
    fake.complete(&params(NEW, Some(OLD)));
    for instance in Instance::ALL {
        fake.set_marker(instance, false);
    }
    fake.reboot();
    assert_eq!(fake.serving(), Some(Instance::B));
    assert!(fake.log().iter().all(|line| !line.starts_with("skipped")));
    assert_eq!(fake.peek(Instance::A), UnitState::Deactivating);
    assert_eq!(fake.peek(Instance::B), UnitState::Active);
}

/// Asserts that `restore` makes the markers say what the record says: with the marker on the
/// instance the record does not name, the recorded one runs, and after `restore` only it has a
/// marker, and nothing is stopped. The markers decide nothing at boot, but the unit of an earlier
/// release reads them.
#[test]
fn restore_makes_the_markers_say_what_the_record_says() {
    let fake = SystemdFake::installed();
    fake.set_marker(Instance::A, false);
    fake.set_marker(Instance::B, true);
    assert_ok(&fake.run(Restore, &params(NEW, None)));
    assert_eq!(
        fake.actions(),
        ["markers.clear b", "markers.set a", "units.start a"]
    );
    assert_eq!(fake.markers(), [Instance::A]);
    assert_eq!(fake.running(), [Instance::A]);
}

/// Asserts that `uninstall` stops both instances and removes both markers and the binary the
/// units run, makes no other call than those and the record's (the data directory, the
/// configuration and the record directory are out of its reach), and leaves a record that says
/// nothing is in flight and nothing serves.
#[test]
fn uninstall_stops_both_instances_and_removes_only_the_markers_and_the_binary() {
    let fake = SystemdFake::installed();
    let p = params(NEW, Some(OLD));
    fake.drive(&p, &[Prepare, Cutover]);
    let before = fake.log().len();
    assert_ok(&fake.run(Uninstall, &p));
    assert_eq!(
        fake.actions()[fake.actions().len() - 4..],
        [
            "units.stop a",
            "units.stop b",
            "markers.clear a",
            "markers.clear b"
        ]
    );
    let calls = &fake.log()[before..];
    assert!(calls.iter().all(|line| line.starts_with("units.")
        || line.starts_with("markers.")
        || line == "host.remove_binary"
        || line.starts_with("state.")));
    assert!(calls.iter().any(|line| line == "host.remove_binary"));
    assert!(fake.running().is_empty());
    assert!(fake.markers().is_empty());
    assert_eq!(fake.record(), Record::idle(None));
}

/// Asserts that each failing port of `uninstall` is reported with the reason of its kind.
#[test]
fn uninstall_reports_the_port_that_fails() {
    for (prefix, reason) in [
        ("units.stop", Reason::UnitFailed),
        ("markers.clear", Reason::StateIo),
        ("state.save", Reason::StateIo),
    ] {
        let fake = SystemdFake::installed();
        fake.fail_on(Some(prefix));
        assert_failed(&fake.run(Uninstall, &params(NEW, None)), reason);
    }
}
