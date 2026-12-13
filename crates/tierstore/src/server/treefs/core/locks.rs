//! The locks that keep the settling of a hold from following the end of the tree it was made for,
//! one for each of 256 sets of trees, and the locks of the holds of placements.
//!
//! A lookup that attaches a tree at a placement makes the node's hold of the placement agree with
//! the attachment (`Core::settle_hold`); the end of the last attachment of a tree gives its hold
//! back (`Core::free_tree`). Both take the lock of their tree's set, so a settling is never made
//! after the end of a tree it saw attached, and a tree that is attached again before its end is
//! not ended.
//!
//! The set of a tree is the last byte of its digest: uniform for the digest of a tree of
//! manifests, and for the key of a placed tree, whose last eight bytes are the start of the hash of
//! its location, so the trees at different locations of one placement are in different sets
//! (nearly always). Trees of different sets never wait for each other.
//!
//! The trees at the locations of one placement share the node's hold of the placement, which the
//! last of them to be let go gives back (`unplace`). The look at whether another location's tree
//! is attached and the `unplace` that follows it are made with the lock of the placement written
//! (`PlaceLocks::unplace`, one of 64, by the first byte of the placement's id), and the `place`
//! of a settling with it read (`PlaceLocks::placement`), so that an `unplace` decided while no
//! other location was attached never follows the `place` of a location attached since, and the
//! `place`s of the locations of one placement run at once.

use std::sync::{Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use crate::tree_manifest::TreeDigest;

/// The locks of the sets of trees and of the holds of the placements.
pub(super) struct PlaceLocks {
    sets: [Mutex<()>; 256],
    /// The locks of the holds of the placements.
    places: [RwLock<()>; 64],
    /// The times the lock of a set was asked for, counted before the wait.
    #[cfg(test)]
    settles: std::sync::atomic::AtomicUsize,
    /// The times the lock of a placement was asked for, counted before the wait.
    #[cfg(test)]
    placements: std::sync::atomic::AtomicUsize,
}

impl PlaceLocks {
    /// Locks that nobody holds.
    pub(super) fn new() -> Self {
        Self {
            sets: std::array::from_fn(|_| Mutex::new(())),
            places: std::array::from_fn(|_| RwLock::new(())),
            #[cfg(test)]
            settles: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            placements: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// Takes the lock of the set that the tree `digest` is in, for the settling of its hold or its
    /// end.
    pub(super) fn settle(&self, digest: &TreeDigest) -> MutexGuard<'_, ()> {
        #[cfg(test)]
        let _ = self
            .settles
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        self.sets[usize::from(digest.as_bytes()[31])]
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes the lock of the hold of the placement whose tree at a location has the key `digest`
    /// (its first sixteen bytes are the placement's id, the same for every location of it) for a
    /// `place`, together with the `place`s of its other locations.
    pub(super) fn placement(&self, digest: &TreeDigest) -> RwLockReadGuard<'_, ()> {
        #[cfg(test)]
        let _ = self
            .placements
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        self.place_of(digest)
            .read()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes the lock of the hold of the placement of `digest` for the look at its other
    /// locations and the `unplace` that follows, with no `place` of it in flight.
    pub(super) fn unplace(&self, digest: &TreeDigest) -> RwLockWriteGuard<'_, ()> {
        self.place_of(digest)
            .write()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The lock of the hold of the placement of `digest`.
    fn place_of(&self, digest: &TreeDigest) -> &RwLock<()> {
        &self.places[usize::from(digest.as_bytes()[0]) % 64]
    }

    /// The times the lock of a placement was asked for.
    #[cfg(test)]
    pub(super) fn placements_asked(&self) -> usize {
        self.placements.load(std::sync::atomic::Ordering::Acquire)
    }

    /// The number of the set that the tree `digest` is in.
    #[cfg(test)]
    pub(super) fn set_of(digest: &TreeDigest) -> usize {
        usize::from(digest.as_bytes()[31])
    }

    /// The times the lock of a set was asked for.
    #[cfg(test)]
    pub(super) fn settles_asked(&self) -> usize {
        self.settles.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Whether the lock of the set of the tree `digest` could be taken now.
    #[cfg(test)]
    pub(super) fn free(&self, digest: &TreeDigest) -> bool {
        self.sets[usize::from(digest.as_bytes()[31])]
            .try_lock()
            .is_ok()
    }
}

#[cfg(test)]
#[path = "locks_tests.rs"]
mod tests;
