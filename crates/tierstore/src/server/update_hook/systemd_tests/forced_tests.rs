//! A record that a force left. hostkeeper's force puts a release in place and restarts the units
//! with no step of the hook: the update to `NEW` is in flight past its cutover, and `current` now
//! names `NEWER`, a third release, which `tierstore@b` runs. The next update's `prepare` and
//! `rollback` adopt what runs, instead of refusing the record (`out_of_order`, `bad_params`),
//! which halted the service.

use crate::server::update_hook::{Instance, Reason, Record, Step, UnitState};

use super::fake::{
    NEW, NEWER, NEWEST, OLD, SystemdFake, assert_failed, assert_ok, detail, params, version_of,
};

use Step::{Cleanup, Cutover, Prepare, Rollback, Verify};

/// The host after the update to `NEW` swapped (`tierstore@b` serves it, `a` ended), and a force of
/// `NEWER` moved `current` and restarted `b`, which runs `NEWER` now. The record still has the
/// update to `NEW` in flight, past its cutover.
fn forced_over_an_update() -> SystemdFake {
    let fake = SystemdFake::installed();
    fake.drive(&params(NEW, Some(OLD)), &[Prepare, Cutover]);
    fake.set_current(Some(NEWER));
    fake.restart(Instance::B);
    let record = fake.record();
    assert_eq!((record.updating, record.committed()), (true, false));
    assert_eq!(fake.serving_version(), Some(version_of(NEWER)));
    fake
}

/// The note that leads the detail of a step that adopted the record.
fn note() -> String {
    format!(
        "the record of the update to {NEW} {} was left by a force: the host runs {} on \
         tierstore@b; adopted",
        version_of(NEW),
        version_of(NEWER)
    )
}

/// Asserts that the next update's `prepare`, which finds the update to `NEW` past its cutover
/// and `current` on `NEWER`, adopts the instance that runs (`b`, which answers `NEWER`), saves the
/// record at rest with `b` serving, and prepares its own update from there, which then goes
/// through to its commit. Catches the `out_of_order` refusal of a record no updater will finish,
/// after which hostkeeper runs the `rollback` that refuses with `bad_params` and the service
/// halts.
#[test]
fn prepare_adopts_the_record_a_force_left_and_prepares_its_update() {
    let fake = forced_over_an_update();
    let next = params(NEWEST, Some(NEWER));
    let actions = fake.actions().len();
    let done = fake.run(Prepare, &next);
    assert_ok(&done);
    assert_eq!(
        detail(&done),
        format!(
            "{}; prepared {}: handover, serving tierstore@b, next tierstore@a",
            note(),
            version_of(NEWEST)
        )
    );
    let record = fake.record();
    assert_eq!((record.updating, record.markers.len()), (true, 0));
    assert_eq!(record.from.as_deref(), Some(std::path::Path::new(NEWER)));
    assert_eq!(record.to.as_deref(), Some(std::path::Path::new(NEWEST)));
    assert_eq!(
        (record.live, record.next),
        (Some(Instance::B), Some(Instance::A))
    );
    // Nothing was started, stopped or marked to adopt.
    assert_eq!(fake.actions().len(), actions);
    fake.drive(&next, &[Cutover, Verify, Cleanup]);
    assert_eq!(fake.serving(), Some(Instance::A));
    assert_eq!(fake.record().live, Some(Instance::A));
}

/// Asserts that the next update's `rollback` (which hostkeeper runs after a `prepare` that
/// failed) finds nothing to roll back in the record a force left: it adopts the instance that
/// runs, saves the record at rest, and touches no unit. Catches the `bad_params` refusal that
/// halts the service.
#[test]
fn rollback_finds_nothing_to_roll_back_in_the_record_a_force_left() {
    let fake = forced_over_an_update();
    let actions = fake.actions().len();
    let done = fake.run(Rollback, &params(NEWEST, Some(NEWER)));
    assert_ok(&done);
    assert_eq!(
        detail(&done),
        format!("{}; nothing to roll back: no update is in flight", note())
    );
    assert_eq!(fake.record(), Record::idle(Some(Instance::B)));
    assert_eq!(fake.actions().len(), actions);
    assert_eq!(fake.serving_version(), Some(version_of(NEWER)));
    // A run again finds nothing in flight.
    let again = fake.run(Rollback, &params(NEWEST, Some(NEWER)));
    assert_eq!(
        detail(&again),
        "nothing to roll back: no update is in flight"
    );
}

/// Asserts that a `prepare` that fails after it adopted the record says both, and leaves the
/// record at rest with the instance that serves, which the `rollback` that follows finds.
#[test]
fn a_prepare_that_fails_after_the_adoption_leaves_the_record_at_rest() {
    let fake = forced_over_an_update();
    fake.set_refusal(NEWEST, "unknown key");
    let next = params(NEWEST, Some(NEWER));
    let done = fake.run(Prepare, &next);
    assert_failed(&done, Reason::ConfigRefused);
    assert!(
        detail(&done).starts_with(&format!("{}; the staged release ", note())),
        "{done:?}"
    );
    assert_eq!(fake.record(), Record::idle(Some(Instance::B)));
    let back = fake.run(Rollback, &next);
    assert_ok(&back);
    assert_eq!(
        detail(&back),
        "nothing to roll back: no update is in flight"
    );
}

/// Asserts that the record is refused as before when what runs is not seen to be the release
/// `current` names: both instances run, none runs, or the one that runs answers another version.
/// Each leaves the record and the units as they were, `prepare` refusing with `out_of_order` and
/// `rollback` with `bad_params`. Catches an adoption of a host that is not what the params say.
#[test]
fn a_record_a_force_left_is_kept_when_what_runs_is_not_what_current_names() {
    let both = |fake: &SystemdFake| {
        fake.set_unit(Instance::A, UnitState::Active, Some(NEWER), false);
    };
    let none = |fake: &SystemdFake| {
        fake.set_unit(Instance::B, UnitState::Inactive, None, false);
    };
    let other_version = |fake: &SystemdFake| fake.lie(NEWER, "9.9.9+abcdef012345");
    let cases: [&dyn Fn(&SystemdFake); 3] = [&both, &none, &other_version];
    for (n, bend) in cases.into_iter().enumerate() {
        let fake = forced_over_an_update();
        bend(&fake);
        let before = fake.snapshot();
        let actions = fake.actions().len();
        let next = params(NEWEST, Some(NEWER));
        assert_failed(&fake.run(Prepare, &next), Reason::OutOfOrder);
        assert_failed(&fake.run(Rollback, &next), Reason::BadParams);
        assert_eq!(fake.snapshot().record, before.record, "case {n}");
        assert_eq!(fake.actions().len(), actions, "case {n}");
    }
}

/// Asserts that each failing port of the adoption is reported with the reason of its kind and
/// leaves the record as it was: the look at the units, and the save of the record at rest.
#[test]
fn the_adoption_reports_the_port_that_fails() {
    for (prefix, reason) in [
        ("units.state", Reason::UnitFailed),
        ("state.save", Reason::StateIo),
    ] {
        let fake = forced_over_an_update();
        let record = fake.record();
        fake.fail_on(Some(prefix));
        assert_failed(&fake.run(Prepare, &params(NEWEST, Some(NEWER))), reason);
        assert_eq!(fake.record(), record);
    }
}
