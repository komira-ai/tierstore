//! The attachments: which trees a lookup has attached with no run.
//!
//! A lookup that finds the tree of a placement at its fs location attaches the tree with no run (an
//! implicit attachment), which ends when the tree has been idle for `fs.tree_idle_secs`
//! (`core/implicit.rs`). A tree is attached while a lookup has it attached. The attachments are in
//! memory only: a start has none, and a lookup attaches again.
//!
//! No tree is attached for a run: a client's `attach <digest> for <run>` is refused (`control.rs`),
//! so the attachments file earlier releases kept in the runtime directory is neither read nor
//! written; it is left where it is, for a release that reads it.

use std::collections::BTreeMap;

use crate::tree_manifest::TreeDigest;

/// The attachments of the trees a lookup attached.
#[derive(Debug, Default)]
pub(super) struct Attachments {
    /// The trees a lookup attached with no run, by tree number.
    implicit: BTreeMap<u64, TreeDigest>,
}

impl Attachments {
    /// Whether a lookup attached the tree `number`.
    pub(super) fn is_attached(&self, number: u64) -> bool {
        self.implicit.contains_key(&number)
    }

    /// Records that a lookup attached the tree `number`, `digest`, with no run; an implicit
    /// attachment it has already is kept.
    pub(super) fn add_implicit(&mut self, number: u64, digest: TreeDigest) {
        let _ = self.implicit.entry(number).or_insert(digest);
    }

    /// Ends the implicit attachment of the tree `number`.
    pub(super) fn remove_implicit(&mut self, number: u64) {
        let _ = self.implicit.remove(&number);
    }

    /// The trees a lookup attached, with their digests, by number.
    pub(super) fn implicit(&self) -> Vec<(u64, TreeDigest)> {
        self.implicit
            .iter()
            .map(|(number, digest)| (*number, *digest))
            .collect()
    }

    /// The trees attached now, by digest.
    pub(super) fn trees(&self) -> Vec<TreeDigest> {
        let mut trees: Vec<TreeDigest> = self.implicit.values().copied().collect();
        trees.sort_by_key(ToString::to_string);
        trees.dedup();
        trees
    }
}

#[cfg(test)]
#[path = "attach_tests.rs"]
mod tests;
