//! What the core reports to the process's resource manager (`tierstore-limits`), given at the
//! start (`Core::use_limits`). Each bound stays where it is checked, and nothing on a request's
//! path calls the manager unless the bound is reached; the manager reads what is held when
//! `/metricz` is rendered.
//!
//! - **Spans** ([`Resource::TreeSpans`]): the budget is the bound of one tree, which the process
//!   derived at start from its memory (`server/limits_tables.rs`) and the core takes from the
//!   manager for every tree ([`Counts::most_spans`](super::loaded::Counts)), and what is held the
//!   most entries one tree in memory has, so the account says how near the
//!   fullest tree is to its bound. Those whose pack's file is open are in use; the rest are what
//!   the bound drops first to make room. A span not kept at the bound is a refusal.
//! - **The bytes of the idle trees** ([`Resource::IdleTreeBytes`]): the budget is the core's cap
//!   ([`MOST_IDLE_TREE_BYTES`]), what is held the bytes the core last summed for it
//!   (`Core::tree_memory`, at each report to the node and at each trim of the idle trees); none of
//!   it is in use, since nothing holds an idle tree. A tree the cap takes out is not a refusal (a
//!   read is never refused for it): the core counts those for itself and exports no count of them.
//! - **The known directories** ([`Resource::KnownDirs`]): the map's bound and its entries, all in
//!   use. The map is a cache that is cleared whole at its bound and filled again from the
//!   locations (`core/bounded.rs`); a clear is not a refusal and stays counted where it was.
//! - **The reads of placed trees that are not an image** ([`Resource::TreeReads`]): the permits and
//!   the reads that hold one; each read that finds none counts as a wait, never as a refusal.
//! - **The files of the cache the core holds open** ([`Resource::Descriptors`]): one descriptor
//!   each, however many handles share it. No constant bounds them (a handle is the kernel's), so
//!   the core's carve-out of the descriptors (user [`FS_CORE`]) is what it holds, set again at each
//!   look around (`Core::look_around`): the elastic pool's budget is what the process has less
//!   what the core holds open now.

use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};

use tierstore_limits::{Manager, Resource};

#[cfg(doc)]
use super::loaded::MOST_IDLE_TREE_BYTES;
use super::{Core, locked};

/// The user of the carve-out of the descriptors that the core's open files of the cache are.
const FS_CORE: &str = "fs_core";

/// The process's resource manager, once the core is given it, for a bound that tells it of a
/// refusal or a wait it sees; before that (or in a test that gives none) the bound tells nobody.
#[derive(Debug, Default)]
pub(super) struct Noted(OnceLock<Manager>);

impl Noted {
    /// Tells `manager` from now on; a second manager is not taken (one core, one process).
    pub(super) fn set(&self, manager: &Manager) {
        let _first = self.0.set(manager.clone());
    }

    /// Counts a refusal of `resource`, if a manager is given.
    pub(super) fn refused(&self, resource: Resource) {
        if let Some(manager) = self.0.get() {
            manager.note_refusal(resource);
        }
    }

    /// Counts a wait for `resource`, if a manager is given.
    pub(super) fn waited(&self, resource: Resource) {
        if let Some(manager) = self.0.get() {
            manager.note_wait(resource);
        }
    }

    /// Makes `n` the carve-out of `user` from `resource`, if a manager is given.
    fn carve(&self, resource: Resource, user: &'static str, n: u64) {
        if let Some(manager) = self.0.get() {
            manager.carve(resource, user, n);
        }
    }
}

/// `n` as a count of the manager's.
fn count(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

impl Core {
    /// Sets the budgets of the core's bounds in `limits` and has it read what each holds at each
    /// export (module docs). Given once, at the start.
    pub(super) fn report_to(&self, limits: &Manager) {
        let counts = &self.trees.counts;
        counts.limits.set(limits);
        self.tree_reads.limits.set(limits);
        let spans = limits.row(Resource::TreeSpans).budget;
        let _first = counts
            .most_spans
            .set(usize::try_from(spans).unwrap_or(usize::MAX));
        limits.set_budget(Resource::IdleTreeBytes, self.trees.idle_cap());
        limits.set_budget(
            Resource::KnownDirs,
            count(self.dirs.most.load(Ordering::Acquire)),
        );
        limits.set_budget(
            Resource::TreeReads,
            count(self.tree_reads.most.load(Ordering::Acquire)),
        );
        let trees = Arc::downgrade(&self.trees.map);
        limits.watch(
            Resource::TreeSpans,
            Arc::new(move || {
                let Some(map) = trees.upgrade() else {
                    return (0, 0);
                };
                let map = map.load();
                let fullest = map.values().max_by_key(|loaded| loaded.span_count());
                fullest.map_or((0, 0), |loaded| {
                    (count(loaded.span_count()), count(loaded.open_spans()))
                })
            }),
        );
        let idle = Arc::downgrade(counts);
        limits.watch(
            Resource::IdleTreeBytes,
            Arc::new(move || {
                let held = idle
                    .upgrade()
                    .map_or(0, |counts| counts.idle_held.load(Ordering::Acquire));
                (held, 0)
            }),
        );
        let dirs = Arc::downgrade(&self.dirs.dirs);
        limits.watch(
            Resource::KnownDirs,
            Arc::new(move || {
                let held = dirs.upgrade().map_or(0, |dirs| count(locked(&dirs).len()));
                (held, held)
            }),
        );
        let running = Arc::downgrade(&self.tree_reads.running);
        limits.watch(
            Resource::TreeReads,
            Arc::new(move || {
                let held = running
                    .upgrade()
                    .map_or(0, |running| count(*locked(&running)));
                (held, held)
            }),
        );
    }

    /// Makes `held`, the files of the cache the core holds open, its carve-out of the process's
    /// descriptors (module docs).
    pub(super) fn charge_descriptors(&self, held: u64) {
        self.trees
            .counts
            .limits
            .carve(Resource::Descriptors, FS_CORE, held);
    }
}

#[cfg(test)]
#[path = "limits_tests.rs"]
mod tests;
