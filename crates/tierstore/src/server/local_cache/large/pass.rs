//! The evictor of the read path (`stack.rs` builds it and starts its loop): its pass
//! ([`Evicting::pass`]), the budget of the cache's bytes it sets on the process's resource manager
//! ([`Evicting::target_of`], moved by what the file system lacks of its free space kept,
//! [`Evicting::lacking`]), the shedder of those bytes the manager asks when they pass the high
//! mark of that budget and for the room a request lacks (the [`Shedder`] of [`Evicting`]: the
//! commit, the removal of closed entries, the eviction of open ones), the loop that runs a pass
//! every [`EVICT_EVERY`](super::stack::EVICT_EVERY) ([`evict_loop`]) and the room the stack hands
//! to the local cache ([`room`]), which asks the manager. The take of the evictor lock is
//! `evictor_take.rs`'s. The module docs of `stack.rs` say what a pass does and why.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tierstore_entry::inproc::InProcStore;
use tierstore_evict::{EvictReport, Evictor};
use tierstore_fetch_api::clock::Clock;
use tierstore_fetch_api::entry::{EntryInfo, EntryStore};
use tierstore_journal::Committer;
use tierstore_limits::{Charge, LetGo, Resource, Shedder};
use tierstore_metrics::Cache;

use super::committed::{Committed, Wake};
use super::leftovers::Leftovers;
#[cfg(test)]
use super::stack::BeforeCount;
use super::stack::{Held, locked, say_round};
use crate::server::local_cache::served::ServedTrees;
use crate::server::local_cache::{Disk, GiveBack, Room, percent_of};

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
    /// What the shedder's last eviction did, until a pass gives it ([`Evicting::pass`]).
    pub(super) last: Mutex<Option<EvictReport>>,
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

/// A step of the eviction of the shedder (the [`Shedder`] of [`Evicting`]), or of a pass's take
/// of the lock, as the tests record it.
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

    /// The budget a pass sets for the floor alone: [`target_of`](Self::target_of) what the store
    /// takes now.
    #[cfg(test)]
    pub(super) fn target(&self) -> u64 {
        self.target_of(self.used_of(&self.store.entries()), self.lacking(0))
    }

    /// The budget of a store that takes `used` bytes, on a file system that lacks `lacking` bytes
    /// of the free space kept ([`lacking`](Self::lacking)): the budget (less what the local cache
    /// holds, when the two share it), less what is lacking, and never more than the store takes
    /// less that. A file system whose space cannot be read lacks nothing, and is judged by the
    /// budget alone.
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

    /// Whether this process holds the evictor lock, the role of letting go of the cache's bytes:
    /// taken now if no process holds it ([`take_lock`](Self::take_lock)), so a process that did
    /// not get it tries again at each pass and at each room asked.
    fn role(&self) -> bool {
        if locked(&self.evictor).is_some() {
            return true;
        }
        #[cfg(test)]
        self.record(Step::TakeLock);
        self.take_lock(&mut None)
    }

    /// One pass: the lock taken if this process does not hold it yet (without it, only the entries
    /// no process has open are removed, for what the file system lacks: [`Leftovers::bytes`]);
    /// then, by the evictor, the cells fills published since the last round committed, and the
    /// budget of the cache's bytes set on the manager to the target, for
    /// the floor alone ([`target_of`](Self::target_of) what the account holds); then, once the
    /// served trees are handed over, the let-go of every entry nothing uses any more, dropped with
    /// no fold, a batch at a time (an entry a fill or a read still used at the hand-over is let go
    /// by the first pass after; `served/hand.rs`), and the manager's sweep; before, the open
    /// entries' part of the process's resource limits (`limits.rs`, [`relieve`]): the manager's
    /// sweep, and the background fold of the entries due. The sweep lets go of what is past the
    /// high mark of a budget down to its low mark: of the cache's bytes, through this evictor (its
    /// [`Shedder`]), so a pass that finds them at or under 90 percent of the budget removes and
    /// evicts nothing; the evictor then says what cannot go is nothing when it let go of nothing
    /// since the last pass ([`DiskBudget::end_pass`]). Then `tierstore_closed_bytes` is set. What
    /// the shedder's last eviction since
    /// the last pass did (of this pass's sweep, or of a room made or another sweep of the manager
    /// meanwhile; an empty report when it made none), or `None` when this process does not hold
    /// the lock.
    ///
    /// [`relieve`]: super::limits::relieve
    /// [`DiskBudget::end_pass`]: super::limits::DiskBudget::end_pass
    pub(super) fn pass(&self) -> Option<EvictReport> {
        let holder = self.role();
        if holder {
            // The cells fills published since the last round, committed: the committer holds
            // each entry it has to commit, so an entry read is let go of only after. An empty
            // round, with no file synced, on a node nothing filled.
            say_round(Some(self.committer.commit_now()));
            // What of the holds is on disk, measured before the sweep reads the account.
            self.packs.measure_held();
            self.follow();
        } else {
            // Not the evictor (the other side of a hand-over holds the lock): the entries no
            // process has open still give way for the free space kept.
            let _ = self.leftovers.bytes(self.lacking(0));
        }
        if self.served.is_handed() {
            self.served.let_go();
            let _ = self.packs.limits().sweep();
        } else {
            super::limits::relieve(&self.packs, self.clock.now_ms());
        }
        if holder {
            self.budget.end_pass();
        }
        let closed = self.packs.closed_bytes();
        self.cache.closed_bytes.set((), closed as f64);
        holder.then(|| locked(&self.last).take().unwrap_or_default())
    }

    /// Sets the budget of the cache's bytes on the manager to the target of a store that takes
    /// its bytes ([`Evicting::bytes`]), for the free floor: a file system short of it lowers the
    /// budget by what it lacks, and the manager's marks move with it.
    fn follow(&self) {
        let _ = self
            .budget
            .follow(self.target_of(self.bytes(), self.lacking(0)));
    }

    /// The cache's bytes on the volume: what the account holds (what is on disk plus the held
    /// groups not present yet, section 5a.4) less the held groups not present yet
    /// ([`InProcStore::held_missing`], by the last measure of the store, the one the account takes
    /// off, so nothing present is taken off twice). It measures nothing, so what the account holds
    /// moves within a sweep only by what is let go of. What the shedder brings to `to` and the
    /// target follows.
    fn bytes(&self) -> u64 {
        let missing = self.packs.held_missing();
        self.budget.held().saturating_sub(missing)
    }

    /// The room a writer beside the cache asks for: `free` bytes free on the file system. Asked of
    /// the manager, as a request for what the file system lacks of them against a budget of at
    /// most the cache's bytes now ([`Evicting::bytes`]), which the manager makes through this
    /// evictor (its [`Shedder`]): the closed entries removed, then the open ones evicted, until
    /// the bytes are that much under what they were, or the budget, whichever is less. The budget is then set back
    /// for the floor alone. A process that does not hold the lock removes only the entries no process
    /// has open, for what the file system lacks ([`Leftovers::bytes`]).
    fn make_room(&self, free: u64) {
        if !self.role() {
            let _ = self.leftovers.bytes(self.lacking(free));
            return;
        }
        self.packs.measure_held();
        let (bytes, lacking) = (self.bytes(), self.lacking(free));
        // The target of a store that takes its bytes and the room asked: the budget, or its
        // bytes when the file system lacks room (the budget alone when it lacks none).
        let _ = self
            .budget
            .follow(self.target_of(bytes.saturating_add(lacking), lacking));
        let _ = self
            .budget
            .manager()
            .make_room(&Charge::of(Resource::CacheDisk, lacking));
        // The budget back to the floor's alone, so that no other sweep of the manager takes the
        // cache to the low mark of the budget the room was made against.
        self.follow();
    }
}

impl Evicting {
    /// Makes room in the budget for `n` more bytes of holds, when this process is the evictor.
    /// What the budget lacks for them is the least budget at which they fit
    /// ([`Manager::budget_for`](tierstore_limits::Manager::budget_for)) less the target of a pass
    /// now ([`target_of`](Self::target_of)). The local cache beside, whose budget this one shares,
    /// gives that back from its least recently used objects nothing holds (`give`), and the budget
    /// then follows what it holds after. Nothing is asked when the holds fit already, or when what
    /// the budget lacks is more than all the local cache holds (its pinned objects counted too, so
    /// a give-back may free less than it was asked): then giving back could not make them fit.
    /// What the budget still lacks is what the mount is refused or waits for.
    pub(super) fn lend(&self, n: u64, give: &GiveBack) {
        // Only the evictor's passes move the budget: the other side of a hand-over keeps its own.
        if locked(&self.evictor).is_none() {
            return;
        }
        let wanted = self.budget.manager().budget_for(Resource::CacheDisk, n);
        let target = self.target_of(self.bytes(), self.lacking(0));
        let lacks = wanted.map(|wanted| wanted.saturating_sub(target));
        let holds = self.beside.as_ref().map_or(0, |held| held());
        if let Some(lacks) = lacks.filter(|&lacks| lacks > 0 && lacks <= holds) {
            let freed = give(lacks);
            tracing::info!(
                "tierstore: new cache: the local cache gave back {freed} bytes of the budget they \
                 share, for holds of {n} bytes that lacked {lacks}"
            );
        }
        self.follow();
    }
}

/// The shedder of the cache's bytes ([`Resource::CacheDisk`]) the manager asks, from its sweep
/// past the high mark (down to the low mark) and for the room a request lacks: the take of the
/// lock (a process that cannot take it keeps, and is asked again at the next sweep), then the
/// cells published so far committed (so that no round of the committer writes the journal of an
/// entry it removes, which would be left without its data), then the closed entries removed, the
/// entries left by an earlier process first, then in the order they closed, those of the packs a
/// hold names kept ([`InProcStore::remove_closed`]), for what the cache's bytes are past `to`
/// (the bytes on the volume: the account less the held groups not present yet,
/// [`Evicting::bytes`]), then the open entries evicted down to what the closed ones left leave of
/// the store's part of `to` (the bytes less a reservation of them, which no eviction frees): whole
/// unheld entries least recently used first, by the stamp of their lease on the manager, then the
/// coldest groups of the held ones. An account past `to` by the held groups not present yet alone
/// (the bytes at or under it) is let go of not at all, without the lock or a listing. One at a
/// time: it holds the evictor for the whole of it. The store's entries
/// are listed once, for the count of the use and the eviction both. Nothing at all is let go of
/// (it keeps, and is asked again) until the holds of the trees placed before this process are
/// rebuilt, nor from the hand-over's `ready` on ([`ServedTrees::holds_rebuilt`]).
///
/// [`ServedTrees::holds_rebuilt`]: crate::server::local_cache::served::ServedTrees::holds_rebuilt
impl Shedder for Evicting {
    fn shed(&self, _resource: Resource, to: u64) -> LetGo {
        // Until the holds of the trees placed before are rebuilt, and from the hand-over's
        // `ready` on, nothing is let go of (`served/rebuild.rs`): the manager asks again at its
        // next sweep, and a writer's room is refused for the bytes.
        if !self.served.holds_rebuilt() {
            return LetGo::Kept;
        }
        // The account past `to` by the held groups not present yet alone, which no eviction
        // frees: nothing is let go of (the entries are not listed), and the ask ran.
        if self.bytes() <= to && self.budget.held() > to {
            return LetGo::Gone;
        }
        let mut infos = None;
        #[cfg(test)]
        self.record(Step::TakeLock);
        if !self.take_lock(&mut infos) {
            return LetGo::Kept;
        }
        #[cfg(test)]
        self.record(Step::CommitNow);
        say_round(Some(self.committer.commit_now()));
        let evictor = locked(&self.evictor);
        let infos = infos.unwrap_or_else(|| self.store.entries());
        // What the bytes are past `to` is let go of from the store: they may be more than the
        // store takes (a reservation of the cache's bytes), which no eviction frees.
        let excess = self.bytes().saturating_sub(to);
        let target = self.used_of(&infos).saturating_sub(excess);
        #[cfg(test)]
        self.record(Step::RemoveClosed);
        let removed = self.packs.remove_closed(excess);
        if removed.entries > 0 {
            tracing::info!(
                "tierstore: new cache: removed {} entries no process had open ({} bytes), to \
                 bring its bytes to {to}",
                removed.entries,
                removed.bytes
            );
        }
        // The closed entries left take the volume still: the open entries get what they leave of
        // the target. What the shedder wanted and could not remove of them cannot go (another
        // process has them open; or a hold keeps them, which its hold counts too), nor can the
        // cells in flight: the held limit of the holds is lowered by both.
        let left = self.packs.closed_bytes();
        let stuck = excess.saturating_sub(removed.bytes).min(left);
        self.budget
            .cannot_go(stuck.saturating_add(in_flight(&infos)));
        let open = target.saturating_sub(left);
        let report = evictor.as_ref().and_then(|evictor| {
            #[cfg(test)]
            self.record(Step::Evict);
            evictor.evict_from(open, infos).ok()
        });
        *locked(&self.last) = report;
        LetGo::Gone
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
/// ([`Stack::room`](super::stack::Stack::room)): asked of the process's resource manager, which
/// makes it through the evictor ([`Evicting::make_room`]), as it makes the room a reservation of
/// the cache's bytes lacks. It does nothing once `evicting` is gone.
pub(super) fn room(evicting: &Arc<Evicting>) -> Room {
    // Weak: the cache that holds the room must not keep the store open past the stack.
    let evicting = Arc::downgrade(evicting);
    Arc::new(move |free| {
        if let Some(evicting) = evicting.upgrade() {
            evicting.make_room(free);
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
