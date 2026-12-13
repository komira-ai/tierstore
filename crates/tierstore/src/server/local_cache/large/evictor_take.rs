//! The evictor's take of its lock, which counts the entries an earlier process left in
//! `packs-v2/`: made by the evictor's loop before its first pass, not by the start
//! (komira-ai/tierstore#893), and tried again by each pass of a process that did not get it.

use std::sync::Arc;

use tierstore_evict::{EvictConfig, Evictor, EvictorLock, SleepPause};
use tierstore_fetch_api::entry::{EntryInfo, EntryStore};

use super::super::pass::Evicting;
use super::{Stack, locked};

impl Stack {
    /// Returns once the evictor's loop has made its first take of the lock
    /// ([`Evicting::first_take`]), whether it got it or not.
    #[cfg(test)]
    pub(crate) async fn first_take(&self) {
        let mut took = self.evicting.first_take.subscribe();
        // The sender is the stack's own: it is not dropped while this waits.
        let _ = took.wait_for(|took| *took).await;
    }
}

impl Evicting {
    /// The first act of the evictor's loop, before its first pass: the take of the lock, and the
    /// line of the start that says the budget, the floor and whether this process is the evictor
    /// (`at_start`: the budget and the floor). The start does not make it: a take that gets the
    /// lock counts every entry an earlier process left in `packs-v2/` (after a crash, every entry
    /// of the volume), and the start serves while it does. Until it ends no pass runs, and a room
    /// asked for meanwhile waits for it.
    pub(super) fn first_take(&self, at_start: (u64, u8)) {
        let is_evictor = self.take_lock(&mut None);
        let space = self.disk.space(&self.root);
        let dir = self.packs.dir();
        super::super::limits::said_at_start(&self.cache, dir, at_start, space, is_evictor);
        #[cfg(test)]
        self.first_take.send_replace(true);
    }

    /// Takes the evictor lock if this process does not hold it yet, removing what the entries
    /// left by an earlier process take past the target when it does: whether it holds it now.
    /// The listing of the store's entries it takes to count the use is left in `infos`.
    pub(in crate::server::local_cache::large) fn take_lock(
        &self,
        infos: &mut Option<Vec<EntryInfo>>,
    ) -> bool {
        let mut evictor = locked(&self.evictor);
        if evictor.is_some() {
            return true;
        }
        let Ok(lock) = EvictorLock::acquire(&self.root) else {
            return false;
        };
        #[cfg(test)]
        if let Some(gate) = &self.before_count {
            gate();
        }
        let left = self.packs.count_left();
        let used = self.used_of(infos.get_or_insert_with(|| self.store.entries()));
        let target = self.target_of(used, self.lacking(0));
        let removed = self.packs.remove_closed(used.saturating_sub(target));
        tracing::info!(
            "tierstore: new cache: the evictor, after removing {} entries no process had open \
             ({} bytes), of {} more an earlier process left that it counted ({} bytes)",
            removed.entries,
            removed.bytes,
            left.entries,
            left.bytes
        );
        *evictor = Some(Evictor::new(
            self.store.clone(),
            lock,
            self.clock.clone(),
            Arc::new(SleepPause),
            // No grace window (see the module).
            EvictConfig {
                grace_ms: 0,
                ..EvictConfig::new(self.budget.full())
            },
            self.cache.clone(),
        ));
        true
    }
}
