//! The packs the node's live placements name, which the read path's removal of closed entries
//! keeps ([`InProcStore::keep_packs`]): a closed entry is one no process has open, such as every
//! entry of a restarted node before its mounts open their packs again, and every entry the
//! instance an update took over from let go of at the hand-over. A pack named by a placement that
//! is alive (its lease has not ended, or a mount or a read holds it) is one a running job may read
//! next, so its entry is kept, whole, until no live placement names it; the others are removed as
//! before. The placements and the trees are the store's, in memory, read from the directory at
//! the start: no file is read to answer.
//!
//! The read path starts before the tree store is opened, so the cache node's store keeps every
//! closed entry until the tree store has read its placements and says which packs it names
//! (`large/stack.rs`). A store dropped (the process stops) names none it could answer for: the
//! entry store keeps every closed entry again.
//!
//! [`InProcStore::keep_packs`]: tierstore_entry::inproc::InProcStore::keep_packs

use std::collections::BTreeSet;
use std::sync::Arc;

use tierstore_fetch_api::ids::PackKey;

use super::TreeStore;
use super::state::{Shared, State};

impl TreeStore {
    /// Has the entry store of the read path attached to the cache, if one is, keep the closed
    /// entries of the packs this store's live placements name, from now on (see the module).
    pub(super) fn keep_named_packs(&self) {
        let Some(served) = self.shared.cache.served() else {
            return;
        };
        let open = Arc::downgrade(&self.shared);
        served.keep_packs(Arc::new(move || {
            open.upgrade().map(|shared| shared.named_packs())
        }));
    }

    /// The keys of the packs the live placements name (see the module).
    #[cfg(test)]
    pub(in crate::server) fn named_packs(&self) -> BTreeSet<PackKey> {
        self.shared.named_packs()
    }
}

impl Shared {
    /// The keys of the packs the files of the live placements' trees are read from: each
    /// placement alive now (a lease that has not ended, or a holder), its tree and every tree
    /// below it by digest.
    fn named_packs(&self) -> BTreeSet<PackKey> {
        let now = self.now();
        let guard = self.lock();
        let state: &State = &guard;
        state
            .placements
            .values()
            .filter(|placement| placement.retained(now))
            .filter_map(|placement| state.trees.get(&placement.tree))
            .flat_map(|tree| &tree.closure)
            .filter_map(|digest| state.trees.get(digest))
            .flat_map(|tree| tree.packs())
            .map(|key| PackKey(key.to_owned()))
            .collect()
    }
}
