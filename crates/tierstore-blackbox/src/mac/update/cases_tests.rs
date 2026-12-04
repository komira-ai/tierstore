//! The cases of the update check: what each does from a clean Mac, the lines it prints on a Mac
//! whose hook is right and on the hook of each release of the incidents, what each failing phase
//! says, and that a call that fails fails the case unless the case ignores it.

use super::*;
use crate::mac::update::model::{
    CANDIDATE, CANDIDATE_PKG, Fault, Hook, Model, PREVIOUS, PREVIOUS_PKG, TINY, V0_3_203, inputs,
    run_case,
};
use crate::mac::update::steps::STEP_PREFIX;
use crate::mac::update::{FS_PLIST, INSTALLER, STEP_DIR};

/// The runs on the hook of each release of the incidents.
#[path = "cases_hook_tests.rs"]
mod hook;

const SEEN: &str = "2 reads through the mount, /readyz 200 2 times";
const NO_READS: &str = "no reads through the mount, /readyz 200 2 times";
const TREE_1: &str = "/private/var/tierstore/fs/trees/js.tierstore-mac-check-1/0";
const TREE_2: &str = "/private/var/tierstore/fs/trees/js.tierstore-mac-check-2/0";
const NOTHING: &str = "LOG /usr/local/tierstore/log/tierstore.err.log: nothing";
const TEARDOWN: &str = "the jobs booted out and enabled, the files of the node and of the check removed; the installed package stays";

fn pass(case: &str, step: &str, text: &str) -> String {
    format!("PASS {case}/{step}: {text}")
}

fn fail(case: &str, step: &str, text: &str) -> String {
    format!("FAIL {case}/{step}: {text}")
}

/// The line of the setup of `case`, whose tail is `tail`.
fn set_up(case: &str, tail: &str) -> String {
    pass(
        case,
        "setup",
        &format!("{PREVIOUS} installed and booted in, {CANDIDATE} staged to follow it; {tail}"),
    )
}

/// The setup of a node that serves a mount: its tree is placed and read.
fn set_up_with_mount(case: &str) -> String {
    set_up(
        case,
        &format!(
            "/readyz 200 with its mount listed after 3s; the tree placed and read at {TREE_1}"
        ),
    )
}

fn before(case: &str) -> String {
    pass(
        case,
        "process before",
        "system/tierstore runs as process 101",
    )
}

fn prepared(case: &str, seen: &str) -> String {
    pass(
        case,
        "prepare",
        &format!("exit 0 after 2 looks: prepared the staged release; {seen}"),
    )
}

fn activated(case: &str) -> String {
    pass(
        case,
        "activate",
        &format!("installer -pkg {CANDIDATE_PKG} -target / laid down {CANDIDATE}"),
    )
}

fn reactivated(case: &str) -> String {
    pass(
        case,
        "reactivate",
        &format!("installer -pkg {PREVIOUS_PKG} -target / laid down {PREVIOUS}"),
    )
}

fn cut_over(case: &str, seen: &str) -> String {
    pass(
        case,
        "cutover",
        &format!("exit 0 after 2 looks: swapped to the staged release; {seen}"),
    )
}

fn verified(case: &str, seen: &str) -> String {
    pass(
        case,
        "verify",
        &format!("exit 0 after 2 looks: serves on port 9300; {seen}"),
    )
}

fn cleaned(case: &str, seen: &str) -> String {
    pass(
        case,
        "cleanup",
        &format!("exit 0 after 2 looks: tierstore serves alone; {seen}"),
    )
}

fn torn_down(case: &str) -> String {
    pass(case, "teardown", TEARDOWN)
}

/// Each line as its verdict and its step, as `PASS setup`; a line that is neither a `PASS` nor a
/// `FAIL` as it is.
fn verdicts(lines: &[String]) -> Vec<String> {
    lines
        .iter()
        .map(|line| match line.split_once(": ") {
            Some((head, _)) if head.starts_with("PASS ") || head.starts_with("FAIL ") => {
                let (verdict, named) = head.split_once(' ').unwrap();
                format!("{verdict} {}", named.split_once('/').unwrap().1)
            }
            _ => line.clone(),
        })
        .collect()
}

fn passes(steps: &[&str]) -> Vec<String> {
    steps.iter().map(|step| format!("PASS {step}")).collect()
}

/// Runs `check` on a run of the case `switched` on `model` with nothing set up.
fn bare<T>(model: &mut Model, check: impl FnOnce(&mut Run<'_, Model, Vec<u8>>) -> T) -> T {
    let inputs = inputs(model);
    let mut out = Vec::new();
    let mut run = Run::new(Case::Switched, &inputs, model, &mut out);
    check(&mut run)
}

/// Runs `check` on a run of the case `switched` whose node of the previous release is installed
/// and serving a mount, with the job of the two-process layout as `fs_job` says.
fn started<T>(
    model: &mut Model,
    fs_job: FsJob,
    check: impl FnOnce(&mut Run<'_, Model, Vec<u8>>) -> T,
) -> T {
    let inputs = inputs(model);
    let mut out = Vec::new();
    let mut run = Run::new(Case::Switched, &inputs, model, &mut out);
    let tree = Arc::new(Tree::new("cases", 4, 16).unwrap());
    run.setup(Shape::WithFs, fs_job, tree).unwrap();
    check(&mut run)
}

/// Asserts that every case passes on a Mac whose hook is right, each with the steps of its own in
/// its own order, the teardown last.
#[test]
fn every_case_passes_on_a_hook_that_is_right() {
    let cases = [
        (
            Case::Switched,
            vec![
                "setup",
                "process before",
                "prepare",
                "activate",
                "cutover",
                "verify",
                "cleanup",
                "build",
                "process after",
                "mount",
                "tree",
                "fs job",
                "teardown",
            ],
        ),
        (
            Case::TwoProcess,
            vec![
                "setup",
                "process before",
                "prepare",
                "rollback",
                "untouched",
                "teardown",
            ],
        ),
        (
            Case::NfsLargeTree,
            vec![
                "setup",
                "process before",
                "prepare",
                "activate",
                "cutover",
                "verify",
                "cleanup",
                "build",
                "mount",
                "whole tree",
                "teardown",
            ],
        ),
        (
            Case::StoppedHandOver,
            vec![
                "setup",
                "process before",
                "prepare",
                "activate",
                "stop",
                "cutover",
                "tree again",
                "verify",
                "cleanup",
                "build",
                "hand-over",
                "mount",
                "tree",
                "teardown",
            ],
        ),
        (
            Case::ForcedRollback,
            vec![
                "setup",
                "process before",
                "prepare",
                "activate",
                "cutover",
                "verify",
                "stop",
                "reactivate",
                "rollback",
                "build",
                "hand-over",
                "mount",
                "tree",
                "teardown",
            ],
        ),
    ];
    for (case, steps) in cases {
        let mut model = Model::fixed();
        let (passed, lines) = run_case(&mut model, case);
        assert!(passed, "{case:?}: {lines:#?}");
        assert_eq!(verdicts(&lines), passes(&steps), "{case:?}");
        assert!(!model.loaded("tierstore"), "{case:?}");
        assert!(!model.is_disabled("tierstore-fs"), "{case:?}");
    }
}

/// Asserts every line of the case `switched` on a right hook: the node's process kept through the
/// update and its build the candidate's, the mount listed and its `trees` a directory, a tree
/// placed and read after the update, the job of the two-process layout left disabled and not
/// loaded; and what is left on the Mac: the candidate installed, both of its trees in the
/// upstream, nothing of the check running.
#[test]
fn a_switched_node_keeps_its_process_and_its_disabled_job() {
    let case = "switched";
    let mut model = Model::fixed();
    let (passed, lines) = run_case(&mut model, Case::Switched);
    assert!(passed);
    assert_eq!(
        lines,
        [
            set_up_with_mount(case),
            before(case),
            prepared(case, SEEN),
            activated(case),
            cut_over(case, SEEN),
            verified(case, SEEN),
            cleaned(case, SEEN),
            pass(case, "build", "/metricz names 0.3.101"),
            pass(
                case,
                "process after",
                "system/tierstore runs as process 101, the one it ran as before the update"
            ),
            pass(
                case,
                "mount",
                "/private/var/tierstore/fs is tierstore's mount and /private/var/tierstore/fs/trees is a directory"
            ),
            pass(
                case,
                "tree",
                &format!("a tree placed and read through the mount at {TREE_2}, and released")
            ),
            pass(
                case,
                "fs job",
                "system/tierstore-fs is still disabled and not loaded"
            ),
            torn_down(case),
        ]
    );
    assert_eq!(model.installed(), Some(CANDIDATE));
    assert!(!model.loaded("tierstore-fs"));
    assert_eq!(model.puts.len(), 6);
}

/// Asserts the case `two-process` on a hook that refuses the layout: the refusal passes with the
/// hook's words, the rollback after it passes, the node's process is the same one and serves the
/// previous release, and the candidate's package was never installed; and that the same case on a
/// hook that does not refuse runs the update to its end and reads a tree, also when the hook is
/// 0.3.203's and starts the job of the two-process layout, which is not disabled on this node.
#[test]
fn a_two_process_node_is_refused_or_updated() {
    let case = "two-process";
    let mut model = Model::fixed();
    let (passed, lines) = run_case(&mut model, Case::TwoProcess);
    assert!(passed);
    assert_eq!(
        lines,
        [
            set_up(case, "/readyz 200 after 3s"),
            before(case),
            pass(
                case,
                "prepare",
                &format!(
                    "refused, nothing started or stopped: exit 1 mode_unsupported after 2 looks: the file has a mount-provider interface and no fs interface: the two-process layout; nothing was stopped; {NO_READS}"
                )
            ),
            pass(
                case,
                "rollback",
                &format!(
                    "exit 0 after 2 looks: no update in flight: nothing to roll back; {NO_READS}"
                )
            ),
            pass(
                case,
                "untouched",
                "system/tierstore runs as process 101, the one it ran as before the update; /metricz names 0.3.100"
            ),
            torn_down(case),
        ]
    );
    assert_eq!(model.ran_of(INSTALLER).len(), 1);
    assert_eq!(model.installed(), Some(PREVIOUS));

    let updated = [
        set_up(case, "/readyz 200 after 3s"),
        before(case),
        prepared(case, NO_READS),
        activated(case),
        cut_over(case, NO_READS),
        verified(case, NO_READS),
        cleaned(case, NO_READS),
        pass(
            case,
            "tree",
            &format!("a tree placed and read through the mount at {TREE_1}, and released"),
        ),
        torn_down(case),
    ];
    let mut model = Model::fixed();
    model.refuses_two_process = false;
    let (passed, lines) = run_case(&mut model, Case::TwoProcess);
    assert!(passed);
    assert_eq!(lines, updated);

    let mut model = Model::new(Hook::BootsFsJob);
    model.set_manifest(V0_3_203);
    model.refuses_two_process = false;
    let (passed, lines) = run_case(&mut model, Case::TwoProcess);
    assert!(passed);
    assert_eq!(lines, updated);
}

/// Asserts that a prepare of a node of the two-process layout that fails otherwise than by refusing
/// the layout fails the case at once, followed by the rollback, and that a refusal whose rollback
/// fails fails it too; each with the node's log, which is nothing, and the teardown.
#[test]
fn a_two_process_prepare_that_fails_or_a_rollback_that_fails_fails_the_case() {
    let case = "two-process";
    let mut model = Model::fixed();
    model.prepare_fails = true;
    let (passed, lines) = run_case(&mut model, Case::TwoProcess);
    assert!(!passed);
    assert_eq!(
        lines,
        [
            set_up(case, "/readyz 200 after 3s"),
            before(case),
            fail(
                case,
                "prepare",
                &format!(
                    "exit 1 config_missing after 2 looks: there is no configuration file; {NO_READS}"
                )
            ),
            pass(
                case,
                "rollback",
                &format!(
                    "exit 0 after 2 looks: no update in flight: nothing to roll back; {NO_READS}"
                )
            ),
            NOTHING.to_owned(),
            torn_down(case),
        ]
    );

    let mut model = Model::fixed();
    model.rollback_fails = true;
    let (passed, lines) = run_case(&mut model, Case::TwoProcess);
    assert!(!passed);
    assert_eq!(
        verdicts(&lines),
        [
            "PASS setup",
            "PASS process before",
            "PASS prepare",
            "FAIL rollback",
            NOTHING,
            "PASS teardown",
        ]
    );
    assert_eq!(
        lines[3],
        fail(
            case,
            "rollback",
            &format!("exit 1 host_failed after 2 looks: the rollback could not run; {NO_READS}")
        )
    );
}

/// Asserts, each with its whole line, what a phase after the update says when the node is not as it
/// must be: a mount whose `trees` is not a directory, a release that is not answered, a tree that
/// cannot be read (placed after the update, or whole, in the large tree), and a node that serves
/// another build than the previous release after a rollback.
#[test]
fn what_is_wrong_after_the_update_is_named_by_its_phase() {
    let mut model = Model::fixed();
    model.trees_dir = false;
    let (passed, lines) = run_case(&mut model, Case::Switched);
    assert!(!passed);
    assert_eq!(
        lines[9],
        fail(
            "switched",
            "mount",
            "at /private/var/tierstore/fs: tierstore's mount; /private/var/tierstore/fs/trees is a directory: false"
        )
    );
    assert_eq!(lines[10], NOTHING);

    let mut model = Model::fixed();
    model.release_fails = true;
    let (passed, lines) = run_case(&mut model, Case::Switched);
    assert!(!passed);
    assert_eq!(
        lines[10],
        fail(
            "switched",
            "tree",
            "the Release of js.tierstore-mac-check-2: not now (no answer within 5s)"
        )
    );

    let mut model = Model::fixed();
    model.read_tree_error = Some("boom".to_owned());
    let (passed, lines) = run_case(&mut model, Case::Switched);
    assert!(!passed);
    assert_eq!(
        lines[10],
        fail("switched", "tree", &format!("the tree at {TREE_2}: boom"))
    );

    let mut model = Model::fixed();
    model.read_tree_error = Some("boom".to_owned());
    let (passed, lines) = run_case(&mut model, Case::NfsLargeTree);
    assert!(!passed);
    assert_eq!(
        lines[9],
        fail(
            "nfs-large-tree",
            "whole tree",
            &format!("the tree at {TREE_1}: boom")
        )
    );

    // Both releases name the same version, so the previous one after the rollback is not served.
    let mut model = Model::fixed();
    model.version_says = Some("tierstore 0.3.101+000000000101\n".to_owned());
    let (passed, lines) = run_case(&mut model, Case::ForcedRollback);
    assert!(!passed);
    assert_eq!(
        lines[9],
        fail(
            "forced-rollback",
            "build",
            "/metricz (200) does not name 0.3.101: tierstore_build_info{version=\"0.3.100\",commit=\"000000000100\"} 1"
        )
    );
}

/// Asserts that the job of the two-process layout left as the switch left it is found, and that
/// one enabled, and one enabled and loaded, are each named with both of what the check looked at.
#[test]
fn the_job_of_the_two_process_layout_is_found_disabled_or_not() {
    let mut model = Model::fixed();
    let answers = started(&mut model, FsJob::Disabled, |run| {
        let left = run.fs_job_left();
        run.host
            .run(launchctl::LAUNCHCTL, &["enable", "system/tierstore-fs"])
            .unwrap();
        let enabled = run.fs_job_left();
        run.host
            .run(launchctl::LAUNCHCTL, &["bootstrap", "system", FS_PLIST])
            .unwrap();
        (left, enabled, run.fs_job_left())
    });
    assert_eq!(
        answers.0.unwrap(),
        "system/tierstore-fs is still disabled and not loaded"
    );
    assert_eq!(
        answers.1.unwrap_err(),
        "system/tierstore-fs is disabled: false, loaded: false"
    );
    assert_eq!(
        answers.2.unwrap_err(),
        "system/tierstore-fs is disabled: false, loaded: true"
    );
}

/// Asserts that a phase that needs what the case has not made says so: no tree is held for the
/// whole read, and no process was stopped for the hand-over.
#[test]
fn what_a_case_has_not_made_is_named() {
    let (whole, handed) = bare(&mut Model::fixed(), |run| {
        (run.whole_tree(), run.handed_over())
    });
    assert_eq!(whole.unwrap_err(), "no tree is held");
    assert_eq!(handed.unwrap_err(), "no process was stopped");
}

/// Asserts that a tree whose shape is out of bounds ends the case before it touches the Mac, in the
/// small and the large trees, naming the tree and the bounds, with the node's log and a teardown
/// that passes.
#[test]
fn a_tree_that_cannot_be_made_ends_the_case_before_the_setup() {
    for (case, sizes, tree) in [
        (
            Case::Switched,
            Sizes { files: 0, ..TINY },
            "the tree switched",
        ),
        (
            Case::NfsLargeTree,
            Sizes {
                large_files: 0,
                ..TINY
            },
            "the tree nfs-large-tree",
        ),
    ] {
        let mut model = Model::fixed();
        let inputs = inputs(&model);
        let mut out = Vec::new();
        let passed = execute(case, sizes, &inputs, &mut model, &mut out).is_ok();
        assert!(!passed);
        let lines: Vec<String> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        let name = case.name();
        assert_eq!(
            lines,
            [
                fail(
                    name,
                    "setup",
                    &format!(
                        "{tree}: a tree of 0 files of 16 bytes: 1 to 1000000 files of at least 8 bytes"
                    )
                ),
                NOTHING.to_owned(),
                torn_down(name),
            ]
        );
        assert!(model.ran_of(INSTALLER).is_empty());
    }
}

/// Asserts that a case that failed prints the last 20 lines of the node's standard error, each
/// as `LOG <line>` before the teardown, and says there is nothing when the log is empty, when
/// `tail` fails and when it cannot be run.
#[test]
fn a_failed_case_prints_the_end_of_the_nodes_log() {
    let mut model = Model::fixed();
    model.prepare_fails = true;
    model.log = (1..=25).map(|n| format!("log line {n}")).collect();
    let (passed, lines) = run_case(&mut model, Case::Switched);
    assert!(!passed);
    let logged: Vec<String> = lines
        .iter()
        .filter(|line| line.starts_with("LOG "))
        .cloned()
        .collect();
    let expected: Vec<String> = (6..=25).map(|n| format!("LOG log line {n}")).collect();
    assert_eq!(logged, expected);
    assert_eq!(lines.last(), Some(&torn_down("switched")));
    assert_eq!(model.ran_of(TAIL), [format!("{TAIL} -n 20 {ERR_LOG}")]);

    let mut model = Model::fixed();
    model.prepare_fails = true;
    model.log = vec!["not shown".to_owned()];
    model.fail(TAIL, "tail: no such file\n");
    let (_, lines) = run_case(&mut model, Case::Switched);
    assert!(lines.contains(&NOTHING.to_owned()), "{lines:#?}");
    assert!(!lines.iter().any(|line| line.contains("not shown")));

    let mut model = Model::fixed();
    model.prepare_fails = true;
    model.unstartable.push(TAIL.to_owned());
    let (_, lines) = run_case(&mut model, Case::Switched);
    assert!(lines.contains(&NOTHING.to_owned()), "{lines:#?}");
}

/// Asserts that a teardown that fails fails a case that passed, with the reason, and fails a case
/// that failed as well: a node that stays loaded after its bootout, and a mount that cannot be
/// unmounted (which fails the setup too).
#[test]
fn a_teardown_that_fails_fails_the_case() {
    let case = "switched";
    let mut model = Model::fixed();
    model.fail("/bin/launchctl bootout system/tierstore", "denied\n");
    let (passed, lines) = run_case(&mut model, Case::Switched);
    assert!(!passed);
    let mut expected = passes(&[
        "setup",
        "process before",
        "prepare",
        "activate",
        "cutover",
        "verify",
        "cleanup",
        "build",
        "process after",
        "mount",
        "tree",
        "fs job",
    ]);
    expected.push("FAIL teardown".to_owned());
    assert_eq!(verdicts(&lines), expected);
    assert_eq!(
        lines.last(),
        Some(&fail(
            case,
            "teardown",
            "system/tierstore is still loaded after its bootout"
        ))
    );

    let umount = "/sbin/umount -f /private/var/tierstore/fs exited Some(1): umount: busy";
    let mut model = Model::fixed();
    model.stale_mount = true;
    model.fail("/sbin/umount", "umount: busy\n");
    let (passed, lines) = run_case(&mut model, Case::Switched);
    assert!(!passed);
    assert_eq!(
        lines,
        [
            fail(case, "setup", umount),
            NOTHING.to_owned(),
            fail(case, "teardown", umount),
        ]
    );
}

/// Asserts that each case's name is the one `--case` takes, and that the cases run in the order
/// of [`Case::ALL`], which holds each once.
#[test]
fn a_case_is_named_as_its_flag_names_it() {
    assert_eq!(Case::value_variants(), Case::ALL);
    for case in Case::ALL {
        assert_eq!(
            case.to_possible_value().unwrap().get_name(),
            case.name(),
            "{case:?}"
        );
    }
}

/// Asserts the sizes of the trees a run reads: sixteen files of 4096 bytes, and 2048 files of
/// 64 KiB for the large one.
#[test]
fn the_trees_of_a_run_have_the_sizes_the_cases_name() {
    assert_eq!(
        Sizes::default(),
        Sizes {
            files: 16,
            file_bytes: 4096,
            large_files: 2048,
            large_file_bytes: 65536,
        }
    );
}

/// The start of the path of a step's job below the directory of the steps.
fn steps_dir() -> String {
    format!("{STEP_DIR}/{STEP_PREFIX}")
}

/// Whether a case can pass though the call `what` failed (`exits`: the program exited 1 instead
/// of the call answering an error): the check ignores its failure, or it is no more than a look
/// that finds nothing.
fn survivable(what: &str, exits: bool) -> bool {
    let steps = steps_dir();
    let ignored = [
        "run /bin/launchctl bootout ".to_owned(),
        "run /bin/kill -CONT ".to_owned(),
        format!("remove {steps}"),
        format!("read {steps}"),
        format!("get {FRONT} /readyz"),
    ];
    let looked = exits && what.starts_with("run /bin/kill -0 ");
    looked
        || ignored
            .iter()
            .any(|prefix| what.starts_with(prefix.as_str()))
}

/// Asserts that each call of each method of a case, failing in turn (and each program it runs
/// exiting 1 in turn), fails the case, but for the calls the case ignores: a bootout, the `SIGCONT`
/// of the teardown, a look at `/readyz`, the removal of a step's directory, the read of a step's
/// output, and the `kill -0` that asks whether a process is there; and that the refusal of a
/// layout, which is known by the report of its prepare, does not pass without it.
#[test]
fn a_call_that_fails_fails_the_case_unless_the_case_ignores_it() {
    let configs = [
        (Case::Switched, true),
        (Case::TwoProcess, true),
        (Case::TwoProcess, false),
        (Case::NfsLargeTree, true),
        (Case::StoppedHandOver, true),
        (Case::ForcedRollback, true),
    ];
    for (case, refuses) in configs {
        let refusal = case == Case::TwoProcess && refuses;
        let mut model = Model::fixed();
        model.refuses_two_process = refuses;
        let (passed, lines) = run_case(&mut model, case);
        assert!(passed, "{case:?}: {lines:#?}");
        let calls = model.calls();
        let mut faults = Vec::new();
        for (method, count) in &calls {
            for n in 0..*count {
                faults.push((Fault::Fails(*method, n), false));
            }
        }
        for n in 0..calls["run"] {
            faults.push((Fault::Exits(n), true));
        }
        for (fault, exits) in faults {
            let mut model = Model::fixed();
            model.refuses_two_process = refuses;
            model.fault = Some(fault);
            let (passed, _) = run_case(&mut model, case);
            let what = model.fired().expect("the call to fail is reached");
            if refusal && what.starts_with(&format!("read {}prepare.", steps_dir())) {
                assert!(!passed, "the refusal passes without its report");
            } else {
                assert!(
                    !passed || survivable(what, exits),
                    "{case:?} passes though {what} failed"
                );
            }
        }
    }
}
