//! The binary the plist runs, on a Mac where hostkeeper keeps every package closed to every user
//! but root: the plist runs the copy at `SERVICE_BINARY`, which `cutover` and `rollback` make the
//! binary of the release `current` names before they load the job, and which a first install's
//! rollback and `uninstall` remove, and which the plist's own root install step makes the binary of
//! the release `current` names at every start of the job. The fake's job runs the plist's program
//! as `_tierstore`, which reaches only that copy.

use std::path::Path;

use super::fake::{
    Fake, LABEL, NEW, OLD, assert_failed, assert_ok, path, plist_arguments, plist_program,
};
use crate::server::update_hook::{Instances, LAUNCHD_PLIST, Launchd, Reason, SERVICE_BINARY, Step};

use Step::{Cutover, Prepare, Rollback, Verify};

fn install(release: &str) -> String {
    format!("host.install_binary {release}")
}

fn bootstrap() -> String {
    format!("launchd.bootstrap {LAUNCHD_PLIST}")
}

/// Asserts that the plist the package ships begins with the root install step of the release
/// `current` names and ends with the program that serves, the copy at `SERVICE_BINARY`, with no
/// `UserName` and no `GroupName` (they would run the install step as `_tierstore`, which cannot
/// enter the package directories); that a job loaded with no copy there serves the release
/// `current` names, which the install step puts there; and that with `current` naming no release
/// the job is loaded and serves nothing. Catches a plist that runs the binary inside the package,
/// which `_tierstore` cannot reach, and one whose start needs the hook to have put a copy there.
#[test]
fn the_plist_installs_currents_binary_and_runs_the_copy() {
    let arguments = plist_arguments();
    assert_eq!(arguments[1..3], ["update-hook", "install-binary"]);
    assert!(
        arguments[0].ends_with("/current/bin/tierstore"),
        "{arguments:?}"
    );
    assert!(arguments.contains(&"--run-as"), "{arguments:?}");
    assert_eq!(plist_program(), SERVICE_BINARY);
    let plist = include_str!("../../../../../../packaging/hostkeeper/units/tierstore.plist");
    assert!(!plist.contains("<key>UserName</key>"));
    assert!(!plist.contains("<key>GroupName</key>"));

    let fake = Fake::new();
    fake.set_installed(None);
    fake.bootout(LABEL).unwrap();
    fake.bootstrap(Path::new(LAUNCHD_PLIST)).unwrap();
    assert_eq!(fake.snapshot().job, path(OLD));
    assert_eq!(fake.snapshot().installed, path(OLD));
    assert!(fake.get(9300, "/readyz").is_ok());
    assert!(fake.bootstrap(Path::new(LAUNCHD_PLIST)).is_err());

    let fake = Fake::new();
    fake.set_installed(None);
    fake.set_current(None);
    fake.bootout(LABEL).unwrap();
    fake.bootstrap(Path::new(LAUNCHD_PLIST)).unwrap();
    assert_eq!(fake.loaded(LABEL), Ok(true));
    assert_eq!(fake.snapshot().job, None);
    assert!(fake.get(9300, "/readyz").is_err());
}

/// Asserts that a job that launchd starts with no step of the hook (a boot, or a crash, after a
/// force moved `current`) runs the release `current` names, and that the hook put no binary
/// there: the plist's install step did. Catches a plist that runs the copy the last hook step
/// left, which is the release before the force.
#[test]
fn a_job_started_with_no_hook_step_runs_the_release_current_names() {
    let fake = Fake::new();
    fake.set_current(Some(NEW));
    fake.bootout(LABEL).unwrap();
    fake.bootstrap(Path::new(LAUNCHD_PLIST)).unwrap();
    assert_eq!(fake.snapshot().job, path(NEW));
    assert_eq!(fake.snapshot().installed, path(NEW));
    assert!(
        fake.log()
            .iter()
            .all(|line| !line.starts_with("host.install_binary"))
    );
}

/// Asserts that the hand-over to the next image executes the copy that is at `SERVICE_BINARY`
/// and runs no install step: the job keeps the release of that copy although `current` names
/// another. The hook puts the staged binary there before it sends the signal.
#[test]
fn the_hand_over_executes_the_copy_and_runs_no_install_step() {
    let fake = Fake::new();
    fake.set_current(Some(NEW));
    fake.hand_to_next_image(LABEL).unwrap();
    assert_eq!(fake.snapshot().job, path(OLD));
    assert_eq!(fake.snapshot().installed, path(OLD));
}

/// Asserts that an update puts the staged release's binary in place before it boots the job out
/// and in, and that the job then serves the staged release. Catches a cutover that restarts the
/// job on the previous binary, or on none.
#[test]
fn an_update_puts_the_staged_binary_in_place_before_it_restarts_the_job() {
    let fake = Fake::new();
    fake.advance(&[Prepare]);
    assert!(fake.binary_acts().is_empty());
    fake.advance(&[Cutover, Verify]);
    assert_eq!(fake.binary_acts(), [install(NEW), bootstrap()]);
    let log = fake.log();
    let at = |line: &str| log.iter().position(|l| l == line).expect(line);
    assert!(at(&install(NEW)) < at(&format!("launchd.bootout {LABEL}")));
    assert_eq!(fake.snapshot().job, path(NEW));
    assert_eq!(fake.snapshot().installed, path(NEW));
}

/// Asserts that a first install puts the binary in place before it loads the job. Catches a
/// first install whose job has no binary to run.
#[test]
fn a_first_install_puts_the_binary_in_place_before_it_loads_the_job() {
    let fake = Fake::first_install();
    fake.advance(&[Prepare, Cutover]);
    assert_eq!(fake.binary_acts(), [install(NEW), bootstrap()]);
    assert_eq!(fake.snapshot().job, path(NEW));
}

/// Asserts that a cutover whose binary cannot be put in place fails `host_failed`, reversible,
/// before it boots the job out: the previous release serves on. Catches a cutover that stops the
/// job and then finds it has nothing to load.
#[test]
fn a_cutover_whose_binary_cannot_be_put_in_place_leaves_the_job_alone() {
    let fake = Fake::new();
    fake.advance(&[Prepare]);
    fake.fail_nth("host.install_binary", 1);
    let done = fake.host_run(Cutover);
    assert_failed(&done, Reason::HostFailed);
    assert!(done.report.reversible);
    assert_eq!(fake.launchd_calls(), [format!("launchd.loaded {LABEL}")]);
    assert_eq!(fake.snapshot().job, path(OLD));
}

/// Asserts that a rollback puts the previous release's binary back before it loads the job
/// again, which then serves the previous release. Catches a rollback that reloads the job on the
/// binary that failed.
#[test]
fn a_rollback_puts_the_previous_binary_back_before_it_reloads_the_job() {
    let fake = Fake::new();
    fake.advance(&[Prepare, Cutover]);
    let before = fake.binary_acts().len();
    assert_ok(&fake.host_run(Rollback));
    assert_eq!(fake.binary_acts()[before..], [install(OLD), bootstrap()]);
    assert_eq!(fake.snapshot().job, path(OLD));
    assert_eq!(fake.snapshot().installed, path(OLD));
}

/// Asserts that the rollback of a first install removes the binary after it boots the job out.
/// Catches a failed first install that leaves a binary nothing runs any more.
#[test]
fn a_first_install_rollback_removes_the_binary() {
    let fake = Fake::first_install();
    fake.advance(&[Prepare, Cutover]);
    let done = fake.host_run(Rollback);
    assert_failed(&done, Reason::NoPreviousRelease);
    assert_eq!(
        fake.binary_acts().last().map(String::as_str),
        Some("host.remove_binary")
    );
    assert_eq!(fake.snapshot().installed, None);
    assert_eq!(fake.snapshot().job, None);
}

/// Asserts that a job that is loaded and runs nothing (its program exited and launchd has not
/// started it again) refuses a bootstrap of the plist, as launchd refuses a job that is loaded,
/// and stays as it was. Catches a fake whose loaded job could be loaded a second time.
#[test]
fn a_loaded_job_that_runs_nothing_refuses_a_second_bootstrap() {
    let fake = Fake::new();
    fake.set_job_idle();
    let refused = fake
        .bootstrap(Path::new(LAUNCHD_PLIST))
        .expect_err("a loaded job is not loaded again");
    assert!(
        refused.to_string().contains("(the job is loaded)"),
        "{refused}"
    );
    assert!(fake.loaded(LABEL).unwrap());
    assert_eq!(fake.snapshot().job, None);
}
