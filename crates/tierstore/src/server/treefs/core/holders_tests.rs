//! What the core tells the node of the failures a tree keeps for its attachments: nothing while
//! every failure is kept, and the most held and the count not kept once one is past the bound; of
//! the attachments of runs and the attach refused at the most; and of the tree numbers given.

use tierstore_limits::Refusal;

use super::super::super::attach::{Failure, MOST_FAILURES};
use super::super::AttachError;
use crate::server::treefs::ino::MOST_TREES;
use crate::server::treefs::testing::{Rig, file, sample};

/// A failure of the file at `path`.
fn failure(path: &str) -> Failure {
    Failure {
        path: path.to_owned(),
        digest: "ab".repeat(32),
        reason: "upstream 503".to_owned(),
    }
}

/// The value of the holder family `name` of the attachment failures on the node's `/metricz`, if
/// the node was told any.
fn line(rig: &Rig, name: &str) -> Option<String> {
    let want = format!("{name}{{mount=\"mount-1\",holder=\"attach_failures\"}} ");
    rig.node
        .metrics()
        .lines()
        .find_map(|line| line.strip_prefix(&want).map(str::to_owned))
}

/// Asserts that the failures a tree keeps up to its bound tell the node nothing, and that the first
/// one past the bound tells it the most held, the bound and the one not kept.
#[test]
fn a_failure_past_the_bound_of_an_attachment_tells_the_node() {
    let rig = Rig::new("tfs-holders-failures", sample());
    let root = rig.upstream.built.lock().unwrap().root.clone();
    let _ = rig.core.attach(&root, "run-1").unwrap();
    for at in 0..MOST_FAILURES {
        rig.core.record_failure(1, &failure(&format!("/f/{at:05}")));
    }
    assert_eq!(line(&rig, "tierstore_fs_holder_refused_total"), None);
    rig.core.record_failure(1, &failure("/f/past"));
    assert_eq!(
        line(&rig, "tierstore_fs_holder_held"),
        Some(MOST_FAILURES.to_string())
    );
    assert_eq!(
        line(&rig, "tierstore_fs_holder_limit"),
        Some(MOST_FAILURES.to_string())
    );
    // One failure not kept for each attachment of the tree (the run's).
    let omitted = rig.core.state().attachments.omitted();
    assert!(omitted >= 1);
    assert_eq!(
        line(&rig, "tierstore_fs_holder_refused_total"),
        Some(omitted.to_string())
    );
}

/// The value of the holder family `name` of `holder` on the node's `/metricz`, if the node was told
/// any.
fn holder_line(rig: &Rig, name: &str, holder: &str) -> Option<String> {
    let want = format!("{name}{{mount=\"mount-1\",holder=\"{holder}\"}} ");
    rig.node
        .metrics()
        .lines()
        .find_map(|line| line.strip_prefix(&want).map(str::to_owned))
}

/// A tree of one file, new to the rig's upstream; its root.
fn new_tree(rig: &Rig, content: &str) -> String {
    let mut built = rig.upstream.built.lock().unwrap();
    built.add_tree(vec![("f", file(content.as_bytes()))])
}

/// Asserts that an attach of a run's new tree at the most attachments is answered with the attach
/// error (nothing attached, nothing in the file), the node is told the attachments, the most and
/// the refusal at once; that an attach of a tree the run has is answered at the most; and that room
/// made by a detach is taken again.
#[test]
fn an_attach_past_the_most_attachments_is_refused_and_the_node_is_told() {
    let rig = Rig::new("tfs-holders-attachments", sample());
    let core = &rig.core;
    core.state().attachments.set_most(2);
    let (a, b, c) = (
        new_tree(&rig, "a"),
        new_tree(&rig, "b"),
        new_tree(&rig, "c"),
    );
    assert!(core.attach(&a, "run-1").is_ok());
    assert!(core.attach(&b, "run-1").is_ok());
    assert_eq!(
        holder_line(&rig, "tierstore_fs_holder_refused_total", "attachments"),
        None
    );
    // The run has this tree: the attach is answered, and counted as none.
    assert!(core.attach(&b, "run-1").is_ok());
    let why = core.attach(&c, "run-2").unwrap_err();
    assert!(
        matches!(
            why,
            AttachError::Attachments(Refusal {
                budget: 2,
                held: 2,
                needed: 1,
                ..
            })
        ),
        "{why}"
    );
    assert_eq!(
        why.to_string(),
        "too many attachments: attachments: budget 2, held 2 (2 in use), needed 1: every item that \
         holds it is in use: detach a run first"
    );
    assert_eq!(core.attachments().len(), 2);
    let text = std::fs::read_to_string(rig.runtime.join("attachments")).unwrap();
    assert_eq!(text.lines().count(), 2);
    let family = |name: &str| holder_line(&rig, name, "attachments");
    assert_eq!(family("tierstore_fs_holder_held"), Some("2".to_owned()));
    assert_eq!(family("tierstore_fs_holder_limit"), Some("2".to_owned()));
    assert_eq!(
        family("tierstore_fs_holder_refused_total"),
        Some("1".to_owned())
    );
    assert!(core.detach("run-1").is_some());
    assert!(core.attach(&c, "run-2").is_ok());
    core.report_attachments();
    assert_eq!(family("tierstore_fs_holder_held"), Some("1".to_owned()));
    assert_eq!(
        family("tierstore_fs_holder_refused_total"),
        Some("1".to_owned())
    );
}

/// Asserts that the node is told the tree numbers the table has given and the numbers there are,
/// and no refusal.
#[test]
fn the_node_is_told_the_tree_numbers_given() {
    let rig = Rig::new("tfs-holders-numbers", sample());
    let core = &rig.core;
    assert!(core.attach(&new_tree(&rig, "a"), "run-1").is_ok());
    assert!(core.attach(&new_tree(&rig, "b"), "run-1").is_ok());
    core.report_tree_numbers();
    let family = |name: &str| holder_line(&rig, name, "tree_numbers");
    assert_eq!(family("tierstore_fs_holder_held"), Some("2".to_owned()));
    assert_eq!(
        family("tierstore_fs_holder_limit"),
        Some(MOST_TREES.to_string())
    );
    assert_eq!(
        family("tierstore_fs_holder_refused_total"),
        Some("0".to_owned())
    );
}
