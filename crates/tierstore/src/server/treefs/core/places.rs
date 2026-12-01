//! The locks that keep a tree's settling from meeting the end of its attachment, one for each of
//! 256 sets of trees, and those that keep the hold of a placement in step with the trees at its
//! locations.
//!
//! A lookup that attaches the tree of a placement makes the node's hold of the placement agree
//! with the attachment (`Core::settle_hold`), and the end of the last attachment of a tree gives
//! the hold back (`Core::free_tree`). Both are calls of the cache, and both take the lock of the
//! tree's set ([`PlaceLocks::settling`]), so that a settling is never made after the end of an
//! attachment it saw, and a tree attached again before its end is not given back.
//!
//! The set of a tree is the last byte of its key: for the key of a placed tree, whose last eight
//! bytes are the start of the hash of its location, the trees at different locations of one
//! placement are in different sets (nearly always). Trees of different sets never wait for each
//! other.
//!
//! The trees at the locations of one placement share the node's hold of the placement, which the
//! last of them to be let go gives back (`unplace`). The look at whether another location's tree
//! is attached and the `unplace` that follows it are made with the lock of the placement written
//! ([`PlaceLocks::unplace`], one of 64, by the first byte of the placement's id), and the `place`
//! of a settling with it read ([`PlaceLocks::placement`]), so that an `unplace` decided while no
//! other location was attached never follows the `place` of a location attached since, and the
//! `place`s of the locations of one placement run at once.

use std::sync::{Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use crate::tree_manifest::TreeDigest;

use super::super::locked;

/// The locks of the sets of trees and of the holds of the placements.
pub(super) struct PlaceLocks {
    sets: [Mutex<()>; 256],
    /// The locks of the holds of the placements.
    places: [RwLock<()>; 64],
    /// The times the lock of a set was asked for, counted before the wait.
    #[cfg(test)]
    settlings: std::sync::atomic::AtomicUsize,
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
            settlings: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            placements: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// The lock of the set that the tree `digest` is in.
    fn of(&self, digest: &TreeDigest) -> &Mutex<()> {
        &self.sets[usize::from(digest.as_bytes()[31])]
    }

    /// Takes the lock of the set of the tree `digest`, for the settling of its hold or the end of
    /// its attachment.
    pub(super) fn settling(&self, digest: &TreeDigest) -> MutexGuard<'_, ()> {
        #[cfg(test)]
        let _ = self
            .settlings
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        locked(self.of(digest))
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

    /// The times the lock of a set was asked for.
    #[cfg(test)]
    pub(super) fn settlings_asked(&self) -> usize {
        self.settlings.load(std::sync::atomic::Ordering::Acquire)
    }

    /// The times the lock of a placement was asked for.
    #[cfg(test)]
    pub(super) fn placements_asked(&self) -> usize {
        self.placements.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Whether the settling of the tree `digest` could be made now: nobody holds the lock of its
    /// set.
    #[cfg(test)]
    pub(super) fn free(&self, digest: &TreeDigest) -> bool {
        self.of(digest).try_lock().is_ok()
    }

    /// The number of the set that the tree `digest` is in.
    #[cfg(test)]
    pub(super) fn set_of(digest: &TreeDigest) -> usize {
        usize::from(digest.as_bytes()[31])
    }
}

#[cfg(test)]
#[path = "places_tests.rs"]
mod tests;
