//! Pins: the created trees that ask the cache to keep their packs.
//!
//! A tree of the tree store (module `trees`) pins the objects its files lie in, so that the
//! eviction pass leaves them while the tree lives. The cache keeps, for each object, the trees
//! that pin it, in the index, in memory: the set is made again from the trees the tree store
//! keeps when it starts, and no file holds it. The operation is for the cache's holder of the lock
//! only: a read-only cache answers [`PinError::ReadOnly`], and the tree store asks again of the one
//! that holds it.
//!
//! [`Inner::pin`] pins the objects, named by the SHA-256 of their bytes. An object the cache does
//! not hold is not pinned (it is counted as absent: the caller pins it again once it has been
//! read). A pin that would take the pinned bytes over [`CacheConfig::pin_limit`], or that would add
//! a pair of an owner and an object past `pin_set::MOST_PIN_EDGES`, is refused, and the object is
//! counted as used, so that it is kept by recency only: pins buy speed, and running out of them
//! must not stop a job.
//!
//! A pinned object is skipped by the eviction pass and counted in `pin_skips`; it stays charged
//! to the budget. Removals that are not eviction (the scrub finding bad bytes, a revalidation, a
//! write-through delete) remove a pinned object and its pins: correctness wins over a pin.
//!
//! A file `<path>/pins`, which the releases that pinned trees of a mount wrote there, is neither
//! read nor written: it is left where it is, and the scan of the directory, which reads `obj/`
//! and `.stage/` only, does not see it. An earlier release that finds it again reads what it
//! holds as the pins of its trees, as it read a stale one before.

use thiserror::Error;

use super::layout::is_digest;
use super::pin_set::{Owner, Pinned};
use super::{Inner, locked};

/// Why a pin operation was not done.
#[derive(Debug, Error, PartialEq, Eq)]
pub(super) enum PinError {
    /// This cache does not hold the lock of its directory, so it keeps no pins.
    #[error("this cache does not hold the lock of its directory")]
    ReadOnly,
    /// A blob is named by something that is not the lower-case hex of a SHA-256.
    #[error("{0:?} is not the lower-case hex of a SHA-256")]
    NotADigest(String),
}

/// What [`Inner::pin`] did with the blobs of a request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PinAnswer {
    /// The blobs now pinned by the tree, those it pinned before included.
    pub pinned: usize,
    /// The blobs refused because the pinned bytes would pass the limit, or the pairs of an owner and
    /// a blob the most there are; each was counted as used.
    pub refused: usize,
    /// The blobs the cache does not hold.
    pub absent: usize,
}

impl Inner {
    /// Pins the blobs `blobs` (lower-case hex, the names of `cas/l/` keys) for `tree` of the
    /// mount `mount`, as far as [`CacheConfig::pin_limit`](super::CacheConfig::pin_limit) allows,
    /// and says what became of them. Pinning again what the tree pins is the same answer.
    ///
    /// # Errors
    /// [`PinError::ReadOnly`] if this cache does not hold the lock of its directory;
    /// [`PinError::NotADigest`] for a name that is not a digest, with nothing pinned.
    pub(super) fn pin(
        &self,
        mount: &str,
        tree: &str,
        blobs: &[String],
    ) -> Result<PinAnswer, PinError> {
        if !self.read_write() {
            return Err(PinError::ReadOnly);
        }
        if let Some(bad) = blobs.iter().find(|blob| !is_digest(blob)) {
            return Err(PinError::NotADigest(bad.clone()));
        }
        let owner = Owner {
            mount: mount.to_owned(),
            tree: tree.to_owned(),
        };
        let (limit, now) = (self.config.pin_limit, self.clock.now());
        let mut answer = PinAnswer::default();
        let mut index = locked(&self.index);
        for sha256 in blobs {
            // A blob is the entry named by its digest, whichever path filled it.
            let hex = sha256;
            let size = index.get(hex).map(|entry| entry.size);
            match index.pins.pin(&owner, hex, size, limit) {
                Pinned::Yes => answer.pinned += 1,
                Pinned::Absent => answer.absent += 1,
                Pinned::Refused => {
                    answer.refused += 1;
                    let _ = index.used(hex, now);
                }
            }
        }
        Ok(answer)
    }
}

#[cfg(test)]
impl super::LocalCache {
    /// The bytes of the objects that are pinned: they are in the budget.
    pub(super) fn pinned_bytes(&self) -> u64 {
        locked(&self.inner.index).pins.bytes()
    }
}
