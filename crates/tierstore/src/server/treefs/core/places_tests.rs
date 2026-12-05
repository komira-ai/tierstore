//! The locks of the settling of a tree and of the holds of the placements: the settlings of one
//! set one at a time, sets apart, and the `place`s of one placement together, an `unplace` alone.

use super::PlaceLocks;
use crate::tree_manifest::TreeDigest;

/// A digest whose first byte is `first` and last byte `last`.
fn digest(first: u8, last: u8) -> TreeDigest {
    let mut bytes = [9_u8; 32];
    bytes[0] = first;
    bytes[31] = last;
    TreeDigest::from_bytes(bytes)
}

/// Asserts that the settling of one tree holds its set (the lock cannot be taken twice, nor by a
/// tree of the same set), and that a tree of another set is not held by it.
#[test]
fn the_settling_of_a_tree_holds_its_set_and_no_other() {
    let locks = PlaceLocks::new();
    let (tree, same, other) = (digest(1, 5), digest(2, 5), digest(1, 6));
    assert_ne!(PlaceLocks::set_of(&tree), PlaceLocks::set_of(&other));
    assert!(locks.free(&tree));
    let settling = locks.settling(&tree);
    assert_eq!(locks.settlings_asked(), 1);
    assert!(!locks.free(&tree));
    assert!(!locks.free(&same));
    assert!(locks.free(&other));
    drop(settling);
    assert!(locks.free(&tree));
}

/// Asserts that every byte value is a set of its own: 256 trees whose digests end in each byte hold
/// their locks at once.
#[test]
fn every_last_byte_is_a_set_of_its_own() {
    let locks = PlaceLocks::new();
    let held: Vec<_> = (0..=255_u8)
        .map(|last| locks.settling(&digest(1, last)))
        .collect();
    assert_eq!(held.len(), 256);
}

/// Asserts that the `place`s of the locations of one placement are held together, are counted when
/// asked for, and that an `unplace` of the placement cannot be taken while one is held.
#[test]
fn the_places_of_one_placement_are_together_and_an_unplace_waits_for_them() {
    let locks = PlaceLocks::new();
    let (first, second) = (digest(7, 1), digest(7, 2));
    let one = locks.placement(&first);
    let two = locks.placement(&second);
    assert_eq!(locks.placements_asked(), 2);
    assert!(locks.places[7].try_write().is_err());
    drop((one, two));
    let unplace = locks.unplace(&first);
    assert!(locks.places[7].try_read().is_err());
    drop(unplace);
    assert!(locks.places[7].try_read().is_ok());
}
