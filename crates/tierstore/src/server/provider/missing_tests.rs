//! The trees remembered with no L2 sidecar: a tree is known once remembered, a tree remembered
//! again keeps its place, the tree remembered longest ago goes first past the bound, and a bound
//! of 0 remembers none.

use super::missing::{MOST_MISSING, Missing};
use crate::TreeDigest;

/// The tree `i`.
fn tree(i: u8) -> TreeDigest {
    TreeDigest::of(&[i])
}

/// Asserts a tree is known once remembered, and one never remembered is not.
#[test]
fn a_tree_is_known_once_remembered() {
    let missing = Missing::new(MOST_MISSING);
    assert!(!missing.knows(&tree(1)));
    missing.remember(&tree(1));
    assert!(missing.knows(&tree(1)));
    assert!(!missing.knows(&tree(2)));
}

/// Asserts that past the bound the tree remembered longest ago is forgotten, and that a tree
/// remembered again is not moved or counted twice: with a bound of two, 1, 2, 1 again and then 3
/// forgets 1, and keeps 2 and 3.
#[test]
fn past_the_bound_the_oldest_is_forgotten_and_a_repeat_is_not_counted() {
    let missing = Missing::new(2);
    missing.remember(&tree(1));
    missing.remember(&tree(2));
    missing.remember(&tree(1));
    assert!(missing.knows(&tree(1)) && missing.knows(&tree(2)));
    missing.remember(&tree(3));
    assert!(!missing.knows(&tree(1)));
    assert!(missing.knows(&tree(2)) && missing.knows(&tree(3)));
}

/// Asserts that a bound of 0 remembers no tree.
#[test]
fn a_bound_of_zero_remembers_none() {
    let missing = Missing::new(0);
    missing.remember(&tree(1));
    assert!(!missing.knows(&tree(1)));
}
