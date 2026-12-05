//! One run of a case: the lines it prints, the programs it runs and the phases it ends on.

use super::*;
use crate::mac::update::MOUNT_LISTING;
use crate::mac::update::model::{Model, inputs};

/// Runs `check` on a run of the case `switched` on `model`: what it answered, and the lines the
/// run printed.
fn with_run<T>(
    model: &mut Model,
    check: impl FnOnce(&mut Run<'_, Model, Vec<u8>>) -> T,
) -> (T, String) {
    let inputs = inputs(model);
    let mut out = Vec::new();
    let answered = {
        let mut run = Run::new(Case::Switched, &inputs, model, &mut out);
        check(&mut run)
    };
    (answered, String::from_utf8(out).unwrap())
}

/// Asserts that a line is the verdict, the case, the step and the text, and that a message is a
/// reason to stop.
#[test]
fn a_line_names_its_verdict_case_step_and_text() {
    let (_, out) = with_run(&mut Model::fixed(), |run| {
        run.pass("setup", "a text");
        run.fail("cutover", "another");
        run.say("PASS", "verify", "third");
    });
    assert_eq!(
        out,
        "PASS switched/setup: a text\nFAIL switched/cutover: another\nPASS switched/verify: third\n"
    );
    assert_eq!(
        Stop::from("why".to_owned()),
        Stop::Because("why".to_owned())
    );
}

/// Asserts that a program's standard output is what a run of it answers, and that one that exits
/// other than 0, or that cannot be started, is named with its arguments, its status and its error.
#[test]
fn a_program_that_fails_is_named_with_its_status_and_error() {
    let mut model = Model::fixed();
    model.fail("/bin/chmod -R", "chmod: nope\n");
    model.unstartable.push("/bin/cp".to_owned());
    let (answers, _) = with_run(&mut model, |run| {
        (
            run.must(MOUNT_LISTING, &[]),
            run.must("/bin/chmod", &["-R", "go-w", "/x"]),
            run.must("/bin/cp", &["a", "b"]),
        )
    });
    let (listing, chmod, cp) = answers;
    assert!(listing.unwrap().starts_with("/dev/disk3s1s1 on / "));
    assert_eq!(
        chmod.unwrap_err(),
        "/bin/chmod -R go-w /x exited Some(1): chmod: nope"
    );
    assert_eq!(cp.unwrap_err(), "/bin/cp could not be started");
}

/// Asserts that a phase that passes prints its line and goes on, and that one that fails prints
/// nothing and stops the case with its name and the reason.
#[test]
fn a_phase_prints_its_line_or_stops_the_case() {
    let (stopped, out) = with_run(&mut Model::fixed(), |run| {
        run.phase("one", |_| Ok("said".to_owned())).unwrap();
        run.phase("two", |_| Err("because".to_owned()))
    });
    assert_eq!(out, "PASS switched/one: said\n");
    assert_eq!(stopped, Err(Stop::Because("two: because".to_owned())));
}

/// Asserts that what a case has not made yet is missing, with the words that say so.
#[test]
fn what_a_case_has_not_made_is_missing() {
    let (answers, _) = with_run(&mut Model::fixed(), |run| {
        (run.layout(), run.staged(), run.held().err())
    });
    assert_eq!(answers.0.unwrap_err(), "the node has no file");
    assert_eq!(answers.1.unwrap_err(), "nothing is staged");
    assert_eq!(answers.2.as_deref(), Some("no tree is held"));
}

/// Asserts that the tree the observer holds, and where it is mounted, is what a run gives back.
#[test]
fn the_tree_the_observer_holds_is_given_back() {
    let (held, _) = with_run(&mut Model::fixed(), |run| {
        let tree = Arc::new(Tree::new("run", 3, 16).unwrap());
        run.watch.hold(Arc::clone(&tree), PathBuf::from("/m/t"));
        (
            tree.key().to_owned(),
            run.held().map(|(held, dir)| (held.key().to_owned(), dir)),
        )
    });
    assert_eq!(held.1.unwrap(), (held.0, PathBuf::from("/m/t")));
}
