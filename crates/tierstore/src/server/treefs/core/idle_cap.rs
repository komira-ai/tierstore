//! The bound on the trees in memory that nothing holds (`MOST_IDLE_TREE_BYTES`), and what the
//! mount tells the node of it and of the bounds of a tree's spans and pins (`core/loaded.rs`).
//!
//! A tree is *idle* here when no run and no lookup has it attached and no request is in flight on
//! it: the map of the trees and the look hold it, and nothing else. The heap bytes of the idle
//! trees (`Tree::heap_bytes`, which counts a list's keys, not the list mapped, budgeted by
//! `fs.tree_list_ram_bytes`) are kept at or under the bound by taking the one that no request has
//! named for longest out of memory first, with the steps of the sweep for idle trees
//! ([`Core::drop_idle`]): marked as removed, taken out of the map under the lifecycle lock, freed
//! after it. A request that names a tree taken out reads it again, as after the sweep, so the
//! bound refuses nobody. A tree named within the last [`RECENT_MS`] is never taken out for the
//! bound, even when it is idle: a read that was just made (a read-ahead, an implicit attach) finds
//! its tree in memory, and the idle bytes may pass the bound by the trees of that window.
//!
//! The bound is applied at the sweep, and after a read of a tree that no attach is in the middle
//! of: a read that finds the lifecycle lock taken (an attach, a detach or the restore of the
//! attachments holds it, and the restore waits for reads) leaves the trim to the next read or
//! sweep, so that no read waits for that lock. A tree that is attached or in flight is never
//! taken out for the bound: when every tree in memory is held, a read is admitted all the same,
//! and what is held is bounded by the attachments and the requests themselves.

use std::sync::atomic::Ordering;
use std::sync::{Arc, MutexGuard, TryLockError};

use crate::server::local_cache::fs_holders::Holder;

use super::loaded::{MOST_PINNED, MOST_SPANS};
use super::memory::Gone;
use super::{Core, Loaded, locked};

/// How long after a request names a tree it is kept in memory for the bound, in milliseconds.
const RECENT_MS: u64 = 60_000;

impl Core {
    /// The idle trees among `all`, the one no request has named for longest first. `all` is the
    /// only holder besides the map, so a tree with another holder is a request's.
    fn idle_trees<'a>(&self, all: &'a [(u64, Arc<Loaded>)]) -> Vec<(u64, &'a Arc<Loaded>)> {
        let mut idle: Vec<(u64, u64, &Arc<Loaded>)> = all
            .iter()
            .filter(|(number, loaded)| Arc::strong_count(loaded) <= 2 && !self.attached(*number))
            .map(|(number, loaded)| (loaded.used.load(Ordering::Acquire), *number, loaded))
            .collect();
        idle.sort_by_key(|(used, number, _)| (*used, *number));
        idle.into_iter()
            .map(|(_, number, loaded)| (number, loaded))
            .collect()
    }

    /// Takes idle trees out of memory, the one named longest ago first and none named within
    /// [`RECENT_MS`], until the idle trees hold `most` heap bytes or fewer; what is to be freed after every lock is released. The caller
    /// holds the lifecycle lock and `all`, the trees as they were when it took the lock.
    fn trim_under(
        &self,
        _lifecycle: &MutexGuard<'_, ()>,
        all: &[(u64, Arc<Loaded>)],
        most: u64,
    ) -> Vec<Gone> {
        let idle = self.idle_trees(all);
        let mut bytes: u64 = idle
            .iter()
            .map(|(_, loaded)| loaded.tree.heap_bytes())
            .sum();
        let mut gone = Vec::new();
        let now = self.now();
        for (number, loaded) in idle {
            if bytes <= most {
                break;
            }
            if now.saturating_sub(loaded.used.load(Ordering::Acquire)) < RECENT_MS {
                continue;
            }
            if !loaded.lookups.remove() {
                continue;
            }
            if let Some(taken) = self.unmap(number, Arc::clone(loaded)) {
                bytes = bytes.saturating_sub(loaded.tree.heap_bytes());
                gone.push(taken);
            }
        }
        gone
    }

    /// Counts the trees taken out for the bound and frees them, with no lock held; how many.
    fn finish_trim(&self, gone: Vec<Gone>) -> usize {
        let taken = gone.len();
        let _ = self
            .trees
            .counts
            .evicted
            .fetch_add(taken as u64, Ordering::AcqRel);
        gone.into_iter().for_each(|gone| self.free(gone));
        taken
    }

    /// Brings the idle trees under the bound, waiting for the lifecycle lock; how many trees were
    /// taken out of memory. The sweep for idle trees calls it.
    pub(super) fn trim_idle(&self) -> usize {
        let most = self.trees.idle_cap();
        let all = self.trees.all();
        let gone = {
            let lifecycle = locked(&self.lifecycle);
            self.trim_under(&lifecycle, &all, most)
        };
        drop(all);
        self.finish_trim(gone)
    }

    /// [`Core::trim_idle`] for a read of a tree, which must not wait: nothing is done while the
    /// lifecycle lock is taken by another thread (module docs).
    pub(super) fn try_trim_idle(&self) -> usize {
        let most = self.trees.idle_cap();
        let all = self.trees.all();
        let gone = {
            let lifecycle = match self.lifecycle.try_lock() {
                Ok(lifecycle) => lifecycle,
                Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
                Err(TryLockError::WouldBlock) => return 0,
            };
            self.trim_under(&lifecycle, &all, most)
        };
        drop(all);
        self.finish_trim(gone)
    }

    /// The heap bytes of the idle trees now, and the most spans and the most pins any tree in
    /// memory holds.
    fn tree_memory(&self) -> (u64, usize, usize) {
        let all = self.trees.all();
        let idle: u64 = self
            .idle_trees(&all)
            .iter()
            .map(|(_, loaded)| loaded.tree.heap_bytes())
            .sum();
        let spans = all.iter().map(|(_, loaded)| loaded.span_count()).max();
        let pins = all.iter().map(|(_, loaded)| loaded.pinned.len()).max();
        (idle, spans.unwrap_or(0), pins.unwrap_or(0))
    }

    /// Tells the node the heap bytes of the idle trees against their bound and the trees taken
    /// out for it, and the most spans and pins one tree holds against theirs with those not kept
    /// (`local_cache/fs_holders.rs`).
    pub(super) fn report_tree_memory(&self) {
        let (idle, spans, pins) = self.tree_memory();
        let counts = &self.trees.counts;
        let cap = usize::try_from(self.trees.idle_cap()).unwrap_or(usize::MAX);
        let idle = usize::try_from(idle).unwrap_or(usize::MAX);
        self.report_holder(
            Holder::IdleTreeBytes,
            (idle, cap),
            counts.evicted.load(Ordering::Acquire),
        );
        self.report_holder(
            Holder::TreeSpans,
            (spans, MOST_SPANS),
            counts.spans_skipped.load(Ordering::Acquire),
        );
        self.report_holder(
            Holder::TreePins,
            (pins, MOST_PINNED),
            counts.pins_skipped.load(Ordering::Acquire),
        );
    }
}

#[cfg(test)]
#[path = "idle_cap_tests.rs"]
mod tests;
