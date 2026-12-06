//! The first use of an entry loaded from the saved index (`saved_index`): its files are checked
//! then, not at the start.
//!
//! A start that loads the saved index reads no object's files: the index may be behind the
//! directory (the holder that wrote it ended in a crash after it changed an object, or a release
//! that does not write the index held the directory since). So every entry it loads is marked
//! unverified, and the first use of one checks it as a read-only cache checks a hit
//! (`stream::open_believed`), and an entry by extents has its manifest read again:
//!
//! - an object: its data file has the size of the entry, and its manifest (`<hex>.meta`) reads and
//!   says the size and the tag of the entry, and is not of origin `span`, which an earlier release
//!   made and this one does not keep (the entry takes the time the manifest says). A key named by
//!   its content is checked so too: a power cut can leave its data file without its manifest,
//!   which the scan at start would delete. Its bytes are the scrub's to hash, as they are of any
//!   object.
//! - an entry by extents: its data file has the object's size and its manifest (`<hex>.ext`) the
//!   key, the size and the tag of the entry; the ranges the manifest says replace those of the
//!   entry, since the manifest is written after the bytes and is what the file holds.
//!
//! An entry that passes is marked verified and is used as any other from then on. One that does
//! not is dropped, with its files, by a cache that holds the directory (`drop_if_unchanged`,
//! `drop_partial_of`: only if no fill of the name runs and the name is still the file that was
//! checked), and the use is a miss: what the upstream has is read again. A read-only cache drops
//! nothing; its use is a miss, and the next use checks again. The check of the directory that
//! runs behind the serving after a load (`reconcile`) makes the same check of every entry that no
//! use checked first.

use std::fs::File;
use std::sync::Arc;

use super::extents::files::{self as extent_files, ExtentSidecar};
use super::extents::map::ExtentMap;
use super::layout::{Name, Origin, Sidecar, data_path, meta_path};
use super::scrub::identity;
use super::{Inner, locked};

/// What the check of an entry found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Checked {
    /// No entry of the name was loaded and left unchecked: there was nothing to check.
    Nothing,
    /// The files are what the entry says; it is marked verified.
    Good,
    /// The files are not what the entry says; it was dropped if the cache may drop it.
    Bad,
}

impl Inner {
    /// Whether the object or the entry by extents `hex` was loaded from the saved index and not
    /// checked since.
    pub(super) fn unverified(&self, hex: &str) -> bool {
        let index = locked(&self.index);
        let partial = index.partials.get(hex).is_some_and(|entry| !entry.verified);
        index.unverified(hex) || partial
    }

    /// Checks the entries of `name` loaded from the saved index, if there are any, on a thread
    /// that may block, in the work lane of the blocking calls: see the module docs. A use that
    /// finds an entry [`Checked::Bad`] is a miss.
    pub(super) async fn check_loaded_name(self: &Arc<Self>, name: &Name) -> Checked {
        if !self.unverified(&name.hex) {
            return Checked::Nothing;
        }
        let (inner, hex) = (Arc::clone(self), name.hex.clone());
        let checking = crate::blocking::work(move || inner.check_loaded(&hex));
        // A check that panicked or was cancelled leaves the entry unchecked: the use is a miss.
        checking.await.unwrap_or(Checked::Bad)
    }

    /// [`check_loaded_name`](Self::check_loaded_name), on this thread.
    pub(super) fn check_loaded(&self, hex: &str) -> Checked {
        let whole = self.check_loaded_whole(hex);
        let partial = self.check_loaded_partial(hex);
        match (whole, partial) {
            (Checked::Bad, _) | (_, Checked::Bad) => Checked::Bad,
            (Checked::Nothing, Checked::Nothing) => Checked::Nothing,
            _ => Checked::Good,
        }
    }

    /// The check of the object `hex`, if it was loaded and not checked.
    fn check_loaded_whole(&self, hex: &str) -> Checked {
        let believed = {
            let index = locked(&self.index);
            index
                .get(hex)
                .filter(|entry| !entry.verified)
                .map(|entry| (entry.size, entry.tag.clone()))
        };
        let Some((size, tag)) = believed else {
            return Checked::Nothing;
        };
        let root = &self.config.path;
        // Held open until the drop has looked at the name again, so that its inode number cannot
        // have been given to a file put on the name meanwhile.
        let opened = File::open(data_path(root, hex)).and_then(|file| {
            let meta = file.metadata()?;
            Ok((file, meta))
        });
        let (found, sized) = match &opened {
            Ok((_, meta)) => (Some(identity(meta)), file_size(meta) == Some(size)),
            Err(_) => (None, false),
        };
        // Read after the data file was opened: a new version's manifest is renamed into place
        // before its data file is linked (see `stream::open_believed`).
        let manifest = if sized {
            std::fs::read(meta_path(root, hex))
                .ok()
                .and_then(|text| serde_json::from_slice::<Sidecar>(&text).ok())
                .filter(|manifest| (manifest.size, manifest.tag.as_str()) == (size, tag.as_str()))
                .filter(|manifest| manifest.origin == Origin::Object)
        } else {
            None
        };
        if let Some(manifest) = manifest {
            // Only the entry that was loaded is marked: one a fill made since is its own.
            let verifying = (size, tag.as_str(), manifest.modified);
            locked(&self.index).verify(hex, verifying);
            return Checked::Good;
        }
        // Dropped only if the name is still the file that was checked and no fill of it runs: an
        // object a fill put again since is another file.
        let _ = self.drop_if_unchanged(hex, found);
        drop(opened);
        Checked::Bad
    }

    /// The check of the entry by extents `hex`, if it was loaded and not checked.
    fn check_loaded_partial(&self, hex: &str) -> Checked {
        let loaded = {
            let index = locked(&self.index);
            index
                .partials
                .get(hex)
                .filter(|entry| !entry.verified)
                .map(|entry| (entry.serial, entry.object.clone()))
        };
        let Some((serial, object)) = loaded else {
            return Checked::Nothing;
        };
        let root = &self.config.path;
        let sized = std::fs::metadata(extent_files::data_of(root, hex))
            .ok()
            .and_then(|meta| file_size(&meta))
            == Some(object.size);
        let read = std::fs::read(extent_files::meta_of(root, hex)).ok();
        let manifest = read.and_then(|text| serde_json::from_slice::<ExtentSidecar>(&text).ok());
        let wanted = (true, object.key.as_str(), object.size, object.tag.as_str());
        let map = manifest
            .filter(|got| (sized, got.key.as_str(), got.size, got.tag.as_str()) == wanted)
            .and_then(|manifest| ExtentMap::from_pairs(&manifest.extents, manifest.size))
            .filter(|map| !map.is_empty());
        match map {
            Some(map) => {
                locked(&self.index).extent_verified(hex, serial, map);
                Checked::Good
            }
            None => {
                if self.read_write() {
                    self.drop_partial_of(hex, serial);
                }
                Checked::Bad
            }
        }
    }
}

/// The size of the file whose metadata is `meta`; none if it is not a file.
fn file_size(meta: &std::fs::Metadata) -> Option<u64> {
    meta.is_file().then_some(meta.len())
}

#[cfg(test)]
#[path = "loaded_tests.rs"]
mod tests;
