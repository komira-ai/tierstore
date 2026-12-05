//! The observer: what a look asks and reads, what it counts, and what fails the case.

use super::*;
use crate::mac::update::KILL;
use crate::mac::update::model::Model;

const DIR: &str = "/private/var/tierstore/fs/trees/w/0";

fn tree() -> Arc<Tree> {
    Arc::new(Tree::new("watch", 3, 16).unwrap())
}

/// A Mac whose node has started and answers.
fn serving() -> Model {
    let mut model = Model::fixed();
    model.boot();
    model.pause(Duration::from_secs(3));
    model
}

/// An observer that holds the tree at [`DIR`].
fn holding() -> Watch {
    let mut watch = Watch::new();
    watch.hold(tree(), PathBuf::from(DIR));
    watch
}

/// Asserts how a count and its noun are said, for none, one and many.
#[test]
fn a_count_says_its_noun_once_or_many() {
    assert_eq!(count(0, "read"), "0 reads");
    assert_eq!(count(1, "look"), "1 look");
    assert_eq!(count(2, "read"), "2 reads");
}

/// Asserts that each look reads the next file of the tree held, that the summary counts the
/// reads and the answers of `/readyz`, and that the counts begin again after it.
#[test]
fn each_look_reads_the_next_file_and_the_summary_counts_them() {
    let mut model = serving();
    let mut watch = holding();
    for _ in 0..4 {
        watch.look(&mut model, "cutover").unwrap();
    }
    assert_eq!(model.reads_of, [0, 1, 2, 3]);
    assert_eq!(
        watch.summary(),
        "4 reads through the mount, /readyz 200 4 times"
    );
    assert_eq!(
        watch.summary(),
        "no reads through the mount, no /readyz asked"
    );
    watch.look(&mut model, "verify").unwrap();
    assert_eq!(
        watch.summary(),
        "1 read through the mount, /readyz 200 once"
    );
    let (held, at) = watch.held().unwrap();
    assert_eq!(at, PathBuf::from(DIR));
    assert_eq!(held.key(), tree().key());
}

/// Asserts that an observer that holds no tree reads nothing and holds none to give back, and
/// that a node that is not ready answers `/readyz` 503, which is counted as it answered.
#[test]
fn a_look_with_no_tree_held_reads_nothing() {
    let mut model = Model::fixed();
    model.boot();
    let mut watch = Watch::new();
    assert!(watch.held().is_none());
    watch.look(&mut model, "setup").unwrap();
    assert_eq!(
        watch.summary(),
        "no reads through the mount, /readyz 503 once"
    );
    assert!(model.reads_of.is_empty());
}

/// Asserts that a read that fails fails the look at once, naming the file, the step and the
/// `/readyz` answer, and that a node that answered 200 is called a dead mount behind a ready node.
#[test]
fn a_read_that_fails_fails_the_look_behind_a_ready_node() {
    let mut model = serving();
    model.read_fails_from = Some(1);
    let mut watch = holding();
    watch.look(&mut model, "cutover").unwrap();
    let said = watch.look(&mut model, "cutover").unwrap_err();
    assert_eq!(
        said,
        format!(
            "a read of {DIR}/d0000/f0000001 through the mount failed during cutover (/readyz 200: a dead mount behind a ready node): {DIR}/d0000/f0000001: Input/output error (os error 5)"
        )
    );
}

/// Asserts that a read of a node whose process is stopped is given up after its bound, that the
/// node's `/readyz` has no answer, and that the failure then does not say a ready node.
#[test]
fn a_read_of_a_stopped_node_fails_without_a_ready_node() {
    let mut model = serving();
    let pid = model.node_pid().unwrap();
    model.run(KILL, &["-STOP", &pid.to_string()]).unwrap();
    let mut watch = holding();
    let said = watch.look(&mut model, "verify").unwrap_err();
    assert_eq!(
        said,
        format!(
            "a read of {DIR}/d0000/f0000000 through the mount failed during verify (/readyz no answer): {DIR}/d0000/f0000000 was not read within 60s"
        )
    );
}

/// Asserts that reads that are not required are not made, while `/readyz` is still asked.
#[test]
fn a_read_that_is_not_required_is_not_made() {
    let mut model = serving();
    let pid = model.node_pid().unwrap();
    model.run(KILL, &["-STOP", &pid.to_string()]).unwrap();
    let mut watch = holding();
    watch.required = false;
    watch.look(&mut model, "cutover").unwrap();
    assert!(model.reads_of.is_empty());
    assert_eq!(
        watch.summary(),
        "no reads through the mount, /readyz no answer once"
    );
}

/// Asserts that a look at which the node's job has exited 2 with no process fails at once with the
/// words that say so, and that a `launchctl` that cannot say is named.
#[test]
fn a_job_that_exited_2_fails_the_look() {
    let mut model = Model::fixed();
    model.refuses_from = 0;
    model.boot();
    let mut watch = holding();
    assert_eq!(
        watch.look(&mut model, "setup").unwrap_err(),
        format!(
            "a started job exits 2: system/{LABEL} has no process and its last exit code is 2, at a look during setup (/readyz no answer)"
        )
    );
    let mut model = serving();
    model.fail("/bin/launchctl print", "boom\n");
    assert_eq!(
        watch.look(&mut model, "setup").unwrap_err(),
        "/bin/launchctl print system/tierstore exited Some(1): boom"
    );
}
