//! The locks of the sets of trees and of the holds of placements: one tree's lock excludes its
//! set and no other, and every byte value is a set of its own.

use super::PlaceLocks;
use crate::tree_manifest::TreeDigest;

/// A digest whose last byte is `last`.
fn digest(last: u8) -> TreeDigest {
    let mut bytes = [9_u8; 32];
    bytes[31] = last;
    TreeDigest::from_bytes(bytes)
}

/// Asserts that the lock of a tree's set is taken by one at a time (a tree of the same set finds it
/// held), and that a tree of another set is not held by it.
#[test]
fn a_settle_excludes_its_set_but_not_another() {
    let locks = PlaceLocks::new();
    let (tree, same, other) = (digest(5), digest(5), digest(6));
    assert_ne!(PlaceLocks::set_of(&tree), PlaceLocks::set_of(&other));
    assert!(locks.free(&tree));
    let settling = locks.settle(&tree);
    assert_eq!(locks.settles_asked(), 1);
    assert!(!locks.free(&same));
    assert!(locks.free(&other));
    let _elsewhere = locks.settle(&other);
    assert!(!locks.free(&tree));
    drop(settling);
    assert!(locks.free(&tree));
}

/// Asserts that every byte value is a set of its own: 256 trees whose digests end in each byte hold
/// their locks at once.
#[test]
fn every_last_byte_is_a_set_of_its_own() {
    let locks = PlaceLocks::new();
    let held: Vec<_> = (0..=255_u8)
        .map(|last| locks.settle(&digest(last)))
        .collect();
    assert_eq!(held.len(), 256);
    assert_eq!(locks.settles_asked(), 256);
}
