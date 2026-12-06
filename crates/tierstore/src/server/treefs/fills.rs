//! What the file system's core asks of the node's cache and tree store, which it calls in the
//! process that holds them ([`InProcess`](super::in_process::InProcess),
//! `docs/design/one-service.md`, section 1.5), and the values those requests are answered with.

use std::sync::Arc;
use std::time::Duration;

use tokio::runtime::Handle;

use crate::TreeDigest;
use crate::server::local_cache::LocalCache;
use crate::server::local_cache::attaches::Attach;
use crate::server::local_cache::attaches::commits::PutCommit;
use crate::server::local_cache::fs_bounds::FsBounds;
use crate::server::local_cache::fs_holders::HolderReport;
use crate::server::local_cache::opens::Opens;
use crate::server::local_cache::opens::requests::Requests;
use crate::server::local_cache::tree_lists::TreeLists;
use crate::server::local_cache::trees::{FlatTree, TreeStore};

use super::config::FsSettings;
use super::in_process::InProcess;

/// How long the core waits between two tries of the announcement of its placements
/// ([`InProcess::rest`]).
pub(super) const PAUSE: Duration = Duration::from_secs(1);

/// Why a request did not get its answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub(super) enum AskError {
    /// The request was not made: the core is held while a successor takes over (`core/live.rs`).
    #[error("the cache is not answering this mount while its successor takes over")]
    Unavailable,
    /// The request gave no answer in `fetch_timeout`.
    #[error("the cache gave no answer in time")]
    TimedOut,
    /// The cache of this process stayed read-only for the whole of `fetch_timeout`: another
    /// process holds the lock of its directory.
    #[error("the cache is read-only: another process holds the lock of its directory")]
    ReadOnly,
}

/// Where the mount reads the tree of a placement from.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum PlacedTree {
    /// The tree is the image of this digest, in the tree's directory of the cache directory.
    Image {
        /// The digest of the tree.
        tree: TreeDigest,
        /// The fs locations of the placement.
        paths: Vec<String>,
    },
    /// The tree, flattened.
    Flat(FlatTree),
}

/// Where a path of the mount is among the placements of the node.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Place {
    /// The fs location of the placement with this id, which the node now holds for the mount.
    Tree(String),
    /// A directory above a location.
    Dir,
    /// Nothing is there.
    Nothing,
}

/// The node's cache and tree store, called in this process.
#[derive(Clone)]
pub(super) struct Calls {
    /// The node's cache.
    pub cache: LocalCache,
    /// The node's tree store, if it has one.
    pub trees: Option<TreeStore>,
    /// The runtime the cache's work runs on.
    pub runtime: Handle,
}

impl Calls {
    /// The requests to these, each waiting at most `wait`, with the pauses of the core's tries
    /// taken by `pause`.
    fn asks(&self, wait: Duration, pause: Arc<dyn Fn(Duration) + Send + Sync>) -> Arc<InProcess> {
        let reached = (self.cache.clone(), self.trees.clone());
        Arc::new(InProcess::new(reached, self.runtime.clone(), wait, pause))
    }

    /// What the core of `settings` asks through: it waits `fs.fetch_timeout` for an answer, and
    /// sleeps between its tries.
    pub(super) fn core(&self, settings: &FsSettings) -> Arc<InProcess> {
        self.asks(settings.fetch_timeout, Arc::new(std::thread::sleep))
    }

    /// What the put directory asks through, for a caller that waits between its tries itself: it
    /// never pauses, and waits `answer_timeout` for an answer.
    #[cfg(any(target_os = "linux", test))]
    pub(super) fn puts(&self, answer_timeout: Duration) -> Arc<InProcess> {
        self.asks(answer_timeout, Arc::new(std::mem::drop::<Duration>))
    }
}

/// What the core tells the node for its metrics; the core does not wait for it to be told.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Report {
    /// The mount first looked into the tree at the fs location (`local_cache/starts.rs`).
    Started(String),
    /// A lookup attached a tree, or could not (`local_cache/attaches.rs`).
    Attached(Attach),
    /// The sizes of the maps the core bounds (`local_cache/fs_bounds.rs`).
    Bounds(FsBounds),
    /// A holder the mount bounds by a count, and what it holds (`local_cache/fs_holders.rs`).
    Holder(HolderReport),
    /// How long the mount's opens took, and how many wait now (`local_cache/opens.rs`); boxed,
    /// as it is far larger than the others.
    Opens(Box<Opens>),
    /// The tree lists the mount holds mapped (`local_cache/tree_lists.rs`).
    TreeLists(TreeLists),
    /// How long the requests of the mount's frontend took (`local_cache/requests.rs`); boxed, as
    /// it is far larger than the others.
    Requests(Box<Requests>),
    /// A commit of the put directory, and its parts (`local_cache/commits.rs`).
    PutCommitted(PutCommit),
}
