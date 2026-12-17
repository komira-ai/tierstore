//! The holds of the node's live placements on their packs, in the read path's entry store
//! ([`InProcStore::hold_packs`]). A placement that is alive (its lease has not ended, or a mount or
//! a read holds it) holds, by key, the packs its tree and every tree below it by digest are read
//! from, so a closed entry of one of them (one no process has open: every entry of a restarted node
//! before its mounts open their packs again, and every entry the instance an update took over from
//! let go of at the hand-over) stays on the volume for as long as a live placement holds it. The
//! entries no hold keeps are removed as before.
//!
//! Each placement has a holder of its own in the store (`ServedTrees::new_holder`). Its hold is
//! taken when the placement is made or read from the directory, and follows it: it lasts until the
//! lease ends, read on the cache's clock, so a lease that ends ends the hold with no sweep; with no
//! end while a mount or a read holds the placement; and it ends with the placement (released with
//! nothing holding it, or taken out of the store), or when the store is dropped. A change of a
//! placement costs the packs of that placement (a new hold) or none (a new end, an ended hold); only
//! a read of the directory looks at every placement. The store keeps each hold by its pack, so a
//! removal of closed entries looks at the holds of the packs it passes, never at every placement.
//!
//! The read path starts before the tree store is opened, so a cache node's store removes no closed
//! entry until the tree store has read its placements and taken their holds
//! ([`InProcStore::await_holds`], `large/stack.rs`), and, on a node with a mount provider, until
//! the provider has also held the groups of their trees again by name (`served/rebuild.rs`). Once
//! the store is dropped (the process stops) the holds are not known again, and no closed entry is
//! removed for want of a hold.
//!
//! [`InProcStore::hold_packs`]: tierstore_entry::inproc::InProcStore::hold_packs
//! [`InProcStore::await_holds`]: tierstore_entry::inproc::InProcStore::await_holds

use std::collections::BTreeSet;
use std::sync::Arc;

use tierstore_fetch_api::ids::{HolderId, PackKey};

use super::super::locked;
use super::TreeStore;
use super::location::{Location, PlacementId};
use super::state::{Placement, Shared, State};
use crate::TreeDigest;

/// The hold of a placement on its packs: its holder in the read path's store, and when it ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PackHold {
    holder: HolderId,
    /// When it ends, on the cache's clock; none: when the placement ends.
    until: Option<u64>,
}

/// The cache's clock, as the store reads the ends of the holds on.
struct CacheClock(Arc<dyn crate::Clock>);

impl tierstore_fetch_api::clock::Clock for CacheClock {
    fn now_ms(&self) -> u64 {
        self.0.now()
    }
}

/// How long `placement` holds its packs: with no end while a mount or a read holds it, until its
/// lease ends otherwise; not at all once it is released and nothing holds it.
fn hold_end(placement: &Placement) -> Option<Option<u64>> {
    if placement.held() {
        Some(None)
    } else {
        (!placement.released).then_some(Some(placement.expires_ms))
    }
}

impl TreeStore {
    /// Says to the read path attached to the cache, if one is, that the holds of the placements
    /// are known: those the store has read are taken (see the module). The read path's store
    /// knows its holds once the mount provider, if the node has one, has also rebuilt the holds
    /// of the trees placed before (`served/rebuild.rs`).
    pub(super) fn know_holds(&self) {
        if let Some(served) = self.shared.cache.served() {
            served.know_holds(self.holds_clock());
        }
    }

    /// The clock the ends of the placements' holds are read on: the cache's.
    pub(in crate::server) fn holds_clock(&self) -> Arc<dyn tierstore_fetch_api::clock::Clock> {
        Arc::new(CacheClock(self.shared.cache.inner.clock.clone()))
    }
}

impl Shared {
    /// Brings the hold of the placement `id` in line with it in `state` (see the module): taken
    /// when it is new, its end moved when the placement's moved, ended when the placement is gone
    /// or nothing keeps it. Nothing without a read path attached to the cache.
    pub(super) fn hold_placement(&self, state: &State, id: &PlacementId) {
        let Some(served) = self.cache.served() else {
            return;
        };
        let store = served.store();
        let mut holds = locked(&self.pack_holds);
        let placement = state.placements.get(id);
        let end = placement.and_then(|placement| hold_end(placement).map(|end| (placement, end)));
        match (holds.get(id).copied(), end) {
            (Some(hold), None) => {
                holds.remove(id);
                // A hold of no pack ends it: the placement's holder holds nothing else.
                store.hold_packs(hold.holder, BTreeSet::new(), None);
            }
            (None, Some((placement, until))) => {
                let holder = served.new_holder();
                store.hold_packs(holder, packs_of(state, &placement.tree), until);
                holds.insert(id.clone(), PackHold { holder, until });
            }
            (Some(hold), Some((_, until))) if hold.until != until => {
                store.hold_packs_until(hold.holder, until);
                holds.insert(id.clone(), PackHold { until, ..hold });
            }
            // No hold and none to take, or one that is as it was.
            _ => {}
        }
    }

    /// Brings the hold of every placement of `state` in line ([`Self::hold_placement`]), and ends
    /// those of the placements it no longer has: after the directory is read.
    pub(super) fn hold_placements(&self, state: &State) {
        let gone: Vec<PlacementId> = locked(&self.pack_holds)
            .keys()
            .filter(|id| !state.placements.contains_key(*id))
            .cloned()
            .collect();
        for id in gone.iter().chain(state.placements.keys()) {
            self.hold_placement(state, id);
        }
    }

    /// Tells the read path attached to the cache, if one is, that the sources at the paths of the
    /// placements whose lease ended are done with (`served/lease.rs`), unless a placement is at
    /// the path again: the tree's session, and with it the holds of its groups, ends once no
    /// other source holds it. Called with no lock of the store held: the read path asks the store,
    /// under its own lock, whether the path is placed again.
    pub(super) fn end_sources(&self) {
        let ended = std::mem::take(&mut *locked(&self.ended));
        let Some(served) = self.cache.served().filter(|_| !ended.is_empty()) else {
            return;
        };
        for path in ended {
            let key = Location::Fs { path: path.clone() }.key();
            served.end_source(&path, || !self.lock().table.contains_key(&key));
        }
    }

    /// Ends the hold of every placement, the holds not known first: the store is dropped.
    fn end_holds(&self) {
        let Some(served) = self.cache.served() else {
            return;
        };
        let store = served.store();
        store.await_holds();
        for (_, hold) in locked(&self.pack_holds).drain() {
            store.hold_packs(hold.holder, BTreeSet::new(), None);
        }
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        self.end_holds();
    }
}

/// The keys of the packs the files of `tree` and of every tree below it by digest are read from.
fn packs_of(state: &State, tree: &TreeDigest) -> BTreeSet<PackKey> {
    state
        .trees
        .get(tree)
        .into_iter()
        .flat_map(|info| &info.closure)
        .filter_map(|digest| state.trees.get(digest))
        .flat_map(|tree| tree.packs())
        .map(|key| PackKey(key.to_owned()))
        .collect()
}
