//! What the core tells the node of the failures an attachment keeps: nothing while every failure
//! is kept, and the most held and the count not kept once one is past the bound.

use super::super::super::attach::{Failure, MOST_FAILURES};
use crate::server::treefs::testing::{Rig, sample};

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

/// Asserts that the failures an attachment keeps up to its bound tell the node nothing, and that
/// the first one past the bound tells it the most held, the bound and the one not kept.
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
