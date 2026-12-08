//! The files of the trees served from the read path (`local_cache::served`): a placed tree whose
//! preparation read its L2 sidecar on a node whose cache has the read path. Its namespace is the
//! placed tree's, as for any placement (`core/placed.rs`), for the FUSE front and the NFS front
//! alike: lookups, attributes and listings are answered from it. Its files are read through the
//! tree's session, never through the cache:
//!
//! - the FUSE front (Linux): an open of one of its files is answered with a handle that names the
//!   tree's session and the file's index, with no request of the cache, and the frontend reads the
//!   file through the session (`node_fs.rs`), never through [`Core::read`];
//! - the NFS front (macOS), which opens nothing: a READ of the file finds its session and index by
//!   its inode ([`Core::served_file`]) and reads through the session (`nfs/fs.rs`), never through
//!   [`Core::blob_file`].
//!
//! The file's index in the session's tree is its index in the placed tree: the placed tree is the
//! version 2 projection of the same L2 list, whose entries are the L2 list's, byte for byte.
//!
//! A tree the read path knows may have no session open: one a process before this one placed,
//! which this process took over (a hand-over; the provider tells the read path of it,
//! `provider/serving.rs`), or one prepared with `trees.prepare_prefetch = "none"` that no `Mount`
//! has opened yet. The first open of one of its files opens the session ([`Core::served`]); an
//! open that is answered with no request of the cache (`core/now.rs`) is parked for it instead,
//! and so is a READ of the NFS front. A session that cannot be opened fails the open (or the
//! READ) with `EIO`: a file of a tree the read path serves is never read through the cache. A
//! handle the process before this one gave out for a file of such a tree is made again as a handle
//! of its session (`core/adopt.rs`). Once this instance has handed its trees over, no session is
//! opened again, and its files are read through the cache.

use std::sync::Arc;

use tierstore_fetch_api::list::NodeIndex;

use crate::server::local_cache::served::Session;
#[cfg(any(target_os = "macos", test))]
use crate::server::treefs::ino;
use crate::tree_manifest::EntryKind;

#[cfg(target_os = "linux")]
use super::Handle;
use super::{Core, Errno, Loaded};

/// An open file of a tree served from the read path.
pub(in crate::server::treefs) struct Served {
    /// The tree's session, held while the file is open.
    pub session: Arc<Session>,
    /// The file's index in the tree.
    pub node: NodeIndex,
    /// The file's inode.
    pub ino: u64,
}

impl std::fmt::Debug for Served {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Served")
            .field("node", &self.node)
            .field("ino", &self.ino)
            .finish_non_exhaustive()
    }
}

/// What the read path has of a file, with no request of the cache.
pub(in crate::server::treefs) enum Found<T> {
    /// The file's tree is served from the read path, and its session is open.
    Open(T),
    /// The file's tree is served from the read path, and its session is not open: opening it may
    /// wait.
    Unopened,
    /// The file is not read from the read path: an empty file, not a file, or its tree is not
    /// served from it.
    Not,
}

impl Core {
    /// The open of the file `index` of `loaded` (inode `ino`) through the read path, if its tree
    /// is placed, served from the read path, and the entry a file with bytes, with no request of
    /// the cache.
    pub(super) fn served_now(&self, loaded: &Loaded, index: u32, ino: u64) -> Found<Served> {
        let Some(location) = loaded.tree.location() else {
            return Found::Not;
        };
        let Some(entry) = loaded.tree.entry(index) else {
            return Found::Not;
        };
        if !matches!(entry.kind, EntryKind::File { size, .. } if size > 0) {
            return Found::Not;
        }
        let node = NodeIndex(u64::from(index));
        match self.fills.served(location) {
            Some(session) => Found::Open(Served { session, node, ino }),
            None if self.fills.unopened(location) => Found::Unopened,
            None => Found::Not,
        }
    }

    /// [`Core::served_now`], with the session of a tree whose session is not open opened
    /// (`InProcess::open_served`, which may wait for it).
    ///
    /// # Errors
    /// [`Errno::Io`], said on stderr, for a session that could not be opened now: a file of a
    /// tree the read path serves is never read through the cache.
    pub(super) fn served(
        &self,
        loaded: &Loaded,
        index: u32,
        ino: u64,
    ) -> Result<Option<Served>, Errno> {
        match self.served_now(loaded, index, ino) {
            Found::Open(served) => Ok(Some(served)),
            Found::Unopened => {
                let location = loaded.tree.location().unwrap_or_default();
                let session = self
                    .fills
                    .open_served(location)
                    .map_err(|why| self.unreadable(ino, 0, &why))?;
                let node = NodeIndex(u64::from(index));
                Ok(Some(Served { session, node, ino }))
            }
            Found::Not => Ok(None),
        }
    }

    /// The session and the file's index of the inode `ino` of a file, if it has bytes and its tree
    /// is served from the read path, with no request of the cache: what the NFS front reads it
    /// through, as it opens no handle. [`Found::Unopened`] when the session is to be opened first
    /// ([`Core::served_file`], on a thread that may wait).
    #[cfg(any(target_os = "macos", test))]
    pub(in crate::server::treefs) fn served_file_now(
        &self,
        ino: u64,
    ) -> Found<(Arc<Session>, NodeIndex)> {
        let (number, index) = ino::split(ino);
        let Ok(loaded) = self.tree(number) else {
            return Found::Not;
        };
        match self.served_now(&loaded, index, ino) {
            Found::Open(served) => Found::Open((served.session, served.node)),
            Found::Unopened => Found::Unopened,
            Found::Not => Found::Not,
        }
    }

    /// The same, with the session opened if it is not ([`Core::served`]): it may wait.
    ///
    /// # Errors
    /// As [`Core::served`].
    #[cfg(any(target_os = "macos", test))]
    pub(in crate::server::treefs) fn served_file(
        &self,
        ino: u64,
    ) -> Result<Option<(Arc<Session>, NodeIndex)>, Errno> {
        let (number, index) = ino::split(ino);
        let Ok(loaded) = self.tree(number) else {
            return Ok(None);
        };
        let served = self.served(&loaded, index, ino)?;
        Ok(served.map(|served| (served.session, served.node)))
    }

    /// The runtime the READs of a served tree park on, the longest one waits, and the longest once
    /// a drain of the reads began (`InProcess::parker`).
    #[cfg(target_os = "linux")]
    pub(in crate::server::treefs) fn parker(
        &self,
    ) -> (
        tokio::runtime::Handle,
        (std::time::Duration, std::time::Duration),
    ) {
        self.fills.parker()
    }

    /// The session and the file's index of the open file `fh`, if it is a file of a tree served
    /// from the read path.
    #[cfg(target_os = "linux")]
    pub(in crate::server::treefs) fn served_open(
        &self,
        fh: u64,
    ) -> Option<(Arc<Session>, NodeIndex)> {
        match self.handles.get(fh)?.as_ref() {
            Handle::Served(served) => Some((Arc::clone(&served.session), served.node)),
            _ => None,
        }
    }
}

#[cfg(test)]
#[path = "served_tests.rs"]
mod tests;
