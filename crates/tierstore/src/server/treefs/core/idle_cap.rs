//! The bound on the trees in memory that no run holds (`MOST_IDLE_TREE_BYTES`), and what the
//! mount tells the node of it, of the trees in memory and of the bounds of a tree's spans and pins
//! (`core/loaded.rs`).
//!
//! A tree is *idle* here when no run has it attached and no request is in flight on it: the map of
//! the trees and the look hold it, and at most a lookup's attachment (an implicit one,
//! `core/implicit.rs`) is on it. The bytes of the idle trees (`Tree::heap_bytes`, which counts a
//! list's keys, not the list mapped, budgeted by `fs.tree_list_ram_bytes`, and the spans and pins
//! the tree records, `Loaded::held_bytes`) are kept at or under the bound by taking the one that no
//! request has named for longest out of memory first. A tree that is idle with no attachment is
//! taken out with the steps of the sweep for idle trees ([`Core::drop_idle`]): marked as removed,
//! taken out of the map under the lifecycle lock, freed after it. A tree that only a lookup
//! attached is taken out the way the sweep ends that attachment (`Core::detach_idle`): its
//! implicit attachment ends under the lifecycle lock and the state lock together with the look at
//! when it was named, and the tree is unpinned after the lock is released, under the guard of
//! `Core::freeing`, so that a lookup that names it again attaches it again. A request that names a
//! tree taken out reads it again, as after the sweep, so the bound refuses nobody. A tree named
//! within the last [`RECENT_MS`] is never taken out for the bound, even when it is idle: a read that
//! was just made (a read-ahead, an implicit attach) finds its tree in memory, and the idle bytes
//! may pass the bound by the trees of that window.
//!
//! The bound is applied at the sweep, and after a read of a tree that no attach is in the middle
//! of: a read that finds the lifecycle lock taken (an attach, a detach or the restore of the
//! attachments holds it, and the restore waits for reads) leaves the trim to the next read or
//! sweep, so that no read waits for that lock; one that finds a hand-over waiting for the unpins
//! takes out no tree that a lookup attached, since its unpin would wait. A tree that a run has
//! attached or a request is on is never taken out for the bound: when every tree in memory is held,
//! a read is admitted all the same, and what is held is bounded by the attachments
//! (`MOST_ATTACHMENTS`) and the requests themselves.

use std::collections::BTreeSet;
use std::sync::atomic::Ordering;
use std::sync::{Arc, MutexGuard, RwLockReadGuard, TryLockError};

use crate::server::local_cache::fs_holders::Holder;
use crate::tree_manifest::TreeDigest;

use super::super::attach::Failure;
use super::implicit::ended_with;
use super::loaded::{MOST_PINNED, MOST_SPANS};
use super::memory::Gone;
use super::{Core, Loaded, locked};

/// How long after a request names a tree it is kept in memory for the bound, in milliseconds.
const RECENT_MS: u64 = 60_000;

/// What a trim took out of memory, which [`Core::finish_trim`] frees after every lock is released.
pub(super) struct Trimmed<'a> {
    /// The trees taken out of the map.
    gone: Vec<Gone>,
    /// How many of them a lookup alone had attached.
    implicit: usize,
    /// The trees whose attachment by a lookup ended, to be unpinned.
    ended: Vec<(u64, TreeDigest)>,
    /// The opens that failed under the attachments that ended, by tree.
    failed: Vec<(u64, TreeDigest, Vec<Failure>)>,
    /// Held until the trees of `ended` are unpinned (`Core::freeing`), when there are any.
    freeing: Option<RwLockReadGuard<'a, ()>>,
}

/// What the trees in memory hold, as the mount tells the node.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct TreeMemory {
    /// The bytes of the idle trees.
    idle: u64,
    /// The bytes of those of them that only a lookup attached.
    implicit: u64,
    /// The trees in memory.
    trees: usize,
    /// The bytes of every tree in memory.
    bytes: u64,
    /// The most spans any tree holds.
    spans: usize,
    /// The most pins any tree holds.
    pins: usize,
}

impl Core {
    /// The idle trees among `all`, the one no request has named for longest first. `all` is the
    /// only holder besides the map, so a tree with another holder is a request's.
    fn idle_trees<'a>(&self, all: &'a [(u64, Arc<Loaded>)]) -> Vec<(u64, &'a Arc<Loaded>)> {
        let state = self.state();
        let mut idle: Vec<(u64, u64, &Arc<Loaded>)> = all
            .iter()
            .filter(|(number, loaded)| {
                Arc::strong_count(loaded) <= 2 && !state.attachments.has_run(*number)
            })
            .map(|(number, loaded)| (loaded.used.load(Ordering::Acquire), *number, loaded))
            .collect();
        drop(state);
        idle.sort_by_key(|(used, number, _)| (*used, *number));
        idle.into_iter()
            .map(|(_, number, loaded)| (number, loaded))
            .collect()
    }

    /// Takes idle trees out of memory, the one named longest ago first and none named within
    /// [`RECENT_MS`], until the idle trees hold `most` bytes or fewer; what is to be freed after
    /// every lock is released. The caller holds the lifecycle lock and `all`, the trees as they
    /// were when it took the lock, and gives `freeing` if it may end the attachments of lookups
    /// (the guard of `Core::freeing`, which this keeps until the trees are unpinned): without it
    /// no tree that a lookup attached is taken out, nor while a successor takes over.
    fn trim_under<'a>(
        &self,
        _lifecycle: &MutexGuard<'_, ()>,
        all: &[(u64, Arc<Loaded>)],
        most: u64,
        freeing: Option<RwLockReadGuard<'a, ()>>,
    ) -> Trimmed<'a> {
        let may_end = freeing.is_some() && !self.is_held();
        let idle = self.idle_trees(all);
        let mut bytes: u64 = idle.iter().map(|(_, loaded)| loaded.held_bytes()).sum();
        let mut trimmed = Trimmed {
            gone: Vec::new(),
            implicit: 0,
            ended: Vec::new(),
            failed: Vec::new(),
            freeing,
        };
        let now = self.now();
        let mut chosen = Vec::new();
        let mut implicits = BTreeSet::new();
        for (number, loaded) in idle {
            if bytes <= most {
                break;
            }
            let recent =
                |at: u64| at.saturating_sub(loaded.used.load(Ordering::Acquire)) < RECENT_MS;
            let implicit = self.state().attachments.is_implicit_only(number);
            if implicit {
                if !may_end {
                    continue;
                }
                // Decided under the state lock a lookup of the tree stamps its use under
                // (`Core::used_if_attached`), as the sweep decides: the use is read under it.
                let mut state = self.state();
                if recent(self.now()) || !loaded.lookups.remove() {
                    continue;
                }
                let failures = state.attachments.remove_implicit(number);
                drop(state);
                trimmed.ended.push((number, loaded.digest));
                if !failures.is_empty() {
                    trimmed.failed.push((number, loaded.digest, failures));
                }
            } else if recent(now) || !loaded.lookups.remove() {
                continue;
            }
            bytes = bytes.saturating_sub(loaded.held_bytes());
            if implicit {
                let _ = implicits.insert(number);
            }
            chosen.push((number, Arc::clone(loaded)));
        }
        // All taken out with one change of the map (`Trees::take_out_all`). A lookup's attachment
        // ended above stays ended if the tree is not taken out here (another change of the map
        // came first): the tree is then an idle one with no attachment, as after the sweep's
        // `detach_idle`, and its next lookup attaches it again.
        trimmed.gone = self.unmap_all(chosen);
        trimmed.implicit = trimmed
            .gone
            .iter()
            .filter(|gone| implicits.contains(&gone.number()))
            .count();
        trimmed
    }

    /// Counts the trees taken out for the bound, says the opens that failed under the attachments
    /// that ended, frees the trees and unpins those a lookup alone had attached, with no lock but
    /// the guard of `Core::freeing` held; how many trees were taken out.
    fn finish_trim(&self, trimmed: Trimmed<'_>) -> usize {
        let Trimmed {
            gone,
            implicit,
            ended,
            failed,
            freeing,
        } = trimmed;
        let taken = gone.len();
        let counts = &self.trees.counts;
        let _ = counts
            .evicted
            .fetch_add(u64::try_from(taken).unwrap_or(u64::MAX), Ordering::AcqRel);
        let _ = counts.implicit_evicted.fetch_add(
            u64::try_from(implicit).unwrap_or(u64::MAX),
            Ordering::AcqRel,
        );
        for (number, digest, failures) in &failed {
            tracing::warn!("{}", ended_with((digest, *number), failures));
        }
        gone.into_iter().for_each(|gone| self.free(gone));
        self.free_trees(&ended);
        drop(freeing);
        taken
    }

    /// Brings the idle trees under the bound, waiting for the lifecycle lock; how many trees were
    /// taken out of memory. The sweep for idle trees calls it.
    pub(super) fn trim_idle(&self) -> usize {
        let most = self.trees.idle_cap();
        let all = self.trees.all();
        let trimmed = {
            let lifecycle = locked(&self.lifecycle);
            let freeing = self.freeing();
            self.trim_under(&lifecycle, &all, most, Some(freeing))
        };
        drop(all);
        self.finish_trim(trimmed)
    }

    /// [`Core::trim_idle`] for a read of a tree, which must not wait: nothing is done while the
    /// lifecycle lock is taken by another thread (module docs), and no tree a lookup attached is
    /// taken out while a hand-over waits for the unpins.
    pub(super) fn try_trim_idle(&self) -> usize {
        let most = self.trees.idle_cap();
        let all = self.trees.all();
        let trimmed = {
            let lifecycle = match self.lifecycle.try_lock() {
                Ok(lifecycle) => lifecycle,
                Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
                Err(TryLockError::WouldBlock) => return 0,
            };
            let freeing = match self.freeing.try_read() {
                Ok(freeing) => Some(freeing),
                Err(TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
                Err(TryLockError::WouldBlock) => None,
            };
            self.trim_under(&lifecycle, &all, most, freeing)
        };
        drop(all);
        self.finish_trim(trimmed)
    }

    /// What the trees in memory hold now.
    fn tree_memory(&self) -> TreeMemory {
        let all = self.trees.all();
        let idle = self.idle_trees(&all);
        let state = self.state();
        let implicit = idle
            .iter()
            .filter(|(number, _)| state.attachments.is_implicit_only(*number))
            .map(|(_, loaded)| loaded.held_bytes())
            .sum();
        drop(state);
        let idle: u64 = idle.iter().map(|(_, loaded)| loaded.held_bytes()).sum();
        self.trees.counts.idle_held.store(idle, Ordering::Release);
        TreeMemory {
            idle,
            implicit,
            trees: all.len(),
            bytes: all.iter().map(|(_, loaded)| loaded.held_bytes()).sum(),
            spans: all
                .iter()
                .map(|(_, loaded)| loaded.span_count())
                .max()
                .unwrap_or(0),
            pins: all
                .iter()
                .map(|(_, loaded)| loaded.pinned.len())
                .max()
                .unwrap_or(0),
        }
    }

    /// Tells the node the bytes of the idle trees against their bound and the trees taken out for
    /// it, those of the bytes that only a lookup attached and the trees of them taken out, the
    /// trees in memory and their bytes (which no bound holds: what a run attaches is bounded by
    /// the attachments), and the most spans and pins one tree holds against theirs with those not
    /// kept (`local_cache/fs_holders.rs`).
    pub(super) fn report_tree_memory(&self) {
        let memory = self.tree_memory();
        let counts = &self.trees.counts;
        let cap = usize::try_from(self.trees.idle_cap()).unwrap_or(usize::MAX);
        let bytes = |bytes: u64| usize::try_from(bytes).unwrap_or(usize::MAX);
        self.report_holder(
            Holder::IdleTreeBytes,
            (bytes(memory.idle), cap),
            counts.evicted.load(Ordering::Acquire),
        );
        self.report_holder(
            Holder::ImplicitTreeBytes,
            (bytes(memory.implicit), cap),
            counts.implicit_evicted.load(Ordering::Acquire),
        );
        self.report_holder(Holder::TreeHeapBytes, (bytes(memory.bytes), 0), 0);
        self.report_holder(Holder::TreesInMemory, (memory.trees, 0), 0);
        self.report_holder(
            Holder::TreeSpans,
            (memory.spans, MOST_SPANS),
            counts.spans_skipped.load(Ordering::Acquire),
        );
        self.report_holder(
            Holder::TreePins,
            (memory.pins, MOST_PINNED),
            counts.pins_skipped.load(Ordering::Acquire),
        );
    }
}

#[cfg(test)]
#[path = "idle_cap_tests.rs"]
mod tests;
