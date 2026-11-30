//! The attachments: the trees a lookup attached, and the opens that failed under each.

use super::{Attachments, Failure};
use crate::tree_manifest::TreeDigest;

fn tree(seed: &[u8]) -> TreeDigest {
    TreeDigest::of(seed)
}

fn failure(path: &str) -> Failure {
    Failure {
        path: path.to_owned(),
        digest: "d".repeat(64),
        reason: "upstream 404".to_owned(),
    }
}

/// Asserts that a tree is attached from the lookup that attaches it to the end of that
/// attachment, that attaching it again is one attachment, and that a number nothing attached is
/// not attached.
#[test]
fn a_tree_is_attached_while_a_lookup_has_it_and_is_attached_once() {
    let mut attachments = Attachments::default();
    attachments.add_implicit(1, tree(b"a"));
    attachments.add_implicit(1, tree(b"a"));
    attachments.add_implicit(2, tree(b"b"));
    assert!(attachments.is_attached(1));
    assert!(attachments.is_attached(2));
    assert!(!attachments.is_attached(3));
    assert_eq!(
        attachments.implicit(),
        vec![(1, tree(b"a")), (2, tree(b"b"))]
    );
    assert!(attachments.remove_implicit(1).is_empty());
    assert!(!attachments.is_attached(1));
    assert!(attachments.is_attached(2));
    assert_eq!(attachments.implicit(), vec![(2, tree(b"b"))]);
}

/// Asserts that the trees attached are listed by digest once each, in the order of their text.
#[test]
fn the_trees_attached_are_listed_once_each() {
    let mut attachments = Attachments::default();
    assert!(attachments.trees().is_empty());
    attachments.add_implicit(1, tree(b"a"));
    attachments.add_implicit(2, tree(b"a"));
    attachments.add_implicit(3, tree(b"b"));
    let mut want = vec![tree(b"a"), tree(b"b")];
    want.sort_by_key(ToString::to_string);
    assert_eq!(attachments.trees(), want);
}

/// Asserts that a failure of a tree is recorded on its implicit attachment, which gives it back by
/// path when it ends, once: a second end gives none.
#[test]
fn a_failure_is_recorded_on_the_implicit_attachment() {
    let mut attachments = Attachments::default();
    attachments.add_implicit(1, tree(b"a"));
    attachments.fail(1, &failure("/bin/cc"));
    attachments.fail(1, &failure("/bin/ar"));
    let got = attachments.remove_implicit(1);
    let paths: Vec<&str> = got.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["/bin/ar", "/bin/cc"]);
    assert_eq!(got[1], failure("/bin/cc"));
    assert!(attachments.remove_implicit(1).is_empty());
    assert!(attachments.implicit().is_empty());
}

/// Asserts that a second failure of one path replaces the first on the implicit attachment: one
/// record per path, the later reason.
#[test]
fn a_second_failure_of_a_path_replaces_the_first_on_the_implicit_attachment() {
    let mut attachments = Attachments::default();
    attachments.add_implicit(1, tree(b"a"));
    attachments.fail(1, &failure("/bin/cc"));
    let mut later = failure("/bin/cc");
    later.reason = "mismatch".to_owned();
    attachments.fail(1, &later);
    assert_eq!(attachments.remove_implicit(1), vec![later]);
}

/// Asserts that attaching implicitly a tree that is already attached implicitly keeps its
/// failures, and that a failure of a tree with no attachment records nothing.
#[test]
fn an_implicit_attach_again_keeps_the_failures_and_an_unattached_tree_records_none() {
    let mut attachments = Attachments::default();
    attachments.add_implicit(1, tree(b"a"));
    attachments.fail(1, &failure("/bin/cc"));
    attachments.add_implicit(1, tree(b"a"));
    attachments.fail(2, &failure("/bin/ar"));
    assert_eq!(attachments.implicit().len(), 1);
    assert_eq!(attachments.remove_implicit(1), vec![failure("/bin/cc")]);
    assert!(attachments.remove_implicit(2).is_empty());
    attachments.add_implicit(1, tree(b"a"));
    assert!(attachments.remove_implicit(1).is_empty());
}
