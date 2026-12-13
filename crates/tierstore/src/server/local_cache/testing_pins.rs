//! The pins of the tests' cache: the calls a test makes in place of the tree store's, which
//! pins the packs of its trees through `Inner::pin`.

use super::pin_set::Owner;
use super::pins::PinError;
use super::{LocalCache, PinAnswer, locked};

impl LocalCache {
    /// Pins `blobs` for `tree` of the mount `mount`, as the tree store pins the packs of a tree
    /// (`Inner::pin`).
    pub(in crate::server) fn pin(
        &self,
        mount: &str,
        tree: &str,
        blobs: &[String],
    ) -> Result<PinAnswer, PinError> {
        self.inner.pin(mount, tree, blobs)
    }

    /// Takes away every pin of `tree` of `mount`; gives the number of blobs it pinned.
    pub(in crate::server) fn unpin(&self, mount: &str, tree: &str) -> Result<usize, PinError> {
        if !self.inner.read_write() {
            return Err(PinError::ReadOnly);
        }
        let owner = Owner {
            mount: mount.to_owned(),
            tree: tree.to_owned(),
        };
        Ok(locked(&self.inner.index).pins.unpin(&owner))
    }
}
