//! The update hook of each release of the incidents on the cases it failed on, and the variants of
//! those runs: what each prints, which step fails and with which words, and what the rollback and
//! the teardown leave.

use super::*;
use crate::mac::update::model::{V0_3_212, V0_3_224};

/// How the cutover and the rollback of 0.3.203 end when the job of the two-process layout is
/// disabled.
const UNIT_FAILED: &str = "exit 1 unit_failed after 2 looks: launchctl bootstrap system /Library/LaunchDaemons/tierstore-fs.plist exited 5: Bootstrap failed: 5: Input/output error";

/// How the cutover and the rollback of 0.3.224 end on a process that is stopped.
const HANGS: &str = "exit 1 not_ready after 1001 looks: port 9300 does not answer /readyz; no reads through the mount, /readyz no answer 1001 times";

/// Asserts the red run of the update hook of 0.3.203 on a node served by one process
/// whose job of the two-process layout is disabled: the cutover fails with `unit_failed` naming
/// the `launchctl bootstrap` that exited 5, the previous package is activated again, the rollback
/// fails the same way, and the case fails with the node's log.
#[test]
fn the_hook_of_0_3_203_fails_the_switched_node_in_its_cutover() {
    let case = "switched";
    let mut model = Model::new(Hook::BootsFsJob);
    model.set_manifest(V0_3_203);
    let (passed, lines) = run_case(&mut model, Case::Switched);
    assert!(!passed);
    assert_eq!(
        lines,
        [
            set_up_with_mount(case),
            before(case),
            prepared(case, SEEN),
            activated(case),
            fail(case, "cutover", &format!("{UNIT_FAILED}; {SEEN}")),
            reactivated(case),
            fail(case, "rollback", &format!("{UNIT_FAILED}; {SEEN}")),
            NOTHING.to_owned(),
            torn_down(case),
        ]
    );
    assert_eq!(model.installed(), Some(PREVIOUS));
}

/// Asserts the red run of the update hook of 0.3.212 that reads the volume from its
/// step: the verify defers with `Operation not permitted` and the case fails at once with the
/// words that say the step has no Full Disk Access, not as a pass, and without a rollback.
#[test]
fn the_hook_of_0_3_212_fails_the_large_tree_in_its_verify() {
    let case = "nfs-large-tree";
    let mut model = Model::new(Hook::ReadsAsRoot);
    model.set_manifest(V0_3_212);
    let (passed, lines) = run_case(&mut model, Case::NfsLargeTree);
    assert!(!passed);
    assert_eq!(
        lines,
        [
            set_up_with_mount(case),
            before(case),
            prepared(case, SEEN),
            activated(case),
            cut_over(case, SEEN),
            fail(
                case,
                "verify",
                &format!(
                    "could not read the volume, the step has no Full Disk Access: exit 75 not_ready after 2 looks: the tree could not be read from the NFS front: Operation not permitted (os error 1); {SEEN}"
                )
            ),
            NOTHING.to_owned(),
            torn_down(case),
        ]
    );
}

/// Asserts the red runs of the update hook of 0.3.224 that signals a process that is
/// stopped: the cutover of a process stopped before it, and the rollback of a process stopped after
/// the verify, each look 1001 times at a node that does not answer, with no read required, and fail
/// with `not_ready`; the stopped process is let go on by the teardown.
#[test]
fn the_hook_of_0_3_224_hangs_on_a_stopped_process() {
    let case = "stopped-hand-over";
    let mut model = Model::new(Hook::SignalsStopped);
    model.set_manifest(V0_3_224);
    let (passed, lines) = run_case(&mut model, Case::StoppedHandOver);
    assert!(!passed);
    assert_eq!(
        lines,
        [
            set_up_with_mount(case),
            before(case),
            prepared(case, SEEN),
            activated(case),
            pass(
                case,
                "stop",
                "system/tierstore's process 101 stopped with SIGSTOP: it holds the mount until it is ended"
            ),
            fail(case, "cutover", HANGS),
            reactivated(case),
            fail(case, "rollback", HANGS),
            NOTHING.to_owned(),
            torn_down(case),
        ]
    );
    assert_eq!(
        model.ran_of(KILL).last().map(String::as_str),
        Some("/bin/kill -CONT 101")
    );

    let case = "forced-rollback";
    let mut model = Model::new(Hook::SignalsStopped);
    model.set_manifest(V0_3_224);
    let (passed, lines) = run_case(&mut model, Case::ForcedRollback);
    assert!(!passed);
    assert_eq!(
        lines,
        [
            set_up_with_mount(case),
            before(case),
            prepared(case, SEEN),
            activated(case),
            cut_over(case, SEEN),
            verified(case, SEEN),
            pass(
                case,
                "stop",
                "system/tierstore's process 101 stopped with SIGSTOP: it holds the mount until it is ended"
            ),
            reactivated(case),
            fail(case, "rollback", HANGS),
            NOTHING.to_owned(),
            torn_down(case),
        ]
    );
}

/// Asserts that the hook of 0.3.203, run with a manifest that no longer names the job of the
/// two-process layout, leaves a switched node alone: the case passes and the disabled job is not
/// loaded.
#[test]
fn the_hook_of_0_3_203_passes_a_switched_node_when_its_manifest_names_no_job() {
    let mut model = Model::new(Hook::BootsFsJob);
    let (passed, lines) = run_case(&mut model, Case::Switched);
    assert!(passed, "{lines:#?}");
    assert_eq!(lines.len(), 13);
    assert!(!model.loaded("tierstore-fs"));
}

/// Asserts that the rollback of the hook of 0.3.224 goes through on a node that is not stopped
/// (the verify failed): it is a stopped process it hangs on, and the previous release is restored.
#[test]
fn the_hook_of_0_3_224_rolls_back_a_node_that_is_not_stopped() {
    let case = "switched";
    let mut model = Model::new(Hook::SignalsStopped);
    model.set_manifest(V0_3_224);
    model.verify_fails = true;
    let (passed, lines) = run_case(&mut model, Case::Switched);
    assert!(!passed);
    assert_eq!(
        lines,
        [
            set_up_with_mount(case),
            before(case),
            prepared(case, SEEN),
            activated(case),
            cut_over(case, SEEN),
            fail(
                case,
                "verify",
                &format!(
                    "exit 1 wrong_build after 2 looks: port 9300 is not answered by the staged release; {SEEN}"
                )
            ),
            reactivated(case),
            pass(
                case,
                "rollback",
                &format!("exit 0 after 2 looks: rolled back; {SEEN}")
            ),
            NOTHING.to_owned(),
            torn_down(case),
        ]
    );
    assert_eq!(model.installed(), Some(PREVIOUS));
}

/// Asserts that the rollback of the hook of 0.3.203 boots the job of the two-process layout out and
/// in again, as its cutover does, and that this passes when the job is not disabled: a node of that
/// layout whose verify fails is rolled back, and the case fails at the verify.
#[test]
fn the_hook_of_0_3_203_rolls_back_a_node_whose_old_job_is_not_disabled() {
    let case = "two-process";
    let mut model = Model::new(Hook::BootsFsJob);
    model.set_manifest(V0_3_203);
    model.refuses_two_process = false;
    model.verify_fails = true;
    let (passed, lines) = run_case(&mut model, Case::TwoProcess);
    assert!(!passed);
    assert_eq!(
        lines,
        [
            set_up(case, "/readyz 200 after 3s"),
            before(case),
            prepared(case, NO_READS),
            activated(case),
            cut_over(case, NO_READS),
            fail(
                case,
                "verify",
                &format!(
                    "exit 1 wrong_build after 2 looks: port 9300 is not answered by the staged release; {NO_READS}"
                )
            ),
            reactivated(case),
            pass(
                case,
                "rollback",
                &format!("exit 0 after 2 looks: rolled back; {NO_READS}")
            ),
            NOTHING.to_owned(),
            torn_down(case),
        ]
    );
}

/// Asserts that a node whose process, after a cutover that restarts it, exits 2 is found at the
/// first look of the cutover: the case fails there with the words that say a started job exits 2,
/// and no rollback follows.
#[test]
fn a_node_that_exits_2_after_a_restart_fails_the_look_of_the_cutover() {
    let case = "switched";
    let mut model = Model::fixed();
    model.restarts = true;
    model.refuses_from = 1;
    let (passed, lines) = run_case(&mut model, Case::Switched);
    assert!(!passed);
    assert_eq!(
        lines,
        [
            set_up_with_mount(case),
            before(case),
            prepared(case, SEEN),
            activated(case),
            fail(
                case,
                "cutover",
                "a started job exits 2: system/tierstore has no process and its last exit code is 2, at a look during cutover (/readyz no answer)"
            ),
            NOTHING.to_owned(),
            torn_down(case),
        ]
    );
}

/// Asserts that a cutover that restarts the node fails the case `switched` in `process after`,
/// naming the process it ran as before, and that the cutover of a stopped process that replaces it
/// with another passes the hand-over only when the stopped process is gone: one that is left
/// fails it, naming it.
#[test]
fn a_restart_or_a_process_that_is_left_fails_the_hand_over() {
    let mut model = Model::fixed();
    model.restarts = true;
    let (passed, lines) = run_case(&mut model, Case::Switched);
    assert!(!passed);
    assert_eq!(
        verdicts(&lines),
        [
            "PASS setup",
            "PASS process before",
            "PASS prepare",
            "PASS activate",
            "PASS cutover",
            "PASS verify",
            "PASS cleanup",
            "PASS build",
            "FAIL process after",
            NOTHING,
            "PASS teardown",
        ]
    );
    assert!(
        lines[8].starts_with("FAIL switched/process after: system/tierstore runs as process "),
        "{}",
        lines[8]
    );
    assert!(
        lines[8]
            .ends_with(", and ran as process 101 before the update: a hand-over keeps its process"),
        "{}",
        lines[8]
    );

    let mut model = Model::fixed();
    model.survivors = true;
    let (passed, lines) = run_case(&mut model, Case::StoppedHandOver);
    assert!(!passed);
    assert_eq!(
        verdicts(&lines)[10..],
        ["FAIL hand-over", NOTHING, "PASS teardown"]
    );
    assert!(
        lines[10]
            .starts_with("FAIL stopped-hand-over/hand-over: system/tierstore runs as process "),
        "{}",
        lines[10]
    );
    assert!(
        lines[10].ends_with("; the process 101 that was stopped is still there: true"),
        "{}",
        lines[10]
    );
}
