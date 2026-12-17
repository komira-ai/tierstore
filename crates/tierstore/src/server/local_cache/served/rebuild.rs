//! The holds of the trees a process before this one placed, rebuilt by name
//! (`docs/design/resource-budgets.md`, 5a.6, step H4), and the event that says they are.
//!
//! **By name.** The mount clients of the served trees run in this process (`connect.rs`), so a
//! restart ends them with their holds, and a hand-over ends every holder at `ready` (`hand.rs`).
//! When the mount provider's `resume` finds a source placed before (`provider/serving.rs`), the
//! tree's groups are held again here, with no session and no read: every group of cells its reads
//! and its Prepare's plan cover (`reserve::holds_of`), under a holder of their own registered as a
//! session's (`holders.rs`), and charged as the cache's bytes in use once, as a session's hold is.
//! The first session of the tree takes them over: it holds the same groups before this hold ends,
//! so nothing of them is charged twice and no instant leaves them held by nobody. The hold ends
//! with the tree's last source (a `Release`, a `Sweep`, the end of its placement's lease) or at the
//! hand-over. A hold the budget refuses is not taken, and the log says so: the evictor may then let
//! go of the tree's cells, which its next `Mount` fetches again.
//!
//! **The event.** No closed entry is removed and no cell evicted until the holds are rebuilt: the
//! read path's store keeps every closed entry while its holds are not known
//! (`InProcStore::await_holds`), and the evictor's shedder lets nothing go
//! ([`ServedTrees::holds_rebuilt`], `large/pass.rs`), so a writer that asks for room meanwhile is
//! refused for the bytes. The holds are rebuilt once the tree store has read its placements
//! ([`ServedTrees::know_holds`]) and no pass of `resume` runs: the first pass of a process with a
//! mount provider ([`ServedTrees::rebuild_ahead`] at its start), and the pass each take of the
//! cache's write role starts (the successor of a hand-over), each a [`Rebuilding`] from its start
//! until it ends. A process with no mount provider knows its holds once its tree store has read
//! its placements. Once the trees are handed over the holds are never said known again: the
//! instance taken over from cannot see the holds its successor rebuilt, so from `ready` until it
//! exits it removes and evicts nothing (`hand.rs`).

use std::sync::Arc;

use tierstore_fetch_api::clock::Clock;
use tierstore_list::TreeListL2;

use super::reserve::{Holding, holds_of};
use super::{Known, ServedTrees, lock};
use crate::TreeDigest;

/// Whether the holds are rebuilt (see the module), under one lock.
#[derive(Default)]
pub(super) struct Rebuild {
    /// A first pass of `resume` is to come: set at the start of a process with a mount provider.
    ahead: bool,
    /// The passes of `resume` under way.
    passes: u32,
    /// The clock the tree store reads the ends of its placements' holds on, once it has read
    /// them: none before.
    clock: Option<Arc<dyn Clock>>,
}

impl Rebuild {
    /// Whether no pass of `resume` is to come or under way.
    fn idle(&self) -> bool {
        !self.ahead && self.passes == 0
    }
}

/// A pass of `resume` under way ([`ServedTrees::rebuilding`]): once the last ends, the holds are
/// rebuilt.
pub(in crate::server) struct Rebuilding(Arc<ServedTrees>);

impl Drop for Rebuilding {
    fn drop(&mut self) {
        let mut rebuild = lock(&self.0.rebuild);
        rebuild.passes = rebuild.passes.saturating_sub(1);
        rebuild.ahead = false;
        self.0.know_if_rebuilt(&rebuild);
    }
}

impl ServedTrees {
    /// Says that a mount provider will rebuild the holds: until its first pass of `resume` ends,
    /// nothing is removed or evicted (see the module). Called at the start, before the tree store
    /// reads its placements.
    pub(in crate::server) fn rebuild_ahead(&self) {
        let mut rebuild = lock(&self.rebuild);
        rebuild.ahead = true;
        self.store.await_holds();
    }

    /// Says that the tree store has read its placements, and that it reads the ends of their holds
    /// on `clock`: the holds are known once no pass of `resume` is to come or under way.
    pub(in crate::server) fn know_holds(&self, clock: Arc<dyn Clock>) {
        let mut rebuild = lock(&self.rebuild);
        rebuild.clock = Some(clock);
        self.know_if_rebuilt(&rebuild);
    }

    /// Begins a pass of `resume`, whose tree store reads the ends of its placements' holds on
    /// `clock`: nothing is removed or evicted until it ends, with the [`Rebuilding`] given.
    pub(in crate::server) fn rebuilding(self: &Arc<Self>, clock: Arc<dyn Clock>) -> Rebuilding {
        let mut rebuild = lock(&self.rebuild);
        rebuild.passes += 1;
        rebuild.clock.get_or_insert(clock);
        self.store.await_holds();
        Rebuilding(self.clone())
    }

    /// Whether the holds are rebuilt, so the evictor may let go of what no hold keeps: no pass of
    /// `resume` is to come or under way, and the trees are not handed over.
    pub(in crate::server) fn holds_rebuilt(&self) -> bool {
        lock(&self.rebuild).idle() && !self.is_handed()
    }

    /// Says the holds known to the store once they are rebuilt and the tree store has read its
    /// placements; never once the trees are handed over.
    fn know_if_rebuilt(&self, rebuild: &Rebuild) {
        if let (true, Some(clock)) = (rebuild.idle(), &rebuild.clock)
            && !self.is_handed()
        {
            self.store.holds_known(clock.clone());
        }
    }

    /// Holds by name the tree of `known`, `digest`, which a source placed before records, unless
    /// a session or a hold by name holds it already (see the module). Called under the lock of the
    /// record, so a hand-over, which takes the holds by name under it, never misses one.
    pub(super) fn hold_inherited(&self, digest: &TreeDigest, known: &mut Known) {
        if known.session.is_none() && known.by_name.is_none() {
            known.by_name = self.hold_by_name(digest, &known.list);
        }
    }

    /// Holds by name every group of the tree `digest` whose L2 list is `list` (see the module):
    /// the hold, or none when the budget refuses it.
    fn hold_by_name(
        &self,
        digest: &TreeDigest,
        list: &Arc<TreeListL2<Vec<u8>>>,
    ) -> Option<Holding> {
        let holder = self.new_holder();
        self.holders.add(holder, *digest, self.clock.now_ms());
        let holding = Holding::new(self.store.clone(), self.holders.clone(), holder);
        let holds = holds_of(list, &self.plan);
        let paid = self.store.limits().empty_reservation();
        match self.store.hold_tree(holder, &holds, paid) {
            Ok(_left) => Some(holding),
            Err(error) => {
                tracing::warn!(
                    "tierstore: the tree {digest} placed before this process is not held until \
                     its next Mount: {error}"
                );
                None
            }
        }
    }
}
