//! The stand-in for hostkeeper: the report a step ends with, the job each step runs as, and the
//! table of what follows each step.

use std::path::PathBuf;
use std::sync::Arc;

use super::*;
use crate::mac::update::cases::Case;
use crate::mac::update::model::{
    CANDIDATE, CANDIDATE_PKG, Fault, Hook, Model, PREVIOUS, PREVIOUS_PKG, V0_3_203, V0_3_244,
    inputs,
};
use crate::mac::update::node::Shape;
use crate::mac::update::plist::step_plist;
use crate::mac::update::setup::FsJob;
use crate::tree::Tree;

/// The hook's program, as the step runs it: the candidate's copy of the manifest's path in its
/// staged tree.
const TOOL: &str = "/var/lib/tierstore-mac-check/releases/0.3.101+000000000101/tree/Library/Application Support/tierstore/bin/tierstore";
const PARAMS: &str = "/var/lib/tierstore-mac-check/params.toml";
const CANDIDATE_DIR: &str = "/var/lib/tierstore-mac-check/releases/0.3.101+000000000101";
const TREE_AT: &str = "/private/var/tierstore/fs/trees/js.tierstore-mac-check-1/0";
const TREE_AGAIN: &str = "/private/var/tierstore/fs/trees/js.tierstore-mac-check-2/0";

/// What the observer finds during a step of two looks, and during a verify that waited five
/// seconds before it.
const SEEN: &str = "2 reads through the mount, /readyz 200 2 times";
const SEVEN: &str = "7 reads through the mount, /readyz 200 7 times";

/// How the cutover and the rollback of 0.3.203 end when the job of the two-process layout is
/// disabled.
const UNIT_FAILED: &str = "exit 1 unit_failed after 2 looks: launchctl bootstrap system /Library/LaunchDaemons/tierstore-fs.plist exited 5: Bootstrap failed: 5: Input/output error";

fn tree() -> Arc<Tree> {
    Arc::new(Tree::new("steps", 4, 16).unwrap())
}

/// Runs `check` on a run of the case `switched` on `model` with nothing set up.
fn bare<T>(model: &mut Model, check: impl FnOnce(&mut Run<'_, Model, Vec<u8>>) -> T) -> T {
    let inputs = inputs(model);
    let mut out = Vec::new();
    let mut run = Run::new(Case::Switched, &inputs, model, &mut out);
    check(&mut run)
}

/// Runs `check` on a run of the case `switched` whose node of the previous release is installed
/// and serving a mount, with the job of the two-process layout as `fs_job` says: what it answered,
/// and the lines the run printed.
fn started<T>(
    model: &mut Model,
    fs_job: FsJob,
    check: impl FnOnce(&mut Run<'_, Model, Vec<u8>>) -> T,
) -> (T, Vec<String>) {
    let inputs = inputs(model);
    let mut out = Vec::new();
    let answered = {
        let mut run = Run::new(Case::Switched, &inputs, model, &mut out);
        run.setup(Shape::WithFs, fs_job, tree()).unwrap();
        check(&mut run)
    };
    let text = String::from_utf8(out).unwrap();
    (answered, text.lines().map(str::to_owned).collect())
}

/// The manifest of 0.3.244 with `from` made `to`.
fn manifest_with(from: &str, to: &str) -> String {
    assert!(V0_3_244.contains(from), "the manifest has no {from}");
    V0_3_244.replace(from, to)
}

fn step_line(verdict: &str, step: &str, text: &str, seen: &str) -> String {
    format!("{verdict} switched/{step}: {text}; {seen}")
}

fn prepared() -> String {
    step_line(
        "PASS",
        "prepare",
        "exit 0 after 2 looks: prepared the staged release",
        SEEN,
    )
}

fn activated() -> String {
    format!(
        "PASS switched/activate: installer -pkg {CANDIDATE_PKG} -target / laid down {CANDIDATE}"
    )
}

fn reactivated() -> String {
    format!(
        "PASS switched/reactivate: installer -pkg {PREVIOUS_PKG} -target / laid down {PREVIOUS}"
    )
}

fn cut_over(seen: &str) -> String {
    step_line(
        "PASS",
        "cutover",
        "exit 0 after 2 looks: swapped to the staged release",
        seen,
    )
}

fn verified(seen: &str) -> String {
    step_line(
        "PASS",
        "verify",
        "exit 0 after 2 looks: serves on port 9300",
        seen,
    )
}

fn deferred(seen: &str) -> String {
    step_line(
        "PASS",
        "verify",
        "exit 75 not_ready after 2 looks: serves read-only: its cache has not taken the write role yet",
        seen,
    )
}

fn cleaned() -> String {
    step_line(
        "PASS",
        "cleanup",
        "exit 0 after 2 looks: tierstore serves alone",
        SEEN,
    )
}

fn not_cleaned() -> String {
    step_line(
        "FAIL",
        "cleanup",
        "exit 1 not_confirmed after 2 looks: tierstore is not seen to serve the release",
        SEEN,
    )
}

fn rolled_back() -> String {
    step_line(
        "PASS",
        "rollback",
        "exit 0 after 2 looks: rolled back",
        SEEN,
    )
}

fn done(ended: Ended, reason: Option<&str>, detail: Option<&str>) -> Done {
    Done {
        ended,
        looks: 2,
        report: Report {
            reason: reason.map(str::to_owned),
            retry_after_secs: None,
            detail: detail.map(str::to_owned),
        },
        seen: "seen".to_owned(),
    }
}

/// Asserts that a report is the last non-blank line of a step's output read as JSON, that a
/// number written as text is a number, and that output with no such line, a last line that is not
/// JSON, JSON that is not an object, or members of other types, is a report that says nothing.
#[test]
fn a_report_is_the_last_non_blank_line_of_a_steps_output() {
    let said = Report::parse(
        "working\n{\"reason\":\"not_ready\",\"retry_after_secs\":5,\"detail\":\"slow\"}\n\n  \n",
    );
    assert_eq!(
        said,
        Report {
            reason: Some("not_ready".to_owned()),
            retry_after_secs: Some(5),
            detail: Some("slow".to_owned()),
        }
    );
    assert_eq!(
        Report::parse("{\"retry_after_secs\":\"90\"}").retry_after_secs,
        Some(90)
    );
    assert_eq!(Report::parse(""), Report::default());
    assert_eq!(Report::parse(" \n\t\n"), Report::default());
    assert_eq!(
        Report::parse("{\"reason\":\"x\"}\nlater, not json\n"),
        Report::default()
    );
    assert_eq!(Report::parse("[1]\n"), Report::default());
    assert_eq!(
        Report::parse("{\"reason\":7,\"retry_after_secs\":\"soon\",\"detail\":[]}"),
        Report::default()
    );
}

/// Asserts that a step that ended says its exit status, signal, absence or overrun, its reason,
/// its looks and its detail, and what the observer found, each as its own words; and that only an
/// exit 0 is ok, only an exit 75 is a deferral, and only an exit 1 with the reason
/// `mode_unsupported` is a refusal of the node's layout.
#[test]
fn a_done_step_says_how_it_ended_and_what_it_was() {
    assert_eq!(
        done(Ended::Code(0), None, None).describe(),
        "exit 0 after 2 looks; seen"
    );
    assert_eq!(
        done(Ended::Code(1), Some("unit_failed"), Some("it failed")).describe(),
        "exit 1 unit_failed after 2 looks: it failed; seen"
    );
    assert_eq!(
        done(Ended::Signal("Killed: 9".to_owned()), None, None).describe(),
        "ended by signal Killed: 9 with no exit code after 2 looks; seen"
    );
    assert_eq!(
        done(Ended::NotLoaded, None, None).describe(),
        "ended with no exit code (its job was not loaded at a look) after 2 looks; seen"
    );
    let mut overran = done(Ended::Overran(3), None, None);
    overran.looks = 1;
    assert_eq!(
        overran.describe(),
        "ran past its 3s bound and was booted out after 1 look; seen"
    );

    let kinds = |done: &Done| (done.ok(), done.deferred(), done.refused());
    assert_eq!(
        kinds(&done(Ended::Code(0), None, None)),
        (true, false, false)
    );
    assert_eq!(
        kinds(&done(Ended::Code(75), None, None)),
        (false, true, false)
    );
    let refused = |ended, reason| kinds(&done(ended, reason, None));
    assert_eq!(
        refused(Ended::Code(1), Some("mode_unsupported")),
        (false, false, true)
    );
    assert_eq!(
        refused(Ended::Code(1), Some("config_missing")),
        (false, false, false)
    );
    assert_eq!(refused(Ended::Code(1), None), (false, false, false));
    assert_eq!(
        refused(Ended::Code(2), Some("mode_unsupported")),
        (false, false, false)
    );
    assert_eq!(
        refused(Ended::Signal("Killed: 9".to_owned()), None),
        (false, false, false)
    );
}

/// Asserts that an update whose steps all pass prints each step's line with how it ended and what
/// the observer found, runs prepare, cutover, verify and cleanup as jobs labelled by step and
/// generation with the hook's command, the step, the staged release (for prepare alone) and the
/// params file, whose output goes to files of the step's directory, boots each job out before and
/// after, leaves no file of the steps behind, and lets the observer read a file at each look.
#[test]
fn a_whole_update_runs_each_step_as_a_transient_job_of_the_system_domain() {
    let mut model = Model::fixed();
    let (done, lines) = started(&mut model, FsJob::Absent, |run| {
        run.update(None, Plan::Whole)
    });
    assert_eq!(done, Ok(true));
    assert_eq!(
        lines,
        [
            prepared(),
            activated(),
            cut_over(SEEN),
            verified(SEEN),
            cleaned()
        ]
    );
    let labels: Vec<&str> = model.steps.iter().map(|job| job.label.as_str()).collect();
    assert_eq!(
        labels,
        [
            "tierstore-mac-check.step.prepare.1",
            "tierstore-mac-check.step.cutover.2",
            "tierstore-mac-check.step.verify.3",
            "tierstore-mac-check.step.cleanup.4",
        ]
    );
    let prepare = &model.steps[0];
    assert_eq!(
        prepare.arguments,
        [
            TOOL,
            "update-hook",
            "prepare",
            CANDIDATE_DIR,
            "--params",
            PARAMS
        ]
    );
    assert_eq!(
        model.steps[1].arguments,
        [TOOL, "update-hook", "cutover", "--params", PARAMS]
    );
    assert_eq!(
        model.steps[2].arguments,
        [TOOL, "update-hook", "verify", "--params", PARAMS]
    );
    assert_eq!(
        model.steps[3].arguments,
        [TOOL, "update-hook", "cleanup", "--params", PARAMS]
    );
    let label = &prepare.label;
    assert_eq!(
        prepare.out,
        PathBuf::from(format!("{STEP_DIR}/{label}/stdout"))
    );
    assert_eq!(
        prepare.err,
        PathBuf::from(format!("{STEP_DIR}/{label}/stderr"))
    );
    assert_eq!(
        prepare.plist,
        step_plist(label, &prepare.arguments, &prepare.out, &prepare.err)
    );
    let own: Vec<String> = model
        .ran_of(LAUNCHCTL)
        .into_iter()
        .filter(|line| line.contains(label.as_str()))
        .collect();
    assert_eq!(
        own,
        [
            format!("{LAUNCHCTL} bootout system/{label}"),
            format!("{LAUNCHCTL} bootstrap system {STEP_DIR}/{label}/{label}.plist"),
            format!("{LAUNCHCTL} print system/{label}"),
            format!("{LAUNCHCTL} print system/{label}"),
            format!("{LAUNCHCTL} bootout system/{label}"),
        ]
    );
    assert!(!model.loaded(label));
    assert!(model.files.keys().all(|file| !file.starts_with(STEP_DIR)));
    assert_eq!(model.installed(), Some(CANDIDATE));
    assert_eq!(model.node_version(), Some(CANDIDATE));
    // The first read is the setup's; then one at each of the eight looks of the four steps.
    assert_eq!(model.reads_of, [0, 0, 1, 2, 3, 4, 5, 6, 7]);
}

/// Asserts that the hook's program is the candidate's copy of the manifest's path in the staged
/// tree, as hostkeeper's daemon maps it, for the `rollback` as for every step; and that a program
/// the package does not hold is not run from the Mac's own path: the step's job is one launchd
/// cannot start (status 78), the update does not go on, and its rollback cannot start either.
#[test]
fn the_hooks_program_is_the_candidates_copy_in_its_staged_tree() {
    let mut model = Model::fixed();
    model.verify_fails = true;
    let (done, _) = started(&mut model, FsJob::Absent, |run| {
        run.update(None, Plan::Whole)
    });
    assert_eq!(done, Ok(false));
    assert_eq!(
        model.steps.last().unwrap().arguments,
        [TOOL, "update-hook", "rollback", "--params", PARAMS]
    );

    let mut model = Model::fixed();
    model.set_manifest(&manifest_with(
        "\"/Library/Application Support/tierstore/bin/tierstore\"",
        "\"/usr/bin/true\"",
    ));
    let (done, lines) = started(&mut model, FsJob::Absent, |run| {
        run.update(None, Plan::Whole)
    });
    assert_eq!(done, Ok(false));
    assert_eq!(
        lines,
        [
            step_line("FAIL", "prepare", "exit 78 after 2 looks", SEEN),
            step_line("FAIL", "rollback", "exit 78 after 2 looks", SEEN),
        ]
    );
    let tree = format!("{CANDIDATE_DIR}/tree/usr/bin/true");
    let programs: Vec<&str> = model
        .steps
        .iter()
        .map(|job| job.arguments[0].as_str())
        .collect();
    assert_eq!(programs, [tree.as_str(), tree.as_str()]);
}

/// Asserts that a job a signal ended has the signal and no exit code, that a job that is gone at
/// the first look has neither, and that the step's own report is read all the same.
#[test]
fn a_job_that_is_signalled_or_gone_has_no_exit_code() {
    let mut model = Model::fixed();
    let (signalled, _) = started(&mut model, FsJob::Absent, |run| {
        run.host.step_signal = true;
        run.step(Step::Prepare)
    });
    let signalled = signalled.unwrap();
    assert_eq!(signalled.ended, Ended::Signal("Killed: 9".to_owned()));
    assert!(!signalled.ok());
    assert_eq!(
        signalled.describe(),
        format!(
            "ended by signal Killed: 9 with no exit code after 2 looks: prepared the staged release; {SEEN}"
        )
    );

    let mut model = Model::fixed();
    let (gone, _) = started(&mut model, FsJob::Absent, |run| {
        run.host.vanishes = true;
        run.step(Step::Prepare)
    });
    let gone = gone.unwrap();
    assert_eq!(gone.ended, Ended::NotLoaded);
    assert_eq!(gone.looks, 1);
    assert_eq!(
        gone.describe(),
        "ended with no exit code (its job was not loaded at a look) after 1 look: prepared the staged release; 1 read through the mount, /readyz 200 once"
    );
}

/// Asserts that a step still running at its manifest's bound is booted out and has no exit code,
/// after the looks of that many seconds, and that its job is not left loaded.
#[test]
fn a_step_past_its_bound_is_booted_out() {
    let mut model = Model::fixed();
    model.set_manifest(&manifest_with("\"prepare\": \"0\"", "\"prepare\": \"3\""));
    let (overran, _) = started(&mut model, FsJob::Absent, |run| {
        run.host.step_looks = u32::MAX;
        run.step(Step::Prepare)
    });
    let overran = overran.unwrap();
    assert_eq!(overran.ended, Ended::Overran(3));
    assert_eq!(overran.looks, 4);
    assert_eq!(
        overran.describe(),
        "ran past its 3s bound and was booted out after 4 looks: prepared the staged release; 4 reads through the mount, /readyz 200 4 times"
    );
    let label = "tierstore-mac-check.step.prepare.1";
    assert!(!model.loaded(label));
    let bootouts = model
        .ran_of(LAUNCHCTL)
        .into_iter()
        .filter(|line| line.ends_with(&format!("bootout system/{label}")))
        .count();
    assert_eq!(bootouts, 3);
}

/// Asserts that a step whose manifest bound is 0 is bound by the daemon's ceiling of an hour.
#[test]
fn a_step_without_a_bound_has_the_daemons_ceiling() {
    let mut model = Model::fixed();
    let (overran, _) = started(&mut model, FsJob::Absent, |run| {
        run.host.step_looks = u32::MAX;
        run.step(Step::Prepare)
    });
    let overran = overran.unwrap();
    assert_eq!(overran.ended, Ended::Overran(CEILING_SECS));
    assert_eq!(overran.looks, 3601);
}

/// Asserts, each with its whole message, what stops a step from running: nothing staged yet, a
/// job that cannot be bootstrapped (and is booted out and its directory removed all the same), a
/// plist that cannot be written, and a look of the observer that fails.
#[test]
fn what_stops_a_step_from_running_is_named_with_its_step() {
    assert_eq!(
        bare(&mut Model::fixed(), |run| run.step(Step::Prepare)).unwrap_err(),
        "prepare: nothing is staged"
    );

    let label = "tierstore-mac-check.step.prepare.1";
    let plist = format!("{STEP_DIR}/{label}/{label}.plist");
    let mut model = Model::fixed();
    let (stopped, _) = started(&mut model, FsJob::Absent, |run| {
        run.host
            .fail("/bin/launchctl bootstrap", "Bootstrap failed: 5\n");
        run.step(Step::Prepare)
    });
    assert_eq!(
        stopped.unwrap_err(),
        format!(
            "prepare: /bin/launchctl bootstrap system {plist} exited Some(1): Bootstrap failed: 5"
        )
    );
    assert!(model.files.keys().all(|file| !file.starts_with(STEP_DIR)));

    let mut model = Model::fixed();
    let (stopped, _) = started(&mut model, FsJob::Absent, |run| {
        let writes = run.host.calls()["write"];
        run.host.fault = Some(Fault::Fails("write", writes));
        run.step(Step::Prepare)
    });
    assert_eq!(
        stopped.unwrap_err(),
        format!("prepare: write {plist}: injected fault")
    );
    assert_eq!(model.fired(), Some(format!("write {plist}").as_str()));

    let mut model = Model::fixed();
    let path = tree().nth_path(0).to_owned();
    let (stopped, _) = started(&mut model, FsJob::Absent, |run| {
        run.host.read_fails_from = Some(1);
        run.step(Step::Prepare)
    });
    assert_eq!(
        stopped.unwrap_err(),
        format!(
            "prepare: a read of {TREE_AT}/{path} through the mount failed during prepare (/readyz 200: a dead mount behind a ready node): {TREE_AT}/{path}: Input/output error (os error 5)"
        )
    );
    assert!(!model.loaded(label));
    assert!(model.files.keys().all(|file| !file.starts_with(STEP_DIR)));
}

/// Asserts that a prepare that fails is followed by the rollback alone, there being no package
/// of the candidate to take away, and that the update has not succeeded.
#[test]
fn a_prepare_that_fails_is_rolled_back_with_no_package_to_restore() {
    let mut model = Model::fixed();
    model.prepare_fails = true;
    let (done, lines) = started(&mut model, FsJob::Absent, |run| {
        run.update(None, Plan::Whole)
    });
    assert_eq!(done, Ok(false));
    assert_eq!(
        lines,
        [
            step_line(
                "FAIL",
                "prepare",
                "exit 1 config_missing after 2 looks: there is no configuration file",
                SEEN
            ),
            step_line(
                "PASS",
                "rollback",
                "exit 0 after 2 looks: no update in flight: nothing to roll back",
                SEEN
            ),
        ]
    );
    assert_eq!(model.installed(), Some(PREVIOUS));
}

/// Asserts the cutover of 0.3.203 on a node whose job of the two-process layout is disabled: the
/// cutover fails with `unit_failed`, the previous package is activated again before the rollback,
/// and the rollback of that hook fails the same way.
#[test]
fn a_cutover_that_fails_restores_the_previous_package_before_the_rollback() {
    let mut model = Model::new(Hook::BootsFsJob);
    model.set_manifest(V0_3_203);
    let (done, lines) = started(&mut model, FsJob::Disabled, |run| {
        run.update(None, Plan::Whole)
    });
    assert_eq!(done, Ok(false));
    assert_eq!(
        lines,
        [
            prepared(),
            activated(),
            step_line("FAIL", "cutover", UNIT_FAILED, SEEN),
            reactivated(),
            step_line("FAIL", "rollback", UNIT_FAILED, SEEN),
        ]
    );
    assert_eq!(model.installed(), Some(PREVIOUS));
    assert!(model.is_disabled("tierstore-fs"));
    assert!(!model.loaded("tierstore-fs"));
}

/// Asserts that a verify that exits 1 is rolled back, the previous package activated again first.
#[test]
fn a_verify_that_fails_is_rolled_back() {
    let mut model = Model::fixed();
    model.verify_fails = true;
    let (done, lines) = started(&mut model, FsJob::Absent, |run| {
        run.update(None, Plan::Whole)
    });
    assert_eq!(done, Ok(false));
    assert_eq!(
        lines,
        [
            prepared(),
            activated(),
            cut_over(SEEN),
            step_line(
                "FAIL",
                "verify",
                "exit 1 wrong_build after 2 looks: port 9300 is not answered by the staged release",
                SEEN
            ),
            reactivated(),
            rolled_back(),
        ]
    );
    assert_eq!(model.installed(), Some(PREVIOUS));
}

/// Asserts that a verify that defers (exit 75) is run again after the seconds its report names, or
/// a minute when it names none, with the observer looking at each second between, and that the
/// update then goes on to the cleanup.
#[test]
fn a_verify_that_defers_is_asked_again_after_its_retry_or_a_minute() {
    let mut model = Model::fixed();
    model.verify_defers = 2;
    model.defer_retry = Some(5);
    let (done, lines) = started(&mut model, FsJob::Absent, |run| {
        run.update(None, Plan::Whole)
    });
    assert_eq!(done, Ok(true));
    assert_eq!(
        lines,
        [
            prepared(),
            activated(),
            cut_over(SEEN),
            deferred(SEEN),
            deferred(SEVEN),
            verified(SEVEN),
            cleaned(),
        ]
    );

    let mut model = Model::fixed();
    model.verify_defers = 1;
    let (done, lines) = started(&mut model, FsJob::Absent, |run| {
        run.update(None, Plan::Whole)
    });
    assert_eq!(done, Ok(true));
    assert_eq!(
        lines[3..],
        [
            deferred(SEEN),
            verified("62 reads through the mount, /readyz 200 62 times"),
            cleaned(),
        ]
    );
}

/// Asserts that a verify that still defers when the next try would be past the manifest's
/// deadline after the cutover is rolled back, with the seconds waited and the deadline in its
/// line, and that a retry longer than an hour is an hour.
#[test]
fn a_verify_that_defers_past_its_deadline_is_rolled_back() {
    let mut model = Model::fixed();
    model.set_manifest(&manifest_with(
        "\"verifyDeadlineSecs\": \"2500\"",
        "\"verifyDeadlineSecs\": \"12\"",
    ));
    model.verify_defers = 10;
    model.defer_retry = Some(5);
    let (done, lines) = started(&mut model, FsJob::Absent, |run| {
        run.update(None, Plan::Whole)
    });
    assert_eq!(done, Ok(false));
    assert_eq!(
        lines,
        [
            prepared(),
            activated(),
            cut_over(SEEN),
            deferred(SEEN),
            deferred(SEVEN),
            deferred(SEVEN),
            format!(
                "FAIL switched/verify: still deferring 13s after the cutover, with the next try past the 12s deadline: exit 75 not_ready after 2 looks: serves read-only: its cache has not taken the write role yet; {SEVEN}"
            ),
            reactivated(),
            rolled_back(),
        ]
    );

    let mut model = Model::fixed();
    model.verify_defers = 10;
    model.defer_retry = Some(7200);
    let (done, lines) = started(&mut model, FsJob::Absent, |run| {
        run.update(None, Plan::Whole)
    });
    assert_eq!(done, Ok(false));
    assert_eq!(
        lines,
        [
            prepared(),
            activated(),
            cut_over(SEEN),
            deferred(SEEN),
            format!(
                "FAIL switched/verify: still deferring 1s after the cutover, with the next try past the 2500s deadline: exit 75 not_ready after 2 looks: serves read-only: its cache has not taken the write role yet; {SEEN}"
            ),
            reactivated(),
            rolled_back(),
        ]
    );
}

/// Asserts that a look of the observer that fails while the check waits to ask a verify again ends
/// the update with the failed read, in the words of the verify.
#[test]
fn a_look_that_fails_while_a_verify_is_waited_for_ends_the_update() {
    let mut model = Model::fixed();
    model.verify_defers = 1;
    model.defer_retry = Some(5);
    let path = tree().nth_path(6).to_owned();
    let (done, lines) = started(&mut model, FsJob::Absent, |run| {
        // The setup read file 0 (the 0th read); the looks of the steps read 1 to 6.
        run.host.read_fails_from = Some(7);
        run.update(None, Plan::Whole)
    });
    assert_eq!(
        done.unwrap_err(),
        format!(
            "verify: a read of {TREE_AT}/{path} through the mount failed during verify (/readyz 200: a dead mount behind a ready node): {TREE_AT}/{path}: Input/output error (os error 5)"
        )
    );
    assert_eq!(
        lines,
        [prepared(), activated(), cut_over(SEEN), deferred(SEEN)]
    );
}

/// Asserts that a cleanup that fails is run again, up to the manifest's retries after the first
/// run, and that the update has succeeded when a run passes and has not when none does.
#[test]
fn a_cleanup_that_fails_is_run_again_up_to_its_retries() {
    let mut model = Model::fixed();
    model.cleanup_fails = 2;
    let (done, lines) = started(&mut model, FsJob::Absent, |run| {
        run.update(None, Plan::Whole)
    });
    assert_eq!(done, Ok(true));
    assert_eq!(lines[4..], [not_cleaned(), not_cleaned(), cleaned()]);

    let mut model = Model::fixed();
    model.cleanup_fails = 10;
    let (done, lines) = started(&mut model, FsJob::Absent, |run| {
        run.update(None, Plan::Whole)
    });
    assert_eq!(done, Ok(false));
    assert_eq!(
        lines[4..],
        [not_cleaned(), not_cleaned(), not_cleaned(), not_cleaned()]
    );
    assert_eq!(model.cleanup_fails, 6);
}

/// Asserts that an update to the end of the verify stops there, and that one whose process is
/// stopped before the cutover prints a line for the stop, has the cutover replace the stopped
/// process (no read is required while it holds the mount), and reads again after it.
#[test]
fn an_update_goes_as_far_as_its_plan_says() {
    let mut model = Model::fixed();
    let (done, lines) = started(&mut model, FsJob::Absent, |run| {
        run.update(None, Plan::UntilVerified)
    });
    assert_eq!(done, Ok(true));
    assert_eq!(
        lines,
        [prepared(), activated(), cut_over(SEEN), verified(SEEN)]
    );
    assert_eq!(model.steps.len(), 3);

    let mut model = Model::fixed();
    let (answered, lines) = started(&mut model, FsJob::Absent, |run| {
        let pid = run.node_pid().unwrap();
        let done = run.update(None, Plan::StoppedBeforeCutover);
        (done, pid, run.stopped, run.watch.required)
    });
    let (done, pid, stopped, required) = answered;
    assert_eq!(done, Ok(true));
    assert_eq!(
        lines,
        [
            prepared(),
            activated(),
            format!(
                "PASS switched/stop: system/tierstore's process {pid} stopped with SIGSTOP: it holds the mount until it is ended"
            ),
            cut_over("no reads through the mount, /readyz 200 2 times"),
            format!(
                "PASS switched/tree again: the tree placed again through the process that replaced the stopped one, and read at {TREE_AGAIN}"
            ),
            verified(SEEN),
            cleaned(),
        ]
    );
    assert_eq!(stopped, Some(pid));
    assert!(required);
    assert_eq!(model.process(pid), (false, false));
    assert_ne!(model.node_pid(), Some(pid));
}

/// Asserts that the tree the observer held through the stopped process is not read after the
/// process is replaced (it is lost with it: its read would fail with a stale handle), and that the
/// tree placed again is read at each look, and that a tree that cannot be placed again ends the
/// update naming the step.
#[test]
fn the_tree_is_placed_again_through_the_process_that_replaced_a_stopped_one() {
    let mut model = Model::fixed();
    let (answered, _) = started(&mut model, FsJob::Absent, |run| {
        let pid = run.node_pid().unwrap();
        run.stop_node().unwrap();
        run.step(Step::Cutover).unwrap();
        // The tree placed through the stopped process is read through its old directory.
        let lost = run
            .host
            .read_one(&tree(), 0, Path::new(TREE_AT), Duration::from_secs(1));
        let said = run.place_again().unwrap();
        (pid, lost, said, run.watch.held().map(|(_, dir)| dir))
    });
    let (pid, lost, said, held) = answered;
    assert_ne!(model.node_pid(), Some(pid));
    assert_eq!(
        lost.unwrap_err(),
        format!(
            "{TREE_AT}/{}: Stale NFS file handle (os error 70)",
            tree().nth_path(0)
        )
    );
    assert_eq!(
        said,
        format!(
            "the tree placed again through the process that replaced the stopped one, and read at {TREE_AGAIN}"
        )
    );
    assert_eq!(held, Some(PathBuf::from(TREE_AGAIN)));

    let mut model = Model::fixed();
    let (done, lines) = started(&mut model, FsJob::Absent, |run| {
        // The setup's Prepare was the first.
        run.host.fault = Some(Fault::Fails("prepare", 1));
        run.update(None, Plan::StoppedBeforeCutover)
    });
    assert_eq!(
        done.unwrap_err(),
        "tree again: the provider refused js.tierstore-mac-check-2: prepare: injected fault"
    );
    assert_eq!(lines.len(), 4, "{lines:?}");
}

/// Asserts that a prepare the case ran already is not run again, and that one that failed is
/// followed by the rollback alone.
#[test]
fn a_prepare_that_ran_already_is_not_run_again() {
    let mut model = Model::fixed();
    let (done, lines) = started(&mut model, FsJob::Absent, |run| {
        let first = run.step(Step::Prepare).unwrap();
        run.update(Some(first), Plan::Whole)
    });
    assert_eq!(done, Ok(true));
    assert_eq!(
        lines,
        [activated(), cut_over(SEEN), verified(SEEN), cleaned()]
    );
    assert_eq!(model.steps.len(), 4);

    let mut model = Model::fixed();
    model.prepare_fails = true;
    let (done, lines) = started(&mut model, FsJob::Absent, |run| {
        let first = run.step(Step::Prepare).unwrap();
        run.update(Some(first), Plan::Whole)
    });
    assert_eq!(done, Ok(false));
    assert_eq!(
        lines,
        [step_line(
            "PASS",
            "rollback",
            "exit 0 after 2 looks: no update in flight: nothing to roll back",
            SEEN
        )]
    );
}

/// Asserts that a verify whose report says the volume could not be read for want of Full Disk
/// Access fails the case at once, even though it defers, with the step's own words, and that its
/// line is not printed as a pass.
#[test]
fn a_verify_that_could_not_read_the_volume_fails_the_case_at_once() {
    let mut model = Model::new(Hook::ReadsAsRoot);
    let (done, lines) = started(&mut model, FsJob::Absent, |run| {
        run.update(None, Plan::Whole)
    });
    assert_eq!(
        done.unwrap_err(),
        format!(
            "verify: could not read the volume, the step has no Full Disk Access: exit 75 not_ready after 2 looks: the tree could not be read from the NFS front: Operation not permitted (os error 1); {SEEN}"
        )
    );
    assert_eq!(lines, [prepared(), activated(), cut_over(SEEN)]);
}

/// Asserts, each with its whole message, that an installer that fails ends the update at the
/// activation of the candidate (which is then not the installed package) and at the activation of
/// the previous release again, naming that step.
#[test]
fn an_installer_that_fails_ends_the_update_naming_its_step() {
    let mut model = Model::fixed();
    let (answered, lines) = started(&mut model, FsJob::Absent, |run| {
        run.host.fail(
            "/usr/sbin/installer -pkg /job/blackbox-root/update/candidate.pkg",
            "denied\n",
        );
        (run.update(None, Plan::Whole), run.activated)
    });
    assert_eq!(
        answered.0.unwrap_err(),
        "activate: /usr/sbin/installer -pkg /job/blackbox-root/update/candidate.pkg -target / exited Some(1): denied"
    );
    assert!(!answered.1);
    assert_eq!(lines, [prepared()]);

    let mut model = Model::fixed();
    model.verify_fails = true;
    let (answered, lines) = started(&mut model, FsJob::Absent, |run| {
        run.host.fail(
            "/usr/sbin/installer -pkg /job/blackbox-root/update/previous.pkg",
            "denied\n",
        );
        run.update(None, Plan::Whole)
    });
    assert_eq!(
        answered.unwrap_err(),
        "reactivate: /usr/sbin/installer -pkg /job/blackbox-root/update/previous.pkg -target / exited Some(1): denied"
    );
    assert_eq!(
        lines,
        [
            prepared(),
            activated(),
            cut_over(SEEN),
            step_line(
                "FAIL",
                "verify",
                "exit 1 wrong_build after 2 looks: port 9300 is not answered by the staged release",
                SEEN
            ),
        ]
    );
}

/// Asserts that the node's process is the one its job shows, that a job that is not loaded or has
/// no process is named, that stopping it sends it `SIGSTOP`, records it, and stops requiring reads,
/// and that a `kill` that fails or a job that is gone is named, with nothing recorded.
#[test]
fn the_nodes_process_is_found_and_stopped() {
    assert_eq!(
        bare(&mut Model::fixed(), |run| run.node_pid()).unwrap_err(),
        "system/tierstore is not loaded"
    );
    assert_eq!(
        bare(&mut Model::fixed(), |run| run.stop_node()).unwrap_err(),
        "system/tierstore is not loaded"
    );
    let mut model = Model::fixed();
    model.refuses_from = 0;
    model.boot();
    assert_eq!(
        bare(&mut model, |run| run.node_pid()).unwrap_err(),
        "system/tierstore has no process"
    );

    let mut model = Model::fixed();
    let (answered, _) = started(&mut model, FsJob::Absent, |run| {
        let pid = run.node_pid().unwrap();
        let said = run.stop_node().unwrap();
        (pid, said, run.stopped, run.watch.required)
    });
    let (pid, said, stopped, required) = answered;
    assert_eq!(Some(pid), model.node_pid());
    assert_eq!(
        said,
        format!(
            "system/tierstore's process {pid} stopped with SIGSTOP: it holds the mount until it is ended"
        )
    );
    assert_eq!(stopped, Some(pid));
    assert!(!required);
    assert_eq!(model.process(pid), (true, true));

    let mut model = Model::fixed();
    let (answered, _) = started(&mut model, FsJob::Absent, |run| {
        let pid = run.node_pid().unwrap();
        run.host.fail("/bin/kill", "kill: denied\n");
        (pid, run.stop_node(), run.stopped, run.watch.required)
    });
    let (pid, failed, stopped, required) = answered;
    assert_eq!(
        failed.unwrap_err(),
        format!("/bin/kill -STOP {pid} exited Some(1): kill: denied")
    );
    assert_eq!(stopped, None);
    assert!(required);
}
