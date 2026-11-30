//! The attachments: which trees a lookup has attached with no run, and the opens under each that
//! failed.
//!
//! A lookup that finds the tree of a placement at its fs location attaches the tree with no run (an
//! implicit attachment), which ends when the tree has been idle for `fs.tree_idle_secs`
//! (`core/implicit.rs`). A tree is attached while a lookup has it attached. The opens that failed
//! are recorded on the attachment of the tree, and said on stderr when the implicit attachment
//! ends. The attachments are in memory only: a start has none, and a lookup attaches again.
//!
//! No tree is attached for a run: a client's `attach <digest> for <run>` is refused (`control.rs`),
//! so the attachments file earlier releases kept in the runtime directory is neither read nor
//! written; it is left where it is, for a release that reads it.

use std::collections::BTreeMap;

use crate::tree_manifest::TreeDigest;

/// An open that failed: the path of the file in the tree, the SHA-256 of the file's contents and
/// the words of the cache's answer to the fill, or what else failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Failure {
    /// The path of the file in the tree.
    pub path: String,
    /// The SHA-256 of the file's contents.
    pub digest: String,
    /// The words of the cache's answer to the fill, or what else failed.
    pub reason: String,
}

/// One lookup's attachment of one tree.
#[derive(Debug)]
struct Attached {
    digest: TreeDigest,
    /// The failures since the attach, by path, so that a file opened again is one failure.
    failures: BTreeMap<String, Failure>,
}

impl Attached {
    fn new(digest: TreeDigest) -> Self {
        Self {
            digest,
            failures: BTreeMap::new(),
        }
    }
}

/// The attachments of the trees a lookup attached.
#[derive(Debug, Default)]
pub(super) struct Attachments {
    /// The trees a lookup attached with no run, by tree number.
    implicit: BTreeMap<u64, Attached>,
}

impl Attachments {
    /// Whether a lookup attached the tree `number`.
    pub(super) fn is_attached(&self, number: u64) -> bool {
        self.implicit.contains_key(&number)
    }

    /// Records that a lookup attached the tree `number`, `digest`, with no run; an implicit
    /// attachment it has already keeps its failures.
    pub(super) fn add_implicit(&mut self, number: u64, digest: TreeDigest) {
        let _ = self
            .implicit
            .entry(number)
            .or_insert_with(|| Attached::new(digest));
    }

    /// Ends the implicit attachment of the tree `number`; the opens that failed under it, by path.
    pub(super) fn remove_implicit(&mut self, number: u64) -> Vec<Failure> {
        self.implicit
            .remove(&number)
            .map(|got| got.failures.into_values().collect())
            .unwrap_or_default()
    }

    /// The trees a lookup attached, with their digests, by number.
    pub(super) fn implicit(&self) -> Vec<(u64, TreeDigest)> {
        self.implicit
            .iter()
            .map(|(number, got)| (*number, got.digest))
            .collect()
    }

    /// The trees attached now, by digest.
    pub(super) fn trees(&self) -> Vec<TreeDigest> {
        let mut trees: Vec<TreeDigest> = self.implicit.values().map(|got| got.digest).collect();
        trees.sort_by_key(ToString::to_string);
        trees.dedup();
        trees
    }

    /// Records `failure` in the attachment of the tree `number`, if a lookup attached it.
    pub(super) fn fail(&mut self, number: u64, failure: &Failure) {
        if let Some(got) = self.implicit.get_mut(&number) {
            let _ = got.failures.insert(failure.path.clone(), failure.clone());
        }
    }
}

#[cfg(test)]
#[path = "attach_tests.rs"]
mod tests;
