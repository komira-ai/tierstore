//! The trees placed by the instance this one took over from (`docs/design/one-service.md`
//! section 3.2), taken over into this instance's read path at the first read of one of their
//! files.
//!
//! The read path learns a tree at a `Prepare` ([`ServedTrees::known`], `provider/serving.rs`),
//! and a file of a placed tree is read only through its tree's session (`treefs/core/served.rs`).
//! An instance an update started prepared none of the trees placed before it: their placements
//! are in the node's tree store, which both instances share, and the node's mount shows them, but
//! this instance's read path does not know them. So the first open (FUSE) or READ (NFS) of one of
//! their files that finds no session takes the tree over: it reads the tree's L2 sidecar as a
//! `Prepare` does (the sidecar of the placement's digest, through the cache), records the source
//! as holding it, and opens the tree's session. A later read of the tree finds that session.
//!
//! The adoption is the read's: it is waited for as the read waits for the cache (once the cache
//! is read-write, at most `fs.fetch_timeout`), and a failure fails that read with `EIO`; the next
//! read tries again. A sidecar that could not be read or is refused leaves the source unknown; a
//! session that could not be opened leaves it known, as a failed `Mount` does, so the next read
//! only opens the session again.

use std::sync::Arc;

use futures::StreamExt as _;
use tierstore_list::{OpenError, TreeListL2};

use super::{ServeError, ServedTrees, Session, lock};
use crate::server::local_cache::LocalCache;
use crate::{Backend as _, Error, MAX_TREE_LIST_BYTES, TreeDigest};

/// Why a tree placed before this instance could not be taken over into its read path.
#[derive(Debug, thiserror::Error)]
pub(in crate::server) enum AdoptError {
    /// The node's cache serves no tree from the read path.
    #[error("the cache serves no tree from the read path")]
    NoReadPath,
    /// The tree's L2 sidecar could not be read.
    #[error("the L2 sidecar {key} was not read: {why}")]
    Read {
        /// The sidecar's key.
        key: String,
        /// What the cache said.
        why: Error,
    },
    /// The tree's L2 sidecar is larger than any tree list.
    #[error("the L2 sidecar {key} is over {} bytes", MAX_TREE_LIST_BYTES)]
    TooLarge {
        /// The sidecar's key.
        key: String,
    },
    /// The tree's L2 sidecar is missing, or is not the list of the tree.
    #[error("the L2 sidecar {key} is refused: {why}")]
    Refused {
        /// The sidecar's key.
        key: String,
        /// Why it is refused.
        why: OpenError,
    },
    /// The tree's session could not be opened.
    #[error(transparent)]
    Serve(#[from] ServeError),
}

impl ServedTrees {
    /// Whether the source at `path` is known to hold the tree `digest`.
    fn holds_tree(&self, path: &str, digest: &TreeDigest) -> bool {
        lock(&self.state).at.get(path) == Some(digest)
    }
}

impl LocalCache {
    /// The session of the tree `digest` placed at `path` under the node's mount: the one open, or
    /// one opened now, after the tree's L2 sidecar is read and the source recorded as holding the
    /// tree if the read path did not know it (see the module).
    ///
    /// # Errors
    /// [`AdoptError`]: no read path, a sidecar that could not be read or is refused, or a session
    /// that could not be opened (as after this instance handed its trees over).
    pub(in crate::server) async fn adopt_served(
        &self,
        path: &str,
        digest: TreeDigest,
    ) -> Result<Arc<Session>, AdoptError> {
        let served = Arc::clone(self.served().ok_or(AdoptError::NoReadPath)?);
        if !served.holds_tree(path, &digest) {
            let key = self.config().content_addressed.cell_index_key(&digest);
            let fetched = match self.read_whole(&key, MAX_TREE_LIST_BYTES).await {
                Ok(Some(bytes)) => Some(bytes),
                Ok(None) => return Err(AdoptError::TooLarge { key }),
                Err(Error::NotFound(_)) => None,
                Err(why) => return Err(AdoptError::Read { key, why }),
            };
            let list = TreeListL2::open_sidecar(fetched, digest.as_bytes())
                .map_err(|why| AdoptError::Refused { key, why })?;
            served.known(digest, path, Arc::new(list));
        }
        Ok(served.open(&digest).await?)
    }

    /// The object `key`, or none if it is over `most` bytes: none of it is read then. It is
    /// opened as the S3 front opens an object ([`Backend::open_read`](crate::Backend::open_read)):
    /// one GET of the store when the cache does not hold it, whose bytes are given as they arrive
    /// and copied into the cache beside the read, with no HEAD before or after it and no wait for
    /// the copy.
    ///
    /// # Errors
    /// What the cache, or the store behind it, said.
    pub(in crate::server) async fn read_whole(
        &self,
        key: &str,
        most: usize,
    ) -> Result<Option<Vec<u8>>, Error> {
        let opened = self.open_read(key, None).await?;
        let size = usize::try_from(opened.served()).ok();
        let Some(size) = size.filter(|size| *size <= most) else {
            return Ok(None);
        };
        let mut body = opened.body;
        let mut bytes = Vec::with_capacity(size);
        while let Some(chunk) = body.next().await {
            bytes.extend_from_slice(&chunk?);
        }
        Ok(Some(bytes))
    }
}
