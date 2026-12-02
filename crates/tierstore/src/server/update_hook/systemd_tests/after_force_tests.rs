//! A record of another update, in flight and not committed, that a force ended: hostkeeper's force
//! runs no step of an update (no `prepare`, `cutover`, `verify`, `rollback` or `cleanup`), so the
//! record of the update it moved the host away from stays in flight, and its `from` is not the
//! release `current` names after the force. With `updater.after_force` in the params (the boot
//! step a force runs, and every step of the next update until the hook ran one to its exit) a
//! `prepare`, a `rollback` and the boot step set that record at rest on the instance that serves,
//! with no rollback of it; without the key it is kept and refused as before.
//!
//! - `prepare_and_rollback_after_a_force_set_another_updates_record_at_rest_and_succeed`: a
//!   `prepare` and a `rollback` with `updater.after_force` true, over the record of another update
//!   in flight whose `from` differs from the params' previous release, put the record at rest and
//!   succeed, and the update the `prepare` starts goes through to its commit.
//! - `prepare_and_rollback_without_the_key_still_refuse_another_updates_record`: the same two
//!   steps with `updater.after_force` false refuse as before (`prepare` `out_of_order`, then the
//!   `rollback` hostkeeper runs `bad_params`), touching nothing.
//!
//! and the boot step and the boundaries of the rule beside them.

use std::path::Path;

use crate::server::update_hook::{
    CACHE_HANDOFF_CAPABILITY, HANDOFF_CAPABILITY, HANDOFF_STATE_DIR_CAPABILITY, Instance, Marker,
    Params, Reason, Record, Step, UnitState,
};

use super::fake::{
    CONFIG, NEW, NEWER, OLD, SystemdFake, assert_failed, assert_ok, detail, params, params_with,
    version_of,
};

use Step::{Cleanup, Cutover, Prepare, Restore, Rollback, Verify};

/// The release a force put the host on, between the update on record (to `NEW`) and the next
/// order (to `NEWER`).
const FORCED: &str = "/var/lib/hostkeeper/packages/tierstore/0.4.7";

/// The line of the params file that says a force ran since the hook last ran a step to its exit.
const AFTER_FORCE: &str = "\"updater.after_force\" = true\n";

/// The params of the next order, to `NEWER` from `FORCED` (the release `current` names), with
/// `updater.after_force` set or not.
fn next_order(after_force: bool) -> Params {
    let key = if after_force { AFTER_FORCE } else { "" };
    params_with(
        NEWER,
        Some(FORCED),
        &format!("config_file = \"{CONFIG}\"\n{key}"),
    )
}

/// The params of the boot step a force runs once `current` names `FORCED`: the current release,
/// no previous one, and `updater.after_force` set or not.
fn boot_after_force(after_force: bool) -> Params {
    let key = if after_force { AFTER_FORCE } else { "" };
    params_with(FORCED, None, &format!("config_file = \"{CONFIG}\"\n{key}"))
}

/// What a step says first when it set aside the update to `NEW`, with `live` the instance the
/// record at rest names.
fn set_aside(live: &str) -> String {
    format!(
        "a force ended the update to {NEW} {} from {OLD} (updater.after_force): its record is set \
         at rest and its rollback is not run, {live} live",
        version_of(NEW)
    )
}

/// The host after the update to `NEW` swapped (`b` serves it, `a` drained away) and a force moved
/// it to `FORCED` with no step of the hook: the force stopped the units and started `b` again on
/// the binary of `FORCED`. The record still has the update to `NEW` in flight, from `OLD`.
fn left_by_a_force() -> (SystemdFake, Record) {
    let fake = SystemdFake::installed();
    fake.drive(&params(NEW, Some(OLD)), &[Prepare, Cutover]);
    fake.set_capabilities(
        FORCED,
        &[
            HANDOFF_CAPABILITY,
            CACHE_HANDOFF_CAPABILITY,
            HANDOFF_STATE_DIR_CAPABILITY,
        ],
    );
    fake.set_unit(Instance::A, UnitState::Inactive, None, false);
    fake.set_unit(Instance::B, UnitState::Active, Some(FORCED), true);
    fake.set_installed(Some(FORCED));
    let stale = fake.record();
    assert_eq!(
        (
            stale.updating,
            stale.has(Marker::Swapped),
            stale.committed(),
            stale.from.as_deref()
        ),
        (true, true, false, Some(Path::new(OLD)))
    );
    (fake, stale)
}

/// The lines of the log that start or stop an instance, or put a binary in place, since `before`.
fn acts_since(fake: &SystemdFake, before: usize) -> Vec<String> {
    fake.log()[before..]
        .iter()
        .filter(|line| {
            ["units.start", "units.stop", "host.install_binary"]
                .iter()
                .any(|act| line.starts_with(act))
        })
        .cloned()
        .collect()
}

/// Asserts that a `prepare` and a `rollback` with `updater.after_force` true, over the record of
/// the update to `NEW` (in flight, past its cutover, not committed) whose `from` (`OLD`) is not
/// the params' previous release (`FORCED`), set that record at rest on `b`, the instance that
/// serves, and succeed: the `rollback` has nothing left to roll back and starts, stops and copies
/// nothing; the `prepare` prepares the update to `NEWER` from `b`, which then goes through to its
/// commit. Catches the `bad_params` halt of every update after a force: the record of the update
/// the force moved the host away from was refused by every later order.
#[test]
fn prepare_and_rollback_after_a_force_set_another_updates_record_at_rest_and_succeed() {
    let (fake, _) = left_by_a_force();
    let before = fake.log().len();
    let done = fake.run(Rollback, &next_order(true));
    assert_ok(&done);
    assert_eq!(
        detail(&done),
        format!(
            "{}; nothing to roll back: no update is in flight",
            set_aside("tierstore@b")
        )
    );
    assert_eq!(fake.record(), Record::idle(Some(Instance::B)));
    assert_eq!(fake.markers(), [Instance::B]);
    assert_eq!(fake.running(), [Instance::B]);
    assert!(acts_since(&fake, before).is_empty());
    // Nothing of the update set aside is read.
    assert!(!fake.log()[before..].iter().any(|line| line.contains(NEW)));

    let (fake, _) = left_by_a_force();
    let next = next_order(true);
    let done = fake.run(Prepare, &next);
    assert_ok(&done);
    assert_eq!(
        detail(&done),
        format!(
            "{}; prepared {}: handover, serving tierstore@b, next tierstore@a",
            set_aside("tierstore@b"),
            version_of(NEWER)
        )
    );
    let record = fake.record();
    assert_eq!(
        (
            record.updating,
            record.from.as_deref(),
            record.to.as_deref(),
            record.live,
            record.next
        ),
        (
            true,
            Some(Path::new(FORCED)),
            Some(Path::new(NEWER)),
            Some(Instance::B),
            Some(Instance::A)
        )
    );
    // hostkeeper hands the key to the next update only until a step of it has exited.
    fake.drive(&next_order(false), &[Cutover, Verify, Cleanup]);
    assert_eq!(fake.running(), [Instance::A]);
    let end = fake.record();
    assert_eq!(
        (end.updating, end.committed(), end.live, end.to.as_deref()),
        (false, true, Some(Instance::A), Some(Path::new(NEWER)))
    );
}

/// Asserts that the same two steps with `updater.after_force` false keep the record of the update
/// to `NEW` and refuse as before: the `prepare` is `out_of_order` (an update past its cutover),
/// and the `rollback` hostkeeper then runs is `bad_params`, saying why the record is kept; the
/// host and the record are as they were. Catches a set-aside without the key, which would drop
/// the record of an update whose updater is alive.
#[test]
fn prepare_and_rollback_without_the_key_still_refuse_another_updates_record() {
    let (fake, _) = left_by_a_force();
    let before = fake.snapshot();
    let actions = fake.actions().len();
    assert_failed(&fake.run(Prepare, &next_order(false)), Reason::OutOfOrder);
    let refused = fake.run(Rollback, &next_order(false));
    assert_failed(&refused, Reason::BadParams);
    assert_eq!(
        detail(&refused),
        format!(
            "the params name {NEWER} {}, and the update on record is Some({NEW:?}) Some({:?}): \
             the update to {} returns the host to {OLD}, and the params name {FORCED} as the \
             release the host runs: it is rolled back only by params that name the release it \
             started from",
            version_of(NEWER),
            version_of(NEW),
            version_of(NEW),
        )
    );
    assert_eq!(fake.snapshot(), before);
    assert_eq!(fake.actions().len(), actions);
}

/// Asserts that the boot step a force runs (after it stopped the units and moved `current` to
/// `FORCED`, before it starts them), with `updater.after_force`, sets the record of the update to
/// `NEW` at rest on `b` (`next`, as that update swapped), starts `b` on the binary of `FORCED`,
/// and leaves `a` without its marker; the next update, with no key, then goes through. And that
/// the boot step of the daemon's start, without the key, keeps the record as before. Catches a
/// force that leaves the record for the next update to meet.
#[test]
fn the_boot_step_after_a_force_sets_the_record_at_rest_so_the_next_update_never_meets_it() {
    let (fake, stale) = left_by_a_force();
    fake.set_unit(Instance::B, UnitState::Inactive, None, false);
    fake.set_marker(Instance::A, true);
    let kept = fake.run(Restore, &boot_after_force(false));
    assert_ok(&kept);
    assert_eq!(fake.record(), stale);

    let (fake, _) = left_by_a_force();
    fake.set_unit(Instance::B, UnitState::Inactive, None, false);
    fake.set_marker(Instance::A, true);
    let before = fake.log().len();
    let done = fake.run(Restore, &boot_after_force(true));
    assert_ok(&done);
    assert_eq!(
        detail(&done),
        format!("{}; tierstore@b started", set_aside("tierstore@b"))
    );
    assert_eq!(fake.record(), Record::idle(Some(Instance::B)));
    assert_eq!(fake.markers(), [Instance::B]);
    assert_eq!(fake.running(), [Instance::B]);
    assert_eq!(
        acts_since(&fake, before),
        [
            format!("host.install_binary {FORCED}"),
            "units.start b".to_owned()
        ]
    );
    fake.complete(&next_order(false));
    assert_eq!(fake.running(), [Instance::A]);
}

/// Asserts which instance a set-aside names live when the update on record never swapped (its
/// `prepare` ran, its `cutover` did not): the one that runs (`a`, which a force started again on
/// `FORCED`) for a `prepare` with the key, which then prepares from it; and, at the boot step a
/// force runs while nothing runs, the record's `live` (`a`), which the step starts. Catches a
/// set-aside that names an instance that serves nothing.
#[test]
fn an_update_that_never_swapped_is_set_aside_on_the_instance_that_served() {
    let prepared = || {
        let fake = SystemdFake::installed();
        fake.drive(&params(NEW, Some(OLD)), &[Prepare]);
        fake.set_capabilities(FORCED, &[HANDOFF_CAPABILITY, HANDOFF_STATE_DIR_CAPABILITY]);
        fake.set_installed(Some(FORCED));
        fake
    };
    let fake = prepared();
    fake.set_unit(Instance::A, UnitState::Active, Some(FORCED), true);
    let done = fake.run(Prepare, &next_order(true));
    assert_ok(&done);
    assert!(
        detail(&done).starts_with(&format!(
            "{}; prepared {}: ",
            set_aside("tierstore@a"),
            version_of(NEWER)
        )),
        "{done:?}"
    );
    assert_eq!(
        (fake.record().live, fake.record().next),
        (Some(Instance::A), Some(Instance::B))
    );

    let fake = prepared();
    fake.set_unit(Instance::A, UnitState::Inactive, None, false);
    let done = fake.run(Restore, &boot_after_force(true));
    assert_ok(&done);
    assert_eq!(
        detail(&done),
        format!("{}; tierstore@a started", set_aside("tierstore@a"))
    );
    assert_eq!(fake.record(), Record::idle(Some(Instance::A)));
    assert_eq!(fake.running(), [Instance::A]);
}

/// Asserts that when both instances run (a force started both, each with its marker), the
/// set-aside names the one the boot step would start (`b`, as the update swapped) and removes the
/// other's marker, stopping nothing; the `rollback` then has nothing to roll back. Catches a
/// set-aside that stops an instance a force started, or leaves both markers for the next boot.
#[test]
fn a_set_aside_while_both_instances_run_names_the_one_the_boot_step_starts() {
    let (fake, _) = left_by_a_force();
    fake.set_unit(Instance::A, UnitState::Active, Some(FORCED), false);
    fake.set_marker(Instance::A, true);
    let before = fake.log().len();
    let done = fake.run(Rollback, &next_order(true));
    assert_ok(&done);
    assert!(
        detail(&done).starts_with(&set_aside("tierstore@b")),
        "{done:?}"
    );
    assert_eq!(fake.markers(), [Instance::B]);
    assert_eq!(fake.running(), [Instance::A, Instance::B]);
    assert!(acts_since(&fake, before).is_empty());
}

/// Asserts the records a step with the key keeps, as before: a first install of another update
/// (its rollback stops the only instance, which only its own params may do) is refused by
/// `prepare` and `rollback` and left as it is by the boot step; a committed record is finished
/// by `prepare`, not set aside; the update the params name is rolled back by its own `rollback`;
/// and a record of an update that moved the fs process is kept and refused as before
/// (`bad_params`). Catches a
/// key that widens the set-aside past an update a force ended.
#[test]
fn a_step_with_the_key_keeps_a_first_install_a_commit_and_its_own_update() {
    let fake = SystemdFake::empty();
    fake.drive(&params(NEW, None), &[Prepare, Cutover]);
    let before = fake.snapshot();
    let first = params_with(
        NEWER,
        None,
        &format!("config_file = \"{CONFIG}\"\n{AFTER_FORCE}"),
    );
    assert_failed(&fake.run(Prepare, &first), Reason::OutOfOrder);
    assert_failed(&fake.run(Rollback, &first), Reason::BadParams);
    assert_ok(&fake.run(Restore, &boot_after_force(true)));
    assert_eq!(fake.record(), before.record.expect("a record"));

    let fake = SystemdFake::installed();
    fake.drive(&params(NEW, Some(OLD)), &[Prepare, Cutover, Verify]);
    fake.set_record(&fake.record().with(Marker::Stopping));
    fake.set_capabilities(FORCED, &[HANDOFF_CAPABILITY, HANDOFF_STATE_DIR_CAPABILITY]);
    let done = fake.run(Prepare, &next_order(true));
    assert_ok(&done);
    assert!(
        detail(&done).starts_with(&format!(
            "finished the committed update to {}",
            version_of(NEW)
        )),
        "{done:?}"
    );

    let fake = SystemdFake::installed();
    let own = params_with(
        NEW,
        Some(OLD),
        &format!("config_file = \"{CONFIG}\"\n{AFTER_FORCE}"),
    );
    fake.drive(&own, &[Prepare, Cutover]);
    fake.set_unit(Instance::A, UnitState::Inactive, None, false);
    fake.set_unit(Instance::B, UnitState::Failed, None, false);
    let done = fake.run(Rollback, &own);
    assert_ok(&done);
    assert_eq!(
        detail(&done),
        format!("rolled back: tierstore@a serves {}", version_of(OLD))
    );

    let (fake, stale) = left_by_a_force();
    let moved = Record {
        fs_live: Some(Instance::A),
        fs_next: Some(Instance::B),
        ..stale
    };
    fake.set_record(&moved);
    assert_failed(&fake.run(Rollback, &next_order(true)), Reason::BadParams);
    assert_eq!(fake.record(), moved);
}

/// Asserts that a set-aside whose save fails leaves the record as it was and fails the step, and
/// that the run again sets it aside. Catches a step that reports a set-aside it did not store.
#[test]
fn a_set_aside_whose_save_fails_keeps_the_record() {
    let (fake, stale) = left_by_a_force();
    fake.fail_on(Some("state.save"));
    let done = fake.run(Rollback, &next_order(true));
    assert_failed(&done, Reason::StateIo);
    assert_eq!(fake.record(), stale);
    fake.fail_on(None);
    assert_ok(&fake.run(Rollback, &next_order(true)));
    assert_eq!(fake.record(), Record::idle(Some(Instance::B)));
}

/// Asserts that when the next order's own `prepare` fails after the set-aside (the node's file is
/// gone), the detail says both, the record stays at rest, and hostkeeper's `rollback` that follows
/// has nothing to roll back. Catches a failure that hides the set-aside it follows, or one that
/// puts the update a force ended back in flight.
#[test]
fn a_prepare_that_fails_after_the_set_aside_leaves_the_record_at_rest() {
    let (fake, _) = left_by_a_force();
    fake.set_config(None);
    let done = fake.run(Prepare, &next_order(true));
    assert_failed(&done, Reason::ConfigMissing);
    assert_eq!(
        detail(&done),
        format!(
            "{}; there is no configuration file at {CONFIG}",
            set_aside("tierstore@b")
        )
    );
    assert_eq!(fake.record(), Record::idle(Some(Instance::B)));
    let back = fake.run(Rollback, &next_order(true));
    assert_ok(&back);
    assert_eq!(
        detail(&back),
        "nothing to roll back: no update is in flight"
    );
}
