//! `tierstore tree delete <id>` (`docs/design/trees-for-users.md`, section 5.5): makes a tree
//! expired, so that the next collection deletes it.
//!
//! 1. A HEAD of the tree's manifest, `<folder>l2/<id>`: a tree with none is refused, and nothing is
//!    written.
//! 2. The root of the time 0, `<folder>roots/<id>/00000000000000000000`, written create-only.
//! 3. Every other root of the tree deleted, read from a listing of `<folder>roots/<id>/`.
//!
//! The order matters: a tree with no root counts as kept, so the tree is never without a root.
//! A delete stopped after its first write leaves the tree in use under its other roots, says so,
//! and run again finishes. A put of the tree whose root is written after the delete's deletes keeps
//! the tree, and one written before is deleted with the rest: the later wish wins. The delete takes
//! no lock: a collection never deletes the root of the time 0 of a tree in use, so a collection
//! beside a delete never leaves the tree with no root either. Each request is tried again as a
//! put's is; the key must be allowed to delete under the folder.

use super::tree_put::{Expiry, PutError, Sender, root_expiry};
use crate::TreeDigest;

/// Why a delete did not finish.
#[derive(Debug, thiserror::Error)]
pub(super) enum DeleteError {
    /// The store has no manifest of the tree.
    #[error("no tree {0} in this store")]
    NoTree(TreeDigest),
    /// A request failed before the root of the time 0 was written: nothing changed.
    #[error("{0}")]
    Before(PutError),
    /// A request failed after the root of the time 0 was written.
    #[error("{source}; the tree is still kept by its other roots: run tree delete again")]
    After {
        /// The failure.
        source: PutError,
    },
}

/// Makes tree `id` expired with the requests `requests`. The roots it deleted.
///
/// # Errors
/// A tree that is not in the store, or the first request that failed.
pub(super) async fn delete(
    requests: &Sender<'_>,
    id: &TreeDigest,
) -> Result<Vec<String>, DeleteError> {
    let manifest = requests.folder.cell_index_key(id);
    let before = DeleteError::Before;
    if requests.look(&manifest).await.map_err(before)?.is_none() {
        return Err(DeleteError::NoTree(*id));
    }
    let folder = format!("{}roots/{id}/", requests.folder.prefix());
    let zero = format!("{folder}{}", Expiry::At(0).name());
    requests.create_empty(&zero).await.map_err(before)?;
    let after = |source| DeleteError::After { source };
    let names = requests.names(&folder).await.map_err(after)?;
    let mut deleted = Vec::new();
    for key in names {
        let other = key
            .strip_prefix(&folder)
            .and_then(root_expiry)
            .is_some_and(|expiry| expiry != 0);
        if other {
            requests.remove(&key).await.map_err(after)?;
            deleted.push(key);
        }
    }
    Ok(deleted)
}

#[cfg(test)]
#[path = "tree_delete_tests.rs"]
mod tests;
