//! The locks of the pins and unpins: pins of one set together, an unpin alone, and sets apart;
//! and what a start's pins of its attached trees (`Core::pin_attached`) pass over, and where they
//! stop.

use super::super::placed::key_of;
use super::{BATCH, PinLocks, Pinning};
use crate::server::treefs::ino;
use crate::server::treefs::testing::{Built, Rig, file, open_cached, sample};
use crate::tree_manifest::TreeDigest;

/// A digest whose last byte is `last`.
fn digest(last: u8) -> TreeDigest {
    let mut bytes = [9_u8; 32];
    bytes[31] = last;
    TreeDigest::from_bytes(bytes)
}

/// Asserts that the pins of one tree are held together, an unpin of its set waits for them (it
/// cannot be taken while one is held), and a tree of another set is not held by either.
#[test]
fn pins_of_one_set_are_together_and_an_unpin_excludes_them_but_not_another_set() {
    let locks = PinLocks::new();
    let (tree, same, other) = (digest(5), digest(5), digest(6));
    assert_ne!(PinLocks::set_of(&tree), PinLocks::set_of(&other));
    let first = locks.pin(&tree);
    let second = locks.pin(&same);
    assert!(!locks.free(&tree));
    assert!(locks.free(&other));
    drop(first);
    assert!(!locks.free(&tree));
    drop(second);
    assert!(locks.free(&tree));
    let unpin = locks.unpin(&tree);
    assert_eq!(locks.unpins_asked(), 1);
    let _elsewhere = locks.pin(&other);
    assert!(!locks.free(&tree));
    drop(unpin);
    assert!(locks.free(&tree));
}

/// Asserts that every byte value is a set of its own: 256 trees whose digests end in each byte hold
/// their locks at once.
#[test]
fn every_last_byte_is_a_set_of_its_own() {
    let locks = PinLocks::new();
    let held: Vec<_> = (0..=255_u8)
        .map(|last| locks.unpin(&digest(last)))
        .collect();
    assert_eq!(held.len(), 256);
    assert_eq!(locks.unpins_asked(), 256);
}

/// Asserts that a start's pins pass over a tree at a placement (kept by the placement's hold) and
/// a tree it cannot read now (its opens pin it), asking the cache nothing for either: no lock of
/// a tree's pins is taken, and no tree is counted.
#[test]
fn a_start_passes_over_a_placed_tree_and_one_it_cannot_read() {
    let rig = Rig::new("tfs-pins-pass-over", sample());
    let core = &rig.core;
    let placed = key_of("0123456789abcdef0123456789abcdef", "jobs/1f3a/root").unwrap();
    {
        let mut state = core.state();
        state.attachments.add_implicit(77, placed);
        // A number the table never gave: the tree cannot be read.
        state
            .attachments
            .add_implicit(78, TreeDigest::from_bytes([7; 32]));
    }
    assert_eq!(core.pin_attached(), Some(0));
    assert_eq!(core.pins.pins_asked(), 0);
    assert_eq!(rig.node.pinned_bytes(), 0);
}

/// Asserts the batches of a tree of more blobs than one batch holds ([`BATCH`] + 1 files): its
/// blobs are asked in two batches, each under the lock of the tree's pins; and while a successor
/// takes over, the first full batch is not taken and the walk stops there, with nothing asked.
#[test]
fn a_tree_past_one_batch_is_asked_in_two_and_a_held_core_stops_at_the_first() {
    let contents: Vec<(String, Vec<u8>)> = (0..=BATCH)
        .map(|n| (format!("f{n}"), format!("file {n}").into_bytes()))
        .collect();
    let children = contents
        .iter()
        .map(|(name, bytes)| (name.as_str(), file(bytes)))
        .collect();
    let rig = Rig::new("tfs-pins-batches", Built::of(children));
    let core = &rig.core;
    let root = rig.upstream.built.lock().unwrap().root.clone();
    let _ = core.attach(&root, "run-1").unwrap();
    core.hold(true);
    let asked = core.pins.pins_asked();
    assert_eq!(core.pin_attached(), None);
    assert_eq!(core.pins.pins_asked(), asked + 1);
    core.hold(false);
    assert_eq!(core.pin_attached(), Some(1));
    assert_eq!(core.pins.pins_asked(), asked + 3);
}

/// Asserts that the pins of a tree that is no longer attached ask nothing of the cache: the tree
/// is read and its batch made, but under the lock of its pins it is found detached, so its blob
/// (held by the cache, pinned by an open before the detach unpinned it) stays unpinned.
#[test]
fn the_pins_of_a_tree_no_longer_attached_ask_nothing() {
    let rig = Rig::new("tfs-pins-detached", sample());
    let core = &rig.core;
    let root = rig.upstream.built.lock().unwrap().root.clone();
    let _ = core.attach(&root, "run-1").unwrap();
    core.release(open_cached(core, ino::of(1, 3), false).unwrap());
    assert_eq!(rig.node.pinned_bytes(), 3000);
    assert!(core.detach("run-1").is_some());
    assert_eq!(rig.node.pinned_bytes(), 0);
    assert_eq!(core.pin_held(1), Pinning::Asked);
    assert_eq!(rig.node.pinned_bytes(), 0);
}
