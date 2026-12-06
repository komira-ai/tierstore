//! The attachments: the trees a lookup attached.

use super::Attachments;
use crate::tree_manifest::TreeDigest;

fn tree(seed: &[u8]) -> TreeDigest {
    TreeDigest::of(seed)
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
    attachments.remove_implicit(1);
    assert!(!attachments.is_attached(1));
    assert!(attachments.is_attached(2));
    assert_eq!(attachments.implicit(), vec![(2, tree(b"b"))]);
    attachments.remove_implicit(1);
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
