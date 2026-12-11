//! Pins: the trees that ask the cache to keep their blobs.
//!
//! A tree of a mounted virtual build file system (`tierstore fs`) asks the cache, by the
//! operations below, not to evict the blobs it has opened. The cache keeps, for each object,
//! the trees that pin it, in the index, in memory; the unit is the tree of a mount, so two runs
//! of one tree share a pin. The operations are for the cache's holder of the lock only: a
//! read-only cache answers [`PinError::ReadOnly`], and the caller asks again of the one that
//! holds it.
//!
//! - [`LocalCache::pin`] pins the blobs, named by the SHA-256 of their bytes: the blob a fill for
//!   a tree kept and the object `<prefix>l/<sha256>` are one entry, named by the digest. A blob the
//!   cache does not hold is not pinned (it is counted as absent: the caller
//!   pins it again once it has been read). A pin that would take the pinned bytes over
//!   [`CacheConfig::pin_limit`](super::CacheConfig::pin_limit), or that would add a pair of an
//!   owner and a blob past `pin_set::MOST_PIN_EDGES`, is refused, and the blob is counted as
//!   used, so that it is kept by recency only: pins buy speed, and running out of them must not
//!   stop a job.
//! - [`LocalCache::unpin`] takes away every pin of a tree.
//! - [`LocalCache::pins_live`] takes away every pin of another mount and of a tree not in the
//!   list: the pins never outlive their mount or their attachment. The pins of a created tree
//!   (module `trees`) are the exception: they have an owner of their own, and end with their tree.
//!
//! A pinned object is skipped by the eviction pass and counted in `pin_skips`; it stays charged
//! to the budget. Removals that are not eviction (the scrub finding bad bytes, a revalidation, a
//! write-through delete) remove a pinned object and its pins: correctness wins over a pin.
//!
//! # In memory only
//!
//! The pins are holds in memory, as the holds of the pack cache are: no file holds them, and they
//! end with their holder, or with the process. A cache that loses the lock and takes it back in
//! the same process keeps the pins it held, of the objects it still has ([`carry`]). A new process
//! starts with none, and its clients pin again what they need: the mount pins, once its start has
//! told the cache what it has attached, the blobs the cache holds of every tree it attached again
//! from its attachments file (`treefs/core/pins.rs`), and the tree store pins what it keeps when it
//! starts. The previous releases wrote the pins to the file `<path>/pins` (renamed from
//! `pins.new`); a cache that takes the lock removes those two, unread ([`remove_earlier_file`]),
//! so that a previous release started again over the directory does not read pins of trees long
//! gone. The scan of the directory reads `obj/` and `.stage/` only, so a release with or without
//! pins starts over a directory that has the file.

use std::io;
use std::path::Path;

use thiserror::Error;

use super::index::Index;
use super::layout::is_digest;
use super::pin_set::{HOLD_MOUNT, Owner, Pinned, TREE_MOUNT};
use super::{Inner, LocalCache, locked};

/// The names an earlier release wrote its pins under in the cache directory: the file, and the
/// name it was written under before it was renamed to the file.
const EARLIER_FILES: [&str; 2] = ["pins", "pins.new"];

/// Why a pin operation was not done.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum PinError {
    /// This cache does not hold the lock of its directory, so it keeps no pins.
    #[error("this cache does not hold the lock of its directory")]
    ReadOnly,
    /// A blob is named by something that is not the lower-case hex of a SHA-256.
    #[error("{0:?} is not the lower-case hex of a SHA-256")]
    NotADigest(String),
    /// The mount id `hold` is reserved, and no caller may name it: no caller uses it now.
    #[error("the mount id {0:?} is reserved for holds")]
    ReservedMount(String),
    /// The mount id is the one that created trees pin under, which no caller may name.
    #[error("the mount id {0:?} is reserved for created trees")]
    ReservedForTrees(String),
}

/// What [`LocalCache::pin`] did with the blobs of a request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PinAnswer {
    /// The blobs now pinned by the tree, those it pinned before included.
    pub pinned: usize,
    /// The blobs refused because the pinned bytes would pass the limit; each was counted as used.
    pub refused: usize,
    /// The blobs the cache does not hold.
    pub absent: usize,
}

/// Refuses the mount ids `hold` (reserved, used by no caller) and the one created trees pin under:
/// only the cache's tree store names the latter, so that no request makes pins that nothing ends.
fn not_reserved(mount: &str) -> Result<(), PinError> {
    match mount {
        HOLD_MOUNT => Err(PinError::ReservedMount(mount.to_owned())),
        TREE_MOUNT => Err(PinError::ReservedForTrees(mount.to_owned())),
        _ => Ok(()),
    }
}

impl Inner {
    /// Fails unless this cache may write to its directory.
    fn pins_writable(&self) -> Result<(), PinError> {
        if self.read_write() {
            Ok(())
        } else {
            Err(PinError::ReadOnly)
        }
    }

    /// See [`LocalCache::pin`].
    pub(super) fn pin(
        &self,
        mount: &str,
        tree: &str,
        blobs: &[String],
    ) -> Result<PinAnswer, PinError> {
        self.pins_writable()?;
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
            let size = index.held_size(hex);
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

/// Puts `index`, read again at a take of the lock, in `current`'s place, with the pins `current`
/// held: those of the objects `index` has, at their size there; the pins of objects gone meanwhile
/// are dropped. No pin is read from anywhere but memory.
pub(super) fn carry(current: &mut Index, mut index: Index) {
    let mut pins = std::mem::take(&mut current.pins);
    let dropped = pins.keep_held(|hex| index.held_size(hex));
    if dropped > 0 {
        tracing::info!(
            "tierstore: local cache: the take dropped the pins of {dropped} objects gone"
        );
    }
    index.pins = pins;
    *current = index;
}

/// Removes the pins file an earlier release left in `root`, and the name it wrote it under first,
/// unread. One that cannot be removed (a directory, or a removal the system refused) is said on
/// stderr and left: nothing reads it.
pub(super) fn remove_earlier_file(root: &Path) {
    for name in EARLIER_FILES {
        match std::fs::remove_file(root.join(name)) {
            Ok(()) => {
                tracing::info!("tierstore: local cache: removed an earlier release's file {name}");
            }
            Err(why) if why.kind() == io::ErrorKind::NotFound => {}
            Err(why) => {
                tracing::warn!(
                    "tierstore: local cache: an earlier release's pins file {name} was left: {why}"
                );
            }
        }
    }
}

impl LocalCache {
    /// Pins the blobs `sha256` (lower-case hex, the names of `cas/l/` keys) for `tree` of the
    /// mount `mount`, as far as [`CacheConfig::pin_limit`](super::CacheConfig::pin_limit) allows,
    /// and says what became of them.
    /// Pinning again what the tree pins is the same answer.
    ///
    /// # Errors
    /// [`PinError::ReadOnly`] if this cache does not hold the lock of its directory;
    /// [`PinError::NotADigest`] for a name that is not a digest, with nothing pinned;
    /// [`PinError::ReservedMount`] for the reserved mount id `hold`.
    pub fn pin(&self, mount: &str, tree: &str, sha256: &[String]) -> Result<PinAnswer, PinError> {
        not_reserved(mount)?;
        self.inner.pin(mount, tree, sha256)
    }

    /// Takes away every pin of `tree` of `mount`; gives the number of blobs it pinned.
    ///
    /// # Errors
    /// [`PinError::ReadOnly`] if this cache does not hold the lock of its directory.
    pub fn unpin(&self, mount: &str, tree: &str) -> Result<usize, PinError> {
        not_reserved(mount)?;
        self.inner.pins_writable()?;
        let owner = Owner {
            mount: mount.to_owned(),
            tree: tree.to_owned(),
        };
        Ok(locked(&self.inner.index).pins.unpin(&owner))
    }

    /// Takes away every pin that is not of a tree in `trees` of the mount `mount`; gives the
    /// number of trees whose pins it took away.
    ///
    /// # Errors
    /// [`PinError::ReadOnly`] if this cache does not hold the lock of its directory.
    pub fn pins_live(&self, mount: &str, trees: &[String]) -> Result<usize, PinError> {
        not_reserved(mount)?;
        self.inner.pins_writable()?;
        Ok(locked(&self.inner.index).pins.retain_live(mount, trees))
    }

    /// The bytes of the objects that are pinned: they are in the budget.
    #[must_use]
    pub fn pinned_bytes(&self) -> u64 {
        locked(&self.inner.index).pins.bytes()
    }
}
