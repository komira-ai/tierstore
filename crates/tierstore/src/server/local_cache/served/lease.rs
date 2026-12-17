//! The end of a placement's lease in the read path (`docs/design/resource-budgets.md`, 5a.3, step
//! H4): a source whose placement's lease ended with no `Release` and no `Sweep` (an agent that
//! never came back) ends as a `Release` would end it, so the tree's session, and with it the holds
//! of its groups (or its hold by name, `rebuild.rs`), ends once no other source holds the tree.
//! The longest a hold outlives its agent is the lease (`trees.ttl_max`). The tree store tells the
//! read path once it has taken the placement out (`trees/named.rs`).
//!
//! The provider's record of the source stays: a `Mount` of it finds no placement and prepares the
//! source again, as for any source whose placement is gone.

use super::{ServedTrees, lock};

impl ServedTrees {
    /// Ends the source at `path`, whose placement's lease ended, as [`ServedTrees::release`] does,
    /// if `unplaced`, asked under the lock of the record, says no placement is at the path again
    /// (a new preparation of the source recorded meanwhile is kept). Whether it ended a source.
    pub(in crate::server) fn end_source(
        &self,
        path: &str,
        unplaced: impl FnOnce() -> bool,
    ) -> bool {
        let mut state = lock(&self.state);
        let Some(digest) = state.at.get(path).copied() else {
            return false;
        };
        if !unplaced() {
            return false;
        }
        state.at.remove(path);
        state.failed.remove(path);
        self.forget(&mut state, &digest, path);
        true
    }
}
