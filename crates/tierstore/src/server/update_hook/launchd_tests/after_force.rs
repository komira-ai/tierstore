//! A record of another update, in flight and not committed, that a force ended, on a Mac: the
//! force runs no step of the hook, so the record of the update it moved the host away from stays
//! in flight with a `from` that is not the release `current` names. With `updater.after_force` a
//! `prepare`, a `rollback` and the boot step set it at rest, with no rollback of it; without the
//! key it is kept and refused as before.
//!
//! - `prepare_and_rollback_after_a_force_set_another_updates_record_at_rest_on_a_mac`: a `prepare`
//!   and a `rollback` with `updater.after_force` true, over the record of another update in flight
//!   whose `from` differs from the params' previous release, put the record at rest and succeed,
//!   booting nothing out or in.
//! - `prepare_and_rollback_without_the_key_still_refuse_another_updates_record_on_a_mac`: the same
//!   two steps with `updater.after_force` false refuse as before (`prepare` `out_of_order`, the
//!   `rollback` `bad_params`), touching nothing.
//!
//! and the boot step, a first install, the switch to one process and a failed save beside them.

use super::fake::{
    Fake, LABEL, NEW, NEW_VERSION, OLD, assert_failed, assert_ok, params_with, path,
};
use crate::server::update_hook::{LAUNCHD_PLIST, Marker, Params, Reason, Record, Step};

use Step::{Cutover, Prepare, Restore, Rollback};

/// The release a force put the host on.
const FORCED: &str = "/var/lib/hostkeeper/packages/tierstore/0.4.7+000000000047";
/// Its version.
const FORCED_VERSION: &str = "0.4.7+000000000047";
/// The release of the next order.
const NEWER: &str = "/var/lib/hostkeeper/packages/tierstore/0.5.0+000000000005";
/// Its version.
const NEWER_VERSION: &str = "0.5.0+000000000005";

/// The line of the params file that says a force ran since the hook last ran a step to its exit.
const AFTER_FORCE: &str = "\"updater.after_force\" = true\n";

/// The params of the next order, to `NEWER` from `FORCED` (the release `current` names), with
/// `updater.after_force` set or not.
fn next_order(after_force: bool) -> Params {
    let key = if after_force { AFTER_FORCE } else { "" };
    params_with(NEWER, NEWER_VERSION, Some((FORCED, FORCED_VERSION)), key)
}

/// What a step says first when it set the update to `NEW` aside.
fn set_aside() -> String {
    format!(
        "a force ended the update to {NEW} {NEW_VERSION} from {OLD} (updater.after_force): its \
         record is set at rest and its rollback is not run"
    )
}

/// The host after the update to `NEW` swapped and a force moved it to `FORCED` with no step of
/// the hook: the job was booted out and in on the binary of `FORCED`. The record still has the
/// update to `NEW` in flight, from `OLD`.
fn left_by_a_force() -> Fake {
    let fake = Fake::new();
    fake.advance(&[Prepare, Cutover]);
    fake.set_installed(Some(FORCED));
    fake.set_job(Some(FORCED));
    fake.set_capabilities(FORCED, &[]);
    fake.set_capabilities(NEWER, &[]);
    let stale = fake.record();
    assert_eq!(
        (
            stale.updating,
            stale.has(Marker::Swapped),
            stale.committed(),
            stale.from.clone()
        ),
        (true, true, false, path(OLD))
    );
    fake
}

/// The launchd calls since `before`, but the looks at whether a job is loaded.
fn acts(fake: &Fake, before: usize) -> Vec<String> {
    fake.launchd_calls()[before..]
        .iter()
        .filter(|call| !call.starts_with("launchd.loaded"))
        .cloned()
        .collect()
}

/// Asserts that a `prepare` and a `rollback` with `updater.after_force` true, over the record of
/// the update to `NEW` (in flight, past its cutover, not committed) whose `from` (`OLD`) is not
/// the params' previous release (`FORCED`), set that record at rest and succeed, booting nothing
/// out or in and putting no binary in place: the `rollback` has nothing left to roll back, and the
/// `prepare` prepares the update to `NEWER` from `FORCED`. Catches the `bad_params` halt of every
/// update after a force on a Mac.
#[test]
fn prepare_and_rollback_after_a_force_set_another_updates_record_at_rest_on_a_mac() {
    let fake = left_by_a_force();
    let before = fake.launchd_calls().len();
    let done = fake.run_with(Rollback, &next_order(true), LABEL);
    assert_ok(&done);
    assert_eq!(
        done.report.detail.as_deref(),
        Some(format!("{}; no update in flight: nothing to roll back", set_aside()).as_str())
    );
    assert!(acts(&fake, before).is_empty());
    let end = fake.snapshot();
    assert_eq!(end.record, Some(Record::idle(None)));
    assert_eq!((end.installed, end.job), (path(FORCED), path(FORCED)));

    let fake = left_by_a_force();
    let before = fake.launchd_calls().len();
    let done = fake.run_with(Prepare, &next_order(true), LABEL);
    assert_ok(&done);
    assert_eq!(
        done.report.detail.as_deref(),
        Some(
            format!(
                "{}; prepared {NEWER} to follow {FORCED}: {LABEL} is restarted in cutover",
                set_aside()
            )
            .as_str()
        )
    );
    assert!(acts(&fake, before).is_empty());
    let record = fake.record();
    assert_eq!(
        (
            record.updating,
            record.markers.len(),
            record.from.clone(),
            record.to.clone()
        ),
        (true, 0, path(FORCED), path(NEWER))
    );
}

/// Asserts that the same two steps with `updater.after_force` false keep the record of the update
/// to `NEW` and refuse as before (`prepare` `out_of_order`, `rollback` `bad_params` with why), and
/// touch nothing. Catches a set-aside without the key.
#[test]
fn prepare_and_rollback_without_the_key_still_refuse_another_updates_record_on_a_mac() {
    let fake = left_by_a_force();
    let before = fake.snapshot();
    let calls = fake.launchd_calls().len();
    assert_failed(
        &fake.run_with(Prepare, &next_order(false), LABEL),
        Reason::OutOfOrder,
    );
    let refused = fake.run_with(Rollback, &next_order(false), LABEL);
    assert_failed(&refused, Reason::BadParams);
    assert_eq!(
        refused.report.detail.as_deref(),
        Some(
            format!(
                "the params name {NEWER} {NEWER_VERSION}, and the update on record is \
                 Some({NEW:?}) Some({NEW_VERSION:?}): the update to {NEW_VERSION} returns the \
                 host to {OLD}, and the params name {FORCED} as the release the host runs: it is \
                 rolled back only by params that name the release it started from"
            )
            .as_str()
        )
    );
    assert_eq!(fake.snapshot(), before);
    assert_eq!(fake.launchd_calls().len(), calls);
}

/// Asserts that the boot step a force runs (it booted the job out and moved `current` to
/// `FORCED`), with `updater.after_force`, sets the record at rest and loads the job on the binary
/// of `FORCED`, and that the boot step of the daemon's start, without the key, keeps the record.
/// Catches a force that leaves the record for the next update to meet.
#[test]
fn the_boot_step_after_a_force_sets_the_record_at_rest_on_a_mac() {
    let boot = |key: &str| params_with(FORCED, FORCED_VERSION, None, key);
    let fake = left_by_a_force();
    let stale = fake.record();
    fake.set_job(None);
    assert_ok(&fake.run_with(Restore, &boot(""), LABEL));
    assert_eq!(fake.record(), stale);

    let fake = left_by_a_force();
    fake.set_job(None);
    let before = fake.launchd_calls().len();
    let done = fake.run_with(Restore, &boot(AFTER_FORCE), LABEL);
    assert_ok(&done);
    assert_eq!(
        done.report.detail.as_deref(),
        Some(format!("{}; {LABEL} is loaded", set_aside()).as_str())
    );
    assert_eq!(
        acts(&fake, before),
        [format!("launchd.bootstrap {LAUNCHD_PLIST}")]
    );
    let end = fake.snapshot();
    assert_eq!(end.record, Some(Record::idle(None)));
    assert_eq!((end.installed, end.job), (path(FORCED), path(FORCED)));
}

/// Asserts that a first install of another update on record is kept with the key, as before: its
/// rollback stops the only job, which only its own params may do, so the `rollback` refuses it
/// (`bad_params`) and touches nothing. Catches a key that sets aside a first install.
#[test]
fn a_first_install_is_kept_with_the_key_on_a_mac() {
    let fake = Fake::first_install();
    fake.advance(&[Prepare, Cutover]);
    let before = fake.snapshot();
    let first = params_with(NEWER, NEWER_VERSION, None, AFTER_FORCE);
    assert_failed(&fake.run_with(Rollback, &first, LABEL), Reason::BadParams);
    assert_eq!(fake.snapshot(), before);
}

/// Asserts that the config hook's switch of a Mac to one process, in flight (`fs_switch`), is kept
/// with the key and refused as before: its way back boots the fs job in again, which a set-aside
/// would lose. Catches a set-aside that drops the switch's record.
#[test]
fn a_switch_to_one_process_is_kept_with_the_key_on_a_mac() {
    let fake = left_by_a_force();
    let switched = Record {
        fs_switch: true,
        ..fake.record()
    };
    fake.set_record(&switched);
    let calls = fake.launchd_calls().len();
    assert_failed(
        &fake.run_with(Prepare, &next_order(true), LABEL),
        Reason::OutOfOrder,
    );
    assert_failed(
        &fake.run_with(Rollback, &next_order(true), LABEL),
        Reason::BadParams,
    );
    assert_eq!(fake.record(), switched);
    assert_eq!(fake.launchd_calls().len(), calls);
}

/// Asserts that a set-aside whose save fails fails the step and leaves the record as it was, and
/// that the run again sets it aside. Catches a step that reports a set-aside it did not store.
#[test]
fn a_set_aside_whose_save_fails_keeps_the_record_on_a_mac() {
    let fake = left_by_a_force();
    let stale = fake.record();
    fake.fail_nth("state.save", 1);
    let done = fake.run_with(Rollback, &next_order(true), LABEL);
    assert_failed(&done, Reason::StateIo);
    assert_eq!(fake.record(), stale);
    fake.heal();
    assert_ok(&fake.run_with(Rollback, &next_order(true), LABEL));
    assert_eq!(fake.record(), Record::idle(None));
}
