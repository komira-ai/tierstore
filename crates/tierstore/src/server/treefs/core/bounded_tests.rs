//! The bounds of the core's maps and permits: the directories known and the read counts kept
//! stay at their bounds and say each clear, and the reads of trees of manifests that run at once
//! stay at the permits, the others waiting for one, however long, and none refused.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::super::Looked;
use super::super::fetched::Fetched;
use super::super::placed::{TREE_READ, Unread};
use super::super::{Core, locked};
use super::{KnownDirs, MOST_TREE_READS, ReadCounts, TreeReads};
use crate::TreeDigest;
use crate::server::treefs::ino;
use crate::server::treefs::testing::{Built, Rig, image_named, sample, until};

const RUN: &str = "run-1";

/// Asserts that the directories known never pass the bound: the directory that would pass it
/// clears the map and is its only entry, each clear is counted, a directory already known is
/// kept without a clear, and a directory noted again has its new path.
#[test]
fn known_dirs_stay_at_the_bound_and_count_each_clear() {
    let dirs = KnownDirs::default();
    dirs.limit_to(4);
    for ino in 0..12_u64 {
        dirs.note(ino, format!("a/{ino}"));
        assert!(dirs.len() <= 4, "{} directories after {ino}", dirs.len());
    }
    // 12 directories into a map of 4: cleared before the 5th and the 9th.
    assert_eq!(dirs.cleared(), 2);
    assert_eq!(dirs.len(), 4);
    assert_eq!(dirs.get(11), Some("a/11".to_owned()));
    assert_eq!(dirs.get(3), None);

    dirs.note(11, "b/11".to_owned());
    dirs.note_if_new(11, "c/11");
    assert_eq!(dirs.get(11), Some("b/11".to_owned()));
    assert_eq!(dirs.cleared(), 2);
    dirs.note_if_new(20, "c/20");
    assert_eq!(dirs.cleared(), 3);
    assert_eq!(dirs.len(), 1);
    assert_eq!(dirs.get(20), Some("c/20".to_owned()));
}

/// Asserts that the read counts never pass the bound, count each clear, count a tree read twice
/// before a clear as read twice, and say a tree whose count was cleared as read once.
#[test]
fn read_counts_stay_at_the_bound_and_a_cleared_tree_counts_from_one() {
    let counts = ReadCounts::default();
    counts.limit_to(4);
    assert_eq!((counts.add(1), counts.add(1)), (1, 2));
    for number in 2..=12_u64 {
        let _ = counts.add(number);
        assert!(counts.len() <= 4, "{} counts after {number}", counts.len());
    }
    assert_eq!(counts.cleared(), 2);
    // At the bound, a tree the map counts already is counted on, and nothing is cleared.
    assert_eq!(counts.len(), 4);
    assert_eq!(counts.add(12), 2);
    assert_eq!(counts.cleared(), 2);
    assert_eq!(counts.get(1), 0);
    assert_eq!(counts.add(1), 1);
    assert_eq!(counts.add(1), 2);
}

/// Asserts the permits: the reads that run never pass them, a read that finds none waits until one
/// is given back (and is counted as waiting meanwhile), and a permit given back is taken again.
#[test]
fn permits_are_given_up_to_the_bound_and_a_read_waits_for_one_given_back() {
    let reads = Arc::new(TreeReads::default());
    reads.limit_to(2);
    let first = reads.enter();
    let second = reads.enter();
    assert_eq!(reads.running(), 2);
    let waiter = {
        let reads = Arc::clone(&reads);
        std::thread::spawn(move || drop(reads.enter()))
    };
    until(|| reads.waiting() == 1);
    assert_eq!(reads.running(), 2);
    drop(first);
    waiter.join().unwrap();
    assert_eq!(reads.waiting(), 0);
    drop(second);
    assert_eq!(reads.running(), 0);
}

/// Asserts the bound the core starts with.
#[test]
fn the_core_starts_with_the_permits_of_the_constant() {
    assert_eq!(MOST_TREE_READS, 32);
    assert_eq!(TreeReads::default().most.load(Ordering::Acquire), 32);
}

/// A rig over the sample tree with `RUN` attached, whose reads of the tree park in the hook after
/// their manifests are flattened until a token is sent; the sender of the tokens.
fn parking(name: &str) -> (Rig, std::sync::mpsc::Sender<()>) {
    let rig = Rig::new(name, sample());
    let root = rig.upstream.built.lock().unwrap().root.clone();
    let _ = rig.core.attach(&root, RUN).unwrap();
    let (tokens, parked): (_, Receiver<()>) = channel();
    let parked = Mutex::new(parked);
    *locked(&rig.core.hooks.flattened) = Some(Box::new(move |_: &Core| {
        let _ = locked(&parked).recv();
    }));
    (rig, tokens)
}

/// Starts a read of the tree of `rig` on a thread of its own.
fn reading(rig: &Rig) -> std::thread::JoinHandle<Result<(), Unread>> {
    let core = Arc::clone(&rig.core);
    let digest = core.tree(1).unwrap().digest;
    std::thread::spawn(move || core.read_tree(&digest, &Fetched::default()).map(drop))
}

/// Asserts that a read that finds no permit is not refused when the time of a read has passed
/// while it waits (the clock is moved by the test; the tree's manifests are in the cache, which a
/// read reads whatever the time): it is served when the permit is given back,
/// the reads that run stay at the permit meanwhile, and a read that comes after is served.
#[test]
fn a_read_that_waits_past_the_time_of_a_read_is_served_not_refused() {
    let (rig, tokens) = parking("tfs-bounded-refused");
    rig.core.tree_reads.limit_to(1);
    let first = reading(&rig);
    until(|| rig.core.tree_reads.running() == 1);
    let second = reading(&rig);
    until(|| rig.core.tree_reads.waiting() == 1);
    assert_eq!(rig.core.tree_reads.running(), 1);

    rig.clock.advance(TREE_READ + Duration::from_secs(1));
    tokens.send(()).unwrap();
    assert_eq!(first.join().unwrap(), Ok(()));
    tokens.send(()).unwrap();
    assert_eq!(second.join().unwrap(), Ok(()));
    assert_eq!(rig.core.tree_reads.running(), 0);
    tokens.send(()).unwrap();
    assert_eq!(reading(&rig).join().unwrap(), Ok(()));
}

/// Asserts that a read that finds no permit and has time left is served when the read that
/// holds the permit ends: no read is refused, and no more than the permit runs at once.
#[test]
fn a_read_that_waits_for_a_permit_is_served_when_it_is_given_back() {
    let (rig, tokens) = parking("tfs-bounded-waits");
    rig.core.tree_reads.limit_to(1);
    let most = Arc::new(AtomicUsize::new(0));
    let first = reading(&rig);
    until(|| rig.core.tree_reads.running() == 1);
    let second = reading(&rig);
    until(|| rig.core.tree_reads.waiting() == 1);
    let _ = most.fetch_max(rig.core.tree_reads.running(), Ordering::AcqRel);
    tokens.send(()).unwrap();
    tokens.send(()).unwrap();
    assert_eq!(first.join().unwrap(), Ok(()));
    assert_eq!(second.join().unwrap(), Ok(()));
    assert_eq!(most.load(Ordering::Acquire), 1);
    assert_eq!(rig.core.tree_reads.running(), 0);
}

/// Asserts that the read of a tree whose root is a list takes no permit: with every permit taken
/// (the bound at zero) the lookup of the list is answered, and none is counted running.
#[test]
fn the_read_of_a_list_root_takes_no_permit() {
    let bytes = image_named("d0");
    let digest = TreeDigest::of(&bytes);
    let rig = Rig::new("tfs-bounded-list", Built::of(Vec::new()));
    let _ = locked(&rig.upstream.built)
        .manifests
        .insert(digest.to_string(), bytes);
    rig.core.tree_reads.limit_to(0);
    assert!(matches!(
        rig.core.lookup(ino::TREES, &digest.to_string()).unwrap(),
        Looked::Found(_)
    ));
    assert_eq!(rig.core.tree_reads.running(), 0);
}
