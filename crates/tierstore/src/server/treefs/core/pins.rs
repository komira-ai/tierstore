//! The locks that keep a pin from following an unpin of the same tree, one for each of 256 sets
//! of trees.
//!
//! An open of a blob pins it for its tree, the first time, while the tree is attached; the end of
//! the last attachment of a tree unpins it. Both are calls of the cache. The pin
//! reads the lock of its tree's set, from its look at whether the tree is attached to its record
//! of the pin, and the unpin writes it, from its look at whether the tree is attached to the
//! end of the round trip. So a pin is never made after the unpin of a tree it saw attached, and a
//! tree that is attached again before its unpin is not unpinned. The pins of opens read the lock
//! together, so their round trips run at once, and a tree's unpin waits only for the pins of the
//! trees of its own set.
//!
//! A start pins again, once its announcement is told, the blobs the cache holds of every tree it
//! has attached ([`Core::pin_attached`]): the cache keeps its pins in memory only, and runs in this
//! process (`in_process.rs`), so a start of the process, a restart or a hand-over's successor,
//! starts with none, and the trees the start attached again from
//! its attachments file would otherwise be kept by recency alone until each blob is opened again.
//! Those pins are made as an open's are, under the lock of the tree's set and only while the tree
//! is attached.
//!
//! The set of a tree is the last byte of its digest: uniform for the digest of a tree of
//! manifests, and for the key of a placed tree, whose last eight bytes are the start of the hash of
//! its location, so the trees at different locations of one placement are in different sets
//! (nearly always). Trees of different sets never wait for each other.
//!
//! The trees at the locations of one placement share the node's hold of the placement, which the
//! last of them to be let go gives back (`unplace`). The look at whether another location's tree
//! is attached and the `unplace` that follows it are made with the lock of the placement written
//! ([`PinLocks::unplace`], one of 64, by the first byte of the placement's id), and the `place` of
//! a settling with it read ([`PinLocks::placement`]), so that an `unplace` decided while no other
//! location was attached never follows the `place` of a location attached since, and the
//! `place`s of the locations of one placement run at once.

use std::sync::{PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use crate::tree_manifest::{EntryKind, TreeDigest};

use super::placed::placement_of;
use super::{Core, Loaded};

/// The most blobs one pin request names (a request line is limited, and so is the work of one
/// pin).
pub(super) const BATCH: usize = 512;

/// The locks of the sets of trees.
pub(super) struct PinLocks {
    sets: [RwLock<()>; 256],
    /// The locks of the holds of the placements.
    places: [RwLock<()>; 64],
    /// The times a lock was asked for an unpin, counted before the wait.
    #[cfg(test)]
    unpins: std::sync::atomic::AtomicUsize,
    /// The times a lock was asked for a pin, counted before the wait.
    #[cfg(test)]
    pins: std::sync::atomic::AtomicUsize,
    /// The times the lock of a placement was asked for, counted before the wait.
    #[cfg(test)]
    placements: std::sync::atomic::AtomicUsize,
}

impl PinLocks {
    /// Locks that nobody holds.
    pub(super) fn new() -> Self {
        Self {
            sets: std::array::from_fn(|_| RwLock::new(())),
            places: std::array::from_fn(|_| RwLock::new(())),
            #[cfg(test)]
            unpins: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            pins: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            placements: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// The lock of the set that the tree `digest` is in.
    fn of(&self, digest: &TreeDigest) -> &RwLock<()> {
        &self.sets[usize::from(digest.as_bytes()[31])]
    }

    /// Takes the lock of the tree `digest` for a pin, together with the pins of every other open.
    pub(super) fn pin(&self, digest: &TreeDigest) -> RwLockReadGuard<'_, ()> {
        #[cfg(test)]
        let _ = self.pins.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        self.of(digest)
            .read()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes the lock of the tree `digest` for an unpin, with no pin of its set in flight.
    pub(super) fn unpin(&self, digest: &TreeDigest) -> RwLockWriteGuard<'_, ()> {
        #[cfg(test)]
        let _ = self
            .unpins
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        self.of(digest)
            .write()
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

    /// The times a lock was asked for a pin.
    #[cfg(test)]
    pub(super) fn pins_asked(&self) -> usize {
        self.pins.load(std::sync::atomic::Ordering::Acquire)
    }

    /// The times a lock was asked for an unpin.
    #[cfg(test)]
    pub(super) fn unpins_asked(&self) -> usize {
        self.unpins.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Whether a pin of the tree `digest` could be made now: no unpin of its set is in flight.
    #[cfg(test)]
    pub(super) fn free(&self, digest: &TreeDigest) -> bool {
        self.of(digest).try_write().is_ok()
    }
}

impl Core {
    /// Asks the cache to keep the blob for `loaded`, the tree `number`, the first time it is opened
    /// under it while the tree is attached: a tree no run and no lookup has attached is kept by
    /// recency alone, since nothing would take its pins away. A blob pinned already is seen without
    /// any lock the core shares; the pins of different opens are asked at once. The set of
    /// pinned blobs and the state are never locked together.
    pub(super) fn pin_once(&self, (loaded, number): (&Loaded, u64), digest: &TreeDigest) {
        if loaded.pinned.contains(digest) {
            return;
        }
        let _pinning = self.pins.pin(&loaded.digest);
        if loaded.pinned.contains(digest) {
            return;
        }
        if !self.attached(number) {
            return;
        }
        let sha = digest.to_string();
        let pinned = self.settled().and_then(|()| {
            self.fills
                .pin(&self.settings.mount_id, &loaded.digest.to_string(), &[&sha])
        });
        if pinned.is_ok_and(|answer| answer.starts_with("ok")) {
            loaded.pinned.insert(*digest);
        }
    }

    /// Asks the cache to keep, for each tree attached now that is not at a placement (a placed
    /// tree is kept by the placement's hold, not by pins), every blob of it that the cache holds:
    /// what a start does once its announcement is told (module docs). A blob the cache lacks is
    /// answered absent and pinned at its first open, as ever, and one past `pin_limit` is refused
    /// as one at an open is. A tree that cannot be read now is passed over: its opens pin its
    /// blobs.
    /// The first batch the cache does not take (it lost the write role) ends it, so that no later
    /// batch waits `fs.fetch_timeout` for the role with the lock of its tree's pins held. Gives the
    /// trees whose blobs were all asked for; none while a successor is taking over, which asks
    /// nothing more: the pins are to be asked again if the hold is let go.
    pub(super) fn pin_attached(&self) -> Option<usize> {
        let mut asked = 0;
        let trees = self.state().attachments.numbered();
        for (number, digest) in trees {
            if placement_of(&digest).is_some() {
                continue;
            }
            match self.pin_held(number) {
                Pinning::Asked => asked += 1,
                Pinning::Unread => {}
                Pinning::Stopped => break,
                Pinning::Held => return None,
            }
        }
        Some(asked)
    }

    /// Asks the cache to keep the blobs of the tree `number` that it holds, in batches of
    /// [`BATCH`], but those an open of this process pinned already.
    fn pin_held(&self, number: u64) -> Pinning {
        let Ok(loaded) = self.tree(number) else {
            return Pinning::Unread;
        };
        let loaded: &Loaded = &loaded;
        let mut batch = Vec::new();
        let entries = (0..loaded.tree.len() as u32).filter_map(|index| loaded.tree.entry(index));
        for entry in entries {
            let EntryKind::File { digest, size, .. } = &entry.kind else {
                continue;
            };
            if *size == 0 || loaded.pinned.contains(digest) {
                continue;
            }
            batch.push(digest.to_string());
            if batch.len() >= BATCH
                && let Err(stop) = self.pin_named((loaded, number), &mut batch)
            {
                return stop;
            }
        }
        match self.pin_named((loaded, number), &mut batch) {
            Ok(()) => Pinning::Asked,
            Err(stop) => stop,
        }
    }

    /// Pins `batch` for `loaded`, the tree `number`, and empties it: under the lock of the tree's
    /// pins and only while the tree is attached, so that no pin follows the unpin of a detach. The
    /// blobs are not recorded as pinned by the tree, since the answer does not say which were
    /// absent: an open of one asks again, which is idempotent. Whether the cache took it (an empty
    /// batch, or a tree no longer attached, asks nothing and is taken): [`Pinning::Stopped`] if it
    /// did not, [`Pinning::Held`] once a successor is taking over, with nothing asked.
    fn pin_named(
        &self,
        (loaded, number): (&Loaded, u64),
        batch: &mut Vec<String>,
    ) -> Result<(), Pinning> {
        let _pinning = self.pins.pin(&loaded.digest);
        let taken = if self.is_held() {
            Err(Pinning::Held)
        } else if batch.is_empty() || !self.attached(number) {
            Ok(())
        } else {
            let named: Vec<&str> = batch.iter().map(String::as_str).collect();
            let took = self
                .settled()
                .and_then(|()| {
                    self.fills
                        .pin(&self.settings.mount_id, &loaded.digest.to_string(), &named)
                })
                .is_ok_and(|answer| answer.starts_with("ok"));
            if took { Ok(()) } else { Err(Pinning::Stopped) }
        };
        batch.clear();
        taken
    }
}

/// What the pins of one tree a start asks for came to ([`Core::pin_attached`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pinning {
    /// Every batch of the tree was taken.
    Asked,
    /// The tree could not be read now: none was asked.
    Unread,
    /// A batch was not taken: no more are asked, of this tree or another.
    Stopped,
    /// A successor is taking over: no more are asked, until the hold is let go.
    Held,
}

#[cfg(test)]
#[path = "pins_tests.rs"]
mod tests;
