//! A Mac whose process hangs in its hand-over to the next image: the `SIGUSR2` was delivered, the
//! process drained and never reached the next image (or the next image never served), so it
//! answers nothing on the public port and acts on no later signal. `cutover` gives up after its
//! looks, and `rollback` must still leave the previous release serving; the next update must not
//! hand over to such a process either.

use super::fake::{Fake, LABEL, NEW, OLD, assert_failed, assert_ok, in_flight, path};
use crate::server::update_hook::{HANDOFF_EXEC_CAPABILITY, LAUNCHD_PLIST, Marker, Reason, Record};

use crate::server::update_hook::Step::{Cleanup, Cutover, Prepare, Rollback, Verify};

fn loaded() -> String {
    format!("launchd.loaded {LABEL}")
}

fn bootout() -> String {
    format!("launchd.bootout {LABEL}")
}

fn bootstrap() -> String {
    format!("launchd.bootstrap {LAUNCHD_PLIST}")
}

fn kill() -> String {
    format!("launchd.kill SIGUSR2 {LABEL}")
}

/// A host where both releases list `handoff-exec-v1`.
fn capable() -> Fake {
    let fake = Fake::new();
    fake.set_capabilities(OLD, &[HANDOFF_EXEC_CAPABILITY]);
    fake.set_capabilities(NEW, &[HANDOFF_EXEC_CAPABILITY]);
    fake
}

/// Asserts that a hand-over whose process hangs after the `SIGUSR2` fails `cutover` with
/// `not_ready` once its looks are spent, and that the `rollback` hostkeeper runs next boots the job
/// out and in on the previous release, which then serves, with no second `SIGUSR2`, and leaves the
/// record at rest. Catches a rollback that signals the hung process again and waits for a release
/// that never comes, which left the Mac with no mount and no `/readyz` after its rollback.
#[test]
fn a_rollback_restarts_a_job_whose_process_hangs_in_its_hand_over() {
    let fake = capable();
    fake.advance(&[Prepare]);
    fake.hang_at_hand_over(true);
    let done = fake.host_run(Cutover);
    assert_failed(&done, Reason::NotReady);
    assert!(done.report.reversible);
    assert_eq!(fake.launchd_calls(), [loaded(), kill()]);
    assert!(!fake.record().has(Marker::Swapped));
    let before = fake.launchd_calls().len();
    assert_ok(&fake.host_run(Rollback));
    assert_eq!(fake.launchd_calls()[before..], [bootout(), bootstrap()]);
    assert_eq!(fake.snapshot().job, path(OLD));
    assert_eq!(fake.snapshot().installed, path(OLD));
    assert_eq!(fake.record(), Record::idle(None));
}

/// Asserts that a `cutover` of a hand-over that finds the job loaded and not answering `/readyz`
/// (a process left hung by an earlier update) restarts it on the staged release instead of
/// sending `SIGUSR2`: the calls are the look, the bootout and the bootstrap, and the update then
/// verifies and commits. Catches a cutover that signals a process that cannot act on it, and so
/// waits out its looks with the node unserved again.
#[test]
fn a_cutover_restarts_a_loaded_job_that_does_not_answer() {
    let fake = capable();
    fake.advance(&[Prepare]);
    assert_eq!(fake.record(), in_flight(false));
    fake.hang_at_hand_over(false);
    assert_ok(&fake.host_run(Cutover));
    assert_eq!(fake.launchd_calls(), [loaded(), bootout(), bootstrap()]);
    assert_eq!(fake.snapshot().job, path(NEW));
    assert!(fake.record().has(Marker::Swapped));
    fake.advance(&[Verify, Cleanup]);
    assert!(fake.record().committed());
    assert!(!fake.launchd_calls().contains(&kill()));
}

/// Asserts that a job that answers `/readyz` is still handed over in `cutover` (the look, then
/// `SIGUSR2`, no bootout), and that the `rollback` after a `verify` that failed boots it out and in
/// on the previous release, though the process answers. Catches a cutover that restarts every
/// hand-over, which unmounts a Mac under its jobs, and a rollback that relies on a hand-over back.
#[test]
fn an_answering_job_is_handed_over_and_rolled_back_by_a_restart() {
    let fake = capable();
    fake.advance(&[Prepare, Cutover]);
    assert_eq!(fake.launchd_calls(), [loaded(), kill()]);
    fake.lie(NEW, "9.9.9");
    assert_failed(&fake.host_run(Verify), Reason::WrongBuild);
    let before = fake.launchd_calls().len();
    assert_ok(&fake.host_run(Rollback));
    assert_eq!(fake.launchd_calls()[before..], [bootout(), bootstrap()]);
    assert_eq!(fake.snapshot().job, path(OLD));
    assert_eq!(fake.record(), Record::idle(None));
}
