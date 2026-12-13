//! The evictor of the read path (`stack.rs` builds it and starts its loop): its pass
//! ([`Evicting::pass`]), the eviction of a pass and of the room a writer beside the cache asks
//! for ([`Evicting::evict_for`]), the target it brings the store down to
//! ([`Evicting::target_of`]), what the file system lacks of its free space kept
//! ([`Evicting::lacking`]), the loop that runs a pass every
//! [`EVICT_EVERY`](super::stack::EVICT_EVERY) ([`evict_loop`]) and the room the stack hands to the
//! local cache ([`room`]). The take of the evictor lock is `evictor_take.rs`'s. The module docs of
//! `stack.rs` say what a pass does and why.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tierstore_entry::inproc::InProcStore;
use tierstore_evict::{EvictReport, Evictor};
use tierstore_fetch_api::clock::Clock;
use tierstore_fetch_api::entry::{EntryInfo, EntryStore};
use tierstore_journal::Committer;
use tierstore_metrics::Cache;

use super::committed::{Committed, Wake};
use super::leftovers::Leftovers;
#[cfg(test)]
use super::stack::BeforeCount;
use super::stack::{Held, locked, say_round};
use crate::server::local_cache::served::ServedTrees;
use crate::server::local_cache::{Disk, Room, percent_of};

/// The evictor, once this process holds the lock.
pub(super) struct Evicting {
    pub(super) root: PathBuf,
    pub(super) store: Arc<Committed<dyn EntryStore>>,
    /// The same store unwrapped: its closed entries, which `store` does not list.
    pub(super) packs: Arc<InProcStore>,
    pub(super) clock: Arc<dyn Clock>,
    /// The budget of `packs-v2/`, and of the cache's bytes on the manager, which each pass moves.
    pub(super) budget: super::limits::DiskBudget,
    /// What the local cache holds, when `budget` is its own too.
    pub(super) beside: Option<Held>,
    pub(super) disk: Arc<dyn Disk>,
    pub(super) free_floor: u8,
    /// The node's committer, whose pending cells a pass commits first.
    pub(super) committer: Arc<Committer>,
    pub(super) cache: Arc<Cache>,
    pub(super) evictor: Mutex<Option<Evictor>>,
    /// The trees served over the store: once they are handed over, each pass lets go of the
    /// entries nothing uses any more (`served/hand.rs`).
    pub(super) served: Arc<ServedTrees>,
    /// The entries no process has open, which a pass that cannot take the lock still removes.
    pub(super) leftovers: Arc<Leftovers>,
    /// The tests' gate on the count of the first take
    /// ([`StackParts::before_count`](super::stack::StackParts::before_count)).
    #[cfg(test)]
    pub(super) before_count: Option<BeforeCount>,
    /// Whether the first take of the lock has ended
    /// ([`Stack::first_take`](super::stack::Stack::first_take)).
    #[cfg(test)]
    pub(super) first_take: tokio::sync::watch::Sender<bool>,
    /// The steps of the evictions made so far, in the order they were made
    /// ([`Stack::take_steps`](super::stack::Stack::take_steps)).
    #[cfg(test)]
    pub(super) steps: Mutex<Vec<Step>>,
}

/// A step of the eviction of a pass ([`Evicting::evict_for`]), as the tests record it.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// The take of the evictor lock, or the look that finds it held by this process.
    TakeLock,
    /// The commit of the cells published so far.
    CommitNow,
    /// The removal of closed entries.
    RemoveClosed,
    /// The eviction of the open entries by the evictor.
    Evict,
}

impl Evicting {
    /// Records `step` ([`Evicting::steps`]).
    #[cfg(test)]
    fn record(&self, step: Step) {
        locked(&self.steps).push(step);
    }

    /// The bytes the entries of this process's store take: the cells of the open ones `infos`
    /// lists, each a whole cell, and the files of the closed ones.
    pub(super) fn used_of(&self, infos: &[EntryInfo]) -> u64 {
        let cells: u64 = infos.iter().map(|info| info.counts.used()).sum();
        cells
            .saturating_mul(tierstore_evict::CELL_BYTES)
            .saturating_add(self.packs.closed_bytes())
    }

    /// What a pass brings the store down to, for the floor alone: [`target_of`](Self::target_of)
    /// what the store takes now.
    #[cfg(test)]
    pub(super) fn target(&self) -> u64 {
        self.target_of(self.used_of(&self.store.entries()), self.lacking(0))
    }

    /// What a pass brings a store that takes `used` bytes down to, on a file system that lacks
    /// `lacking` bytes of the free space kept ([`lacking`](Self::lacking)): the budget (less what
    /// the local cache holds, when the two share it), less what is lacking, and never more than
    /// the store takes less that. A file system whose space cannot be read lacks nothing, and is
    /// judged by the budget alone.
    pub(super) fn target_of(&self, used: u64, lacking: u64) -> u64 {
        let full = self.budget.full();
        let budget = self
            .beside
            .as_ref()
            .map_or(full, |held| full.saturating_sub(held()));
        if lacking == 0 {
            return budget;
        }
        budget.min(used.saturating_sub(lacking))
    }

    /// What the file system of the root lacks of `free_floor` percent of its size free, or of
    /// `free` bytes when that is more: 0 when it cannot be read.
    pub(super) fn lacking(&self, free: u64) -> u64 {
        self.disk.space(&self.root).map_or(0, |space| {
            let floor = percent_of(space.total, self.free_floor).max(free);
            floor.saturating_sub(space.free)
        })
    }

    /// One pass: once the served trees are handed over, the let-go of every entry nothing uses
    /// any more, dropped with no fold, a batch at a time (an entry a fill or a read still used at
    /// the hand-over is let go by the first pass after; `served/hand.rs`); before, the open
    /// entries' part of the process's resource limits (`limits.rs`, [`relieve`]): the manager's
    /// sweep past the high mark of a budget, and the background fold of the entries due; then the
    /// eviction of [`evict_for`](Self::evict_for), for the floor alone, after which
    /// `tierstore_closed_bytes` is set. Its commit comes first so that no round of the committer
    /// writes the journal of an entry the pass removed, which would be left without its data. An
    /// entry let go of keeps its files, and is counted closed until it is opened again or removed.
    ///
    /// [`relieve`]: super::limits::relieve
    pub(super) fn pass(&self) -> Option<EvictReport> {
        if self.served.is_handed() {
            self.served.let_go();
        } else {
            super::limits::relieve(&self.packs, self.clock.now_ms());
        }
        let report = self.evict_for(0);
        let closed = self.packs.closed_bytes();
        self.cache.closed_bytes.set((), closed as f64);
        report
    }

    /// The eviction of a pass, with `free` the bytes the file system is to have free (0: the floor
    /// alone): the lock if it is not held yet (without it, only the entries no process has open are
    /// removed, for what the file system lacks: [`Leftovers::bytes`]), then the cells published so
    /// far committed, then the closed entries removed, oldest first, those of the packs a hold
    /// names kept ([`InProcStore::remove_closed`]), for what the store takes past the
    /// target (and at least what the file system lacks of the free space kept), then the open
    /// entries evicted down to what the closed ones left leave of the target. One at a time: the
    /// pass of the loop and the room a writer asks for each hold the evictor for the whole of it.
    /// The store's entries are listed once, for the count of the use and the eviction both.
    pub(super) fn evict_for(&self, free: u64) -> Option<EvictReport> {
        let mut infos = None;
        #[cfg(test)]
        self.record(Step::TakeLock);
        if !self.take_lock(&mut infos) {
            // Not the evictor (the other side of a hand-over holds the lock): the entries no
            // process has open still give way for the free space kept.
            let _ = self.leftovers.bytes(self.lacking(free));
            return None;
        }
        #[cfg(test)]
        self.record(Step::CommitNow);
        say_round(Some(self.committer.commit_now()));
        let evictor = locked(&self.evictor);
        let infos = infos.unwrap_or_else(|| self.store.entries());
        let (used, lacking) = (self.used_of(&infos), self.lacking(free));
        let target = self.budget.follow(self.target_of(used, lacking));
        #[cfg(test)]
        self.record(Step::RemoveClosed);
        let wanted = used.saturating_sub(target).max(lacking);
        let removed = self.packs.remove_closed(wanted);
        if lacking > 0 && removed.entries > 0 {
            tracing::info!(
                "tierstore: new cache: removed {} entries no process had open ({} bytes), \
                 {lacking} bytes short of the free space kept",
                removed.entries,
                removed.bytes
            );
        }
        // The closed entries left take the volume still: the open entries get what they leave of
        // the target. What the pass wanted and could not remove of them cannot go (another process
        // has them open; or a hold keeps them, which its hold counts too), nor can the cells in
        // flight.
        let left = self.packs.closed_bytes();
        let stuck = wanted.saturating_sub(removed.bytes).min(left);
        self.budget
            .cannot_go(stuck.saturating_add(in_flight(&infos)));
        let open = target.saturating_sub(left);
        let evictor = evictor.as_ref()?;
        #[cfg(test)]
        self.record(Step::Evict);
        evictor.evict_from(open, infos).ok()
    }
}

/// The bytes of the cells of `infos` being fetched or rechecked: the evictor lets none of them go.
fn in_flight(infos: &[EntryInfo]) -> u64 {
    let cells: u64 = infos
        .iter()
        .map(|info| u64::from(info.counts.claimed) + u64::from(info.counts.recheck))
        .sum();
    cells.saturating_mul(tierstore_evict::CELL_BYTES)
}

/// The room the evictor makes on the file system of `packs-v2/` for a writer beside it
/// ([`Stack::room`](super::stack::Stack::room)): the eviction of a pass, with the free bytes the
/// writer needs ([`Evicting::evict_for`]). It does nothing once `evicting` is gone.
pub(super) fn room(evicting: &Arc<Evicting>) -> Room {
    // Weak: the cache that holds the room must not keep the store open past the stack.
    let evicting = Arc::downgrade(evicting);
    Arc::new(move |free| {
        if let Some(evicting) = evicting.upgrade() {
            let _ = evicting.evict_for(free);
        }
    })
}

/// The evictor's loop: a pass every `every`, until the stop.
pub(super) fn evict_loop(evicting: &Evicting, wake: &Wake, every: Duration) {
    let mut stop = false;
    while !stop {
        stop = wake.wait(every).stop;
        let _ = evicting.pass();
    }
}
