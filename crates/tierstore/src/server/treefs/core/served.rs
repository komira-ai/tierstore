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

use std::sync::Arc;

use tierstore_fetch_api::list::NodeIndex;

use crate::server::local_cache::served::Session;
#[cfg(any(target_os = "macos", test))]
use crate::server::treefs::ino;
use crate::tree_manifest::EntryKind;

#[cfg(target_os = "linux")]
use super::Handle;
use super::{Core, Loaded};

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

impl Core {
    /// The open of the file `index` of `loaded` (inode `ino`) through the read path, if its tree
    /// is placed, served from the read path, and the entry a file with bytes.
    pub(super) fn served(&self, loaded: &Loaded, index: u32, ino: u64) -> Option<Served> {
        let location = loaded.tree.location()?;
        match loaded.tree.entry(index)?.kind {
            EntryKind::File { size, .. } if size > 0 => {}
            _ => return None,
        }
        let session = self.fills.served(location)?;
        Some(Served {
            session,
            node: NodeIndex(u64::from(index)),
            ino,
        })
    }

    /// The session and the file's index of the inode `ino` of a file, if it has bytes and its tree
    /// is served from the read path: what the NFS front reads it through, as it opens no handle.
    #[cfg(any(target_os = "macos", test))]
    pub(in crate::server::treefs) fn served_file(
        &self,
        ino: u64,
    ) -> Option<(Arc<Session>, NodeIndex)> {
        let (number, index) = ino::split(ino);
        let loaded = self.tree(number).ok()?;
        let served = self.served(&loaded, index, ino)?;
        Some((served.session, served.node))
    }

    /// The runtime the READs of a served tree park on, and the longest one waits
    /// (`fs.fetch_timeout`).
    #[cfg(target_os = "linux")]
    pub(in crate::server::treefs) fn parker(
        &self,
    ) -> (tokio::runtime::Handle, std::time::Duration) {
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
