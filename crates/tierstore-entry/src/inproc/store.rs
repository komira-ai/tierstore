//! [`InProcStore`]: the node cache's entries in process (5.6).
//!
//! **Locks.** As in the Linux store: the map of entries is locked while an entry is opened
//! (making its directory, opening and locking its data file, replaying its journal) or removed
//! (unlinking its files), while a holder attaches, and while a holder is dropped on the packs a
//! caller names (`drop_holder_on`, which visits only those entries); never across a read, a
//! write, a sync or a punch of a cell, and the read path never takes it (5.5). A let-go takes an
//! entry out of the map under the lock and closes it (a fold of its journal: a snapshot written
//! and synced, a rename, a directory sync) after the lock is released, so no open waits for a
//! fold but an open of that same pack, which waits until the entry is closed and its data file
//! unlocked. The order is: the map of entries, then the map of holders, then an entry's own
//! locks.
//!
//! **Closed entries.** An entry a let-go or a drop takes out of the map keeps its files on the
//! volume, so the store counts it closed (`closed.rs`), by the blocks of its files, until its
//! pack is opened again or the evictor removes it ([`InProcStore::remove_closed`], under the map,
//! one entry at a time); the entries another process left are counted the same way, and looked at
//! again at each count ([`InProcStore::count_left`]). [`InProcStore::closed_bytes`] is what they
//! take.
//!
//! **Holds.** A hold of groups of a pack that is open is its entry's, which is then in use: it is
//! neither let go of nor removed. A hold that names a pack that is not open is kept in the map of
//! entries (`held.rs`): a hold of groups by pack id, given to the entry when the pack is opened,
//! and a hold of whole packs by key ([`InProcStore::hold_packs`]). A removal of closed entries
//! keeps the entry of a pack either names, by the pack its snapshot holds (read once per entry),
//! and every entry while the holds are not known ([`InProcStore::await_holds`]), in each of its
//! callers.
//!
//! **The budget of the open entries.** Each open entry holds descriptors and memory, and an entry
//! a let-go took out of the map holds them until its close ends. An open of a pack that is not
//! open reserves its entry's charge ([`FDS_PER_ENTRY`](super::FDS_PER_ENTRY) descriptors and the
//! memory of its cells) on the store's manager ([`InProcStore::with_limits`]) under the map's
//! lock, and the reservation becomes the entry's lease under the same hold that puts the entry in
//! the map, so no two opens pass the budget together. When the charge does not fit, the open lets
//! go of the lock and makes room as the manager does ([`Manager::reserve_uncounted`]): the least
//! recently used entries nothing uses are let go, with no fold of their journals (the manager
//! calls the store's kind, `kind.rs`), as many as the entry needs and a batch more. When even that
//! leaves no room, the open waits for one close in flight (of a let-go of the evictor's pass, say)
//! at a time, and tries again after each, until its charge fits; it makes room again while an
//! open entry is unused (another pass is letting go of it); and when no entry is closing and every
//! open entry is in use, it is refused with [`EntryError::Budget`], which names the resource, its
//! budget, what is held and in use and what the entry needed, nothing made or locked, and counted
//! once, by the store ([`OpenCounts::refused`]) and the manager. An open on behalf of a holder
//! whose mount was admitted as a whole ([`EntryStore::open_as`]) draws its entry's charge from the
//! mount's pool instead (`pooled.rs`), and a holder's drop ([`EntryStore::drop_holder`],
//! [`EntryStore::drop_holder_on`]) asks the mounts that wait for room to make it again.

use std::any::Any;
use std::collections::{BTreeMap, btree_map};
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};

use tierstore_fetch_api::entry::{
    Entry, EntryError, EntryInfo, EntrySpec, EntryStore, HolderCounters,
};
use tierstore_fetch_api::holds::{Released, groups_bytes};
use tierstore_fetch_api::ids::{HolderId, PackId, PackKey, PackRoot};
use tierstore_fetch_api::page::{CounterRegion, StatePageLayout};
use tierstore_journal::{BootId, DirFiles, EntryFiles, FileKind};
use tierstore_limits::{Charge, KindId, Lease, Manager, Owner, Reservation, Why};

use super::charge::{On, cost_of};
use super::closed::{self, Closed};
#[cfg(test)]
use super::fold_hooks::{FoldHooks, Step};
use super::held::Held;
use super::holes::REMOVAL_ORDER;
use super::kind::{LET_GO_BATCH, OpenEntries};
use super::pooled;
use super::{InProcEntry, lock};
use crate::layout::{StoreError, entry_dir, packs_dir, region_end, unlink};

// The charge of held groups; the holds of whole packs and the removal of closed entries that
// keeps what a hold names; the bytes of the closed entries and the count of those left.
#[path = "store_charged.rs"]
mod charged;
#[path = "store_holds.rs"]
mod holds;
#[path = "store_left.rs"]
mod left;

pub use charged::{HeldNow, PackHold};

/// The stem of the file [`punches_inside_a_file`] tries a punch on, in the entries' directory.
/// It is not 64 hex digits, so it never names an entry.
pub(crate) const PROBE_STEM: &str = ".punch-probe";

/// The length of the probe file: two pages, the first of which is punched.
const PROBE_LEN: u64 = 8192;

/// Whether the volume of the directory `dir` releases a run inside a file: punches the first page
/// of a two-page probe file there ([`EntryFiles::punch_data`]), then removes the file. Any
/// failure (making the file, sizing it, punching) is `false`. On macOS, where no safe
/// `F_PUNCHHOLE` exists, it is `false`, and eviction takes whole entries only (5.6 (b)).
#[must_use]
pub fn punches_inside_a_file(dir: &Path) -> bool {
    let punched = DirFiles::open(dir, PROBE_STEM).and_then(|f| {
        f.set_len(FileKind::Data, PROBE_LEN)?;
        f.punch_data(0, PROBE_LEN / 2)
    });
    // The probe file is the store's own; a failure to remove it leaves one small file.
    let _ = std::fs::remove_file(dir.join(format!("{PROBE_STEM}{}", FileKind::Data.suffix())));
    punched.is_ok()
}

/// What a count or a removal of closed entries found ([`InProcStore::count_left`],
/// [`InProcStore::remove_closed`]): how many entries, and the bytes their files take on the
/// volume.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClosedEntries {
    /// The entries.
    pub entries: usize,
    /// The bytes of their files: their blocks, as the volume counts them.
    pub bytes: u64,
}

/// The map of entries of a store and the condition of its closes, shared by the store and the
/// kind of its entries on the manager's list (`kind.rs`).
#[derive(Debug)]
pub(super) struct Map {
    pub(super) entries: Mutex<Entries>,
    /// Notified each time a let-go has closed an entry and taken its pack out of
    /// [`Entries::closing`].
    pub(super) closed: Condvar,
}

/// The open entries of a store, the packs a let-go is closing, and the closed entries.
#[derive(Debug)]
pub(super) struct Entries {
    pub(super) open: BTreeMap<PackId, Arc<InProcEntry>>,
    /// The packs a let-go took out of `open` and has not closed yet, each with the stem of its
    /// entry's files: the entry is folded and dropped (which unlocks its data file) after the
    /// map's lock is released, and its pack leaves this set, with [`Map::closed`] notified, once
    /// it is counted closed. An open of such a pack waits until then, so it never meets the data
    /// file still locked or the journal mid-fold; a count of the entries left
    /// ([`InProcStore::count_left`]) takes the stem as the store's own, so an entry dropped and
    /// not counted yet is never counted as left.
    pub(super) closing: BTreeMap<PackId, PathBuf>,
    /// The entries closed or left on the volume and not opened again ([`closed`]). A let-go
    /// counts its entry here after the entry is dropped and before its pack leaves `closing`, so
    /// the count sees the files as the volume has them once no descriptor is open, and an open
    /// that waited for the pack finds it counted, and forgets it.
    pub(super) closed: Closed,
    /// The holds that name packs not open, which keep their closed entries (`held.rs`).
    held: Held,
    /// What of each held pack's holds was on disk at its last measure (`store_charged.rs`).
    measured: charged::Measured,
}

impl Entries {
    /// No entry, the closed ones charged on `manager`.
    fn new(manager: Manager) -> Self {
        Self {
            open: BTreeMap::new(),
            closing: BTreeMap::new(),
            closed: Closed::new(manager),
            held: Held::default(),
            measured: charged::Measured::default(),
        }
    }
}

/// The manager a store charges its entries on, and the kind of its open entries there.
#[derive(Debug)]
struct Limits {
    manager: On,
    #[cfg(test)]
    entries: Arc<OpenEntries>,
    kind: KindId,
}

impl Limits {
    /// The open entries of `map` as a kind of item of `manager`.
    fn new(manager: Manager, map: &Arc<Map>) -> Self {
        let entries = Arc::new(OpenEntries::new(map));
        let kind = manager.register_kind(entries.clone());
        Self {
            manager: On(manager),
            #[cfg(test)]
            entries,
            kind,
        }
    }

    /// The lease of the entry `me`, last used at `stamp`, made of `reserved`, its open's
    /// reservation, and charged `charge`, what the entry holds: the reservation's descriptors and
    /// memory and the cache's bytes of its cells that count as use.
    fn lease(
        &self,
        reserved: Reservation,
        me: &Weak<InProcEntry>,
        charge: Charge,
        stamp: u64,
    ) -> Lease {
        let handle: Weak<dyn Any + Send + Sync> = me.clone();
        let lease = reserved.into_lease((self.kind, handle), stamp);
        for (resource, n) in charge.parts() {
            lease.resize(resource, n);
        }
        lease
    }
}

/// The open entries of a store against their bound ([`InProcStore::open_counts`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenCounts {
    /// The entries whose data file is open now: those in the map, and those a let-go took out of
    /// it and is still closing.
    pub open: usize,
    /// The most of them the budget of descriptors of the store's manager holds
    /// ([`entries_limit`](super::entries_limit)): the store has no bound of the count of its own.
    pub limit: usize,
    /// The opens refused so far because the entry's charge did not fit the budget and every entry
    /// was in use ([`EntryError::Budget`]).
    pub refused: u64,
}

/// The entries of one cache directory in process, each an [`InProcEntry`]: the store of macOS
/// (5.6), where the NFS server runs in the tierstore process, and of any process that serves its
/// own reads (it runs on Linux too, where the conformance suite runs it).
#[derive(Debug)]
pub struct InProcStore {
    dir: PathBuf,
    boot: Option<BootId>,
    punch: bool,
    map: Arc<Map>,
    /// Held by a [`Self::count_left`] for the whole of its count: two walks at once would each
    /// find the data file the other is looking at locked, and forget an entry counted.
    counting: Mutex<()>,
    holders: Mutex<BTreeMap<HolderId, Arc<dyn HolderCounters>>>,
    /// The opens refused at the budget.
    refused: AtomicU64,
    /// The opens on behalf of a holder that went beyond its mount's pool.
    beyond_pool: AtomicU64,
    /// What the entries are charged on ([`InProcStore::with_limits`]).
    limits: Limits,
    /// The charge of the held groups and the bytes counted to each holder: the turn of the holds
    /// (`store_charged.rs`).
    charged: Mutex<charged::Ledger>,
    /// What of the held groups was on disk at the last measure (`store_charged.rs`).
    present: AtomicU64,
    #[cfg(test)]
    hooks: FoldHooks,
}

impl InProcStore {
    /// The store of the cache directory `cache` in boot `boot` (`None` when the boot id could
    /// not be read: every restored cell is then `recheck`, section 8): its entries live in
    /// `cache/packs-v2`, which is made if it is missing, and whether eviction may punch is probed
    /// there once ([`punches_inside_a_file`]). It starts with no entry open: an entry is opened,
    /// locked and restored from its journal by [`EntryStore::open`]. It charges its entries on a
    /// manager of its own that bounds nothing, unless [`InProcStore::with_limits`] gives another.
    pub fn new(cache: &Path, boot: Option<BootId>) -> Result<Self, StoreError> {
        let dir = packs_dir(cache)?;
        let punch = punches_inside_a_file(&dir);
        let manager = Manager::unlimited();
        let map = Arc::new(Map {
            entries: Mutex::new(Entries::new(manager.clone())),
            closed: Condvar::new(),
        });
        let limits = Limits::new(manager, &map);
        Ok(Self {
            dir,
            boot,
            punch,
            map,
            counting: Mutex::new(()),
            holders: Mutex::new(BTreeMap::new()),
            refused: AtomicU64::new(0),
            beyond_pool: AtomicU64::new(0),
            limits,
            charged: Mutex::new(charged::Ledger::default()),
            present: AtomicU64::new(0),
            #[cfg(test)]
            hooks: FoldHooks::default(),
        })
    }

    /// This store charging its entries on `manager`, the process's resource manager, made before
    /// the store opens or counts an entry (a charge made before stays on the manager it was made
    /// on). Each open entry is charged [`FDS_PER_ENTRY`](super::FDS_PER_ENTRY) descriptors, the
    /// memory of its cells ([`memory_of`](super::memory_of)) and a whole cell of the cache's bytes
    /// per cell that counts as use, as one item of the manager's list, last used when the entry
    /// was; while a holder holds the entry, its charge counts in use exactly. Each closed entry is
    /// charged the bytes its files take, as a fixed charge, until its pack is opened again (the
    /// open entry's charge replaces it) or it is removed. An open whose entry's descriptors and
    /// memory do not fit the manager's budgets makes room or is refused (module docs).
    #[must_use]
    pub fn with_limits(mut self, manager: Manager) -> Self {
        self.map.lock().closed.charge_on(manager.clone());
        self.limits = Limits::new(manager, &self.map);
        lock(&self.charged).held = None;
        self
    }

    /// The manager the store charges its entries on.
    #[must_use]
    pub fn limits(&self) -> &Manager {
        &self.limits.manager.0
    }

    /// The entries open now against the most the budget of descriptors holds, and the opens
    /// refused at the budget.
    #[must_use]
    pub fn open_counts(&self) -> OpenCounts {
        let limit = super::entries_limit(self.limits());
        let map = self.map.lock();
        OpenCounts {
            open: map.open.len() + map.closing.len(),
            limit,
            refused: self.refused.load(Ordering::Relaxed),
        }
    }

    /// Folds in place, and keeps open, the entries nothing uses whose fold is due at `now_ms` on
    /// the clock of their uses: idle for [`IDLE_FOLD_MS`](super::IDLE_FOLD_MS) since a use their
    /// snapshot does not record, or with a journal of
    /// [`JOURNAL_FOLD_BYTES`](super::JOURNAL_FOLD_BYTES); the longest idle first, at most `most`
    /// (`kind.rs`). The read path's evictor calls it at each pass: entries stay open until the
    /// budget of descriptors passes its high mark, and this keeps their journals short. How many
    /// were folded. Blocks for each fold's file work, with the map of entries unlocked.
    ///
    /// # Errors
    /// The first error of a fold, after every entry due was tried; an entry whose fold failed is
    /// let go of, with no fold, so its next open replays its files.
    pub fn fold_idle(&self, now_ms: u64, most: usize) -> Result<usize, EntryError> {
        super::kind::fold_idle(&self.map, now_ms, most)
    }

    /// The opens of a new entry on behalf of a holder ([`EntryStore::open_as`]) whose mount's pool
    /// did not cover the entry's charge, so far: the mount's estimate was short (a mistake of the
    /// estimate), and the open reserved its charge as any other open does.
    #[must_use]
    pub fn opens_beyond_pool(&self) -> u64 {
        self.beyond_pool.load(Ordering::Relaxed)
    }

    /// The directory of the entries.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Whether entries punch evicted runs; `false` means eviction removes whole entries only
    /// (5.6 (b)).
    #[must_use]
    pub fn can_punch(&self) -> bool {
        self.punch
    }

    /// The entry of `pack` as its concrete type, for the read path ([`InProcEntry::read_at`]).
    #[must_use]
    pub fn entry(&self, pack: &PackId) -> Option<Arc<InProcEntry>> {
        self.map.lock().open.get(pack).cloned()
    }

    /// The open entries of the object `key`, whatever their roots, in the order of their roots:
    /// how a reader that names an object by its content, not by its generation, finds the bytes
    /// the store holds of it.
    #[must_use]
    pub fn entries_of(&self, key: &PackKey) -> Vec<Arc<InProcEntry>> {
        let first = PackId {
            key: key.clone(),
            root: PackRoot::Digest([0; 32]),
        };
        self.map
            .lock()
            .open
            .range(first..)
            .take_while(|(pack, _)| pack.key == *key)
            .map(|(_, entry)| Arc::clone(entry))
            .collect()
    }

    /// The lock of the map of entries, taken once no let-go is closing an entry: every entry a
    /// let-go took out of the map is closed and its data file unlocked.
    fn lock_no_closing(&self) -> MutexGuard<'_, Entries> {
        let mut map = self.map.lock();
        while !map.closing.is_empty() {
            #[cfg(test)]
            self.hooks.saw(Step::AwaitsCloses);
            map = self.wait_closed(map);
        }
        map
    }

    /// Waits on [`Map::closed`] with `entries`, the lock of the map of entries.
    fn wait_closed<'a>(&self, entries: MutexGuard<'a, Entries>) -> MutexGuard<'a, Entries> {
        self.map.wait(entries)
    }

    /// Closes every open entry ([`InProcEntry::close`]: a fold of its journal), as the process
    /// does before it exits, once the closes of a let-go in flight have ended; the first error,
    /// after every entry was tried. A store dropped without it is a process crash: the next open
    /// replays the journals.
    pub fn close(&self) -> Result<(), EntryError> {
        let entries: Vec<Arc<InProcEntry>> =
            self.lock_no_closing().open.values().cloned().collect();
        let mut first = Ok(());
        for e in &entries {
            let closed = e.close();
            if first.is_ok() {
                first = closed;
            }
        }
        first
    }

    /// Lets go of every entry nothing but the store holds: no holder holds it and no other
    /// reference to it lives (a fill, a read, a pending commit, a mount's open pack). Each is
    /// closed ([`InProcEntry::close`]) and forgotten, which unlocks its data file, so that another
    /// process may open the pack; its files stay, and it is counted closed
    /// ([`Self::closed_bytes`]) until its pack is opened again or it is removed. The process an
    /// update takes over from calls it once its successor has the node: a pack it no longer uses
    /// is the successor's to open. An entry still in use is kept, and let go by a later call once
    /// it is not. How many were let go.
    ///
    /// Each entry is checked unused and taken out of the map under the map's lock, so no
    /// [`EntryStore::get`] or [`EntryStore::open`] takes a reference to it between the look and
    /// its removal; its close (the fold of its journal) runs after the lock is released, so an
    /// open of any other pack does not wait for it, and an open of the same pack waits until the
    /// entry is closed and dropped (its data file unlocked), then opens it again from the folded
    /// snapshot.
    ///
    /// It returns once no entry is closing, those another let-go (the evictor's pass) took
    /// included: every entry it let go of, or found let go of, is unlocked then.
    ///
    /// # Errors
    /// The first error of a close, after every entry was let go: an entry whose close fails is let
    /// go all the same, as a crash leaves it (its next open replays its journal).
    pub fn let_go_unused(&self) -> Result<usize, EntryError> {
        let let_go = self.let_go_unused_past(0, usize::MAX);
        drop(self.lock_no_closing());
        let_go
    }

    /// Lets go, as [`Self::let_go_unused`] does, of the entries nothing but the store holds, least
    /// recently used first (then in the order of their packs), until at most `keep` entries are
    /// open or none is left unused: the entries in use are kept however many they are, so the open
    /// entries (each with its data file's descriptor and lock) are at most `keep`, or the entries
    /// in use when those are more. At most `most` are let go in one call. How many were let go.
    ///
    /// The entries to let go are chosen under the map's lock, then taken and closed one at a
    /// time: each is checked again and taken out of the map under the lock, and closed after it.
    /// An entry chosen and not reached yet stays open, so an open of its pack meanwhile takes it
    /// back; the call then keeps it, as an entry in use.
    ///
    /// # Errors
    /// The first error of a close, as [`Self::let_go_unused`].
    pub fn let_go_unused_past(&self, keep: usize, most: usize) -> Result<usize, EntryError> {
        let chosen: Vec<PackId> = {
            let map = self.map.lock();
            let past = map.open.len().saturating_sub(keep);
            let mut chosen: Vec<(u64, PackId)> = map
                .open
                .iter()
                .filter(|(_, e)| unused(e))
                .map(|(pack, e)| (e.last_use(), pack.clone()))
                .collect();
            chosen.sort();
            chosen.truncate(past.min(most));
            chosen.into_iter().map(|(_, pack)| pack).collect()
        };
        let mut first = Ok(());
        let mut count = 0;
        for pack in chosen {
            let Some(taken) = self.take_unused(&pack) else {
                continue;
            };
            count += 1;
            #[cfg(test)]
            self.hooks.before_fold(&pack);
            let closed = taken.entry.close();
            close_taken(&self.map, taken);
            if first.is_ok() {
                first = closed;
            }
        }
        first.map(|()| count)
    }

    /// Takes the entry of `pack` out of the map and marks its pack closing, if it is still open
    /// (no removal came first) and unused: the one reference to the entry is then the one
    /// returned.
    fn take_unused(&self, pack: &PackId) -> Option<Taken> {
        take_if(&self.map, &mut self.map.lock(), pack, &|_| true)
    }

    /// Drops every entry nothing but the store holds (the entries [`Self::let_go_unused`] lets
    /// go), without closing them: no journal is folded, so the call does no file work but the
    /// closing of each entry's descriptors, which unlocks its data file, and a look at the sizes
    /// of its files, to count it closed. It is what a crash leaves: the next open
    /// of a pack replays its journal, whose committed cells come back, and folds it then. The
    /// process an update takes over from calls it while its successor waits for the node's writes
    /// to end, and at each pass of its evictor after that, for the entries in use then; a fold per
    /// entry, of thousands, is minutes of `fdatasync` there. What a fold would
    /// have recorded and the journal does not is lost: the entry's last use since its last fold,
    /// and a failed recheck, which is checked again. How many were dropped.
    ///
    /// The entries are taken out of the map a batch of at most
    /// [`LET_GO_BATCH`](super::kind::LET_GO_BATCH) at a time, in the order of their packs, each
    /// batch under one hold of its lock, once no let-go (the evictor's pass) is closing an entry,
    /// so no [`EntryStore::get`] or [`EntryStore::open`] takes a reference to an entry between the
    /// look and its removal, and an open of another pack waits for one batch at most; each is then
    /// dropped and counted closed as a let-go's is ([`close_taken`]), its files looked at with the
    /// map unlocked and its descriptors closed, and its pack marked closing until then (an open of
    /// it waits), so every entry nothing used when its batch was taken is unlocked when it
    /// returns, and no open or read of another pack waits for the looks.
    pub fn drop_unused(&self) -> usize {
        let mut count = 0;
        let mut after: Option<PackId> = None;
        loop {
            let (taken, last, full) = {
                let mut map = self.lock_no_closing();
                let start = after.map_or(Bound::Unbounded, Bound::Excluded);
                let packs: Vec<PackId> = map
                    .open
                    .range((start, Bound::Unbounded))
                    .filter(|(_, e)| unused(e))
                    .map(|(pack, _)| pack.clone())
                    .take(LET_GO_BATCH)
                    .collect();
                let taken: Vec<Taken> = packs
                    .iter()
                    .filter_map(|pack| take_if(&self.map, &mut map, pack, &|_| true))
                    .collect();
                let full = packs.len() == LET_GO_BATCH;
                (taken, packs.last().cloned(), full)
            };
            count += taken.len();
            for taken in taken {
                close_taken(&self.map, taken);
            }
            if !full {
                return count;
            }
            after = last;
        }
    }

    /// Puts `entry` in `map` as the open entry of `pack`, with the holds a holder took of groups
    /// of the pack by name while it was not open: an entry newly opened, or one a failed removal
    /// puts back (a hold taken while the removal ran found the pack not open).
    fn put_open(map: &mut Entries, pack: PackId, entry: Arc<InProcEntry>) {
        for (holder, groups) in map.held.named.take(&pack) {
            entry.hold_groups(holder, &groups);
        }
        map.open.insert(pack, entry);
    }

    /// The store with eviction by punch turned off, as on a volume that cannot punch.
    #[cfg(test)]
    pub(crate) fn without_punch(mut self) -> Self {
        self.punch = false;
        self
    }

    /// Forgets `holder` on the entry `e`, which a drop of the holder visits; whether the entry
    /// had a region or a hold of it. Adds to `freed` the bytes of the groups whose last holder it
    /// was, and moves in `ledger` what is counted to the holders of the groups it held.
    fn forget(
        &self,
        ledger: &mut charged::Ledger,
        e: &InProcEntry,
        holder: HolderId,
        freed: &mut u64,
    ) -> bool {
        #[cfg(test)]
        self.hooks.saw(Step::Forgets(e.pack().clone()));
        let before = e.holds_groups(holder).then(|| charged::held_by_entry(e));
        let (had, groups) = e.release_holder(holder);
        if let Some(before) = before {
            ledger.shift(&before, &charged::held_by_entry(e));
        }
        *freed = freed.saturating_add(groups_bytes(e.size(), &groups));
        had
    }

    /// The test hooks of the let-go.
    #[cfg(test)]
    pub(crate) fn hooks(&self) -> &FoldHooks {
        &self.hooks
    }

    /// Whether the map of entries is unlocked now, which a test checks while a fold is held.
    #[cfg(test)]
    pub(crate) fn map_is_free(&self) -> bool {
        self.map.entries.try_lock().is_ok()
    }

    /// The kind of the store's open entries on its manager, for its test hooks.
    #[cfg(test)]
    pub(crate) fn kind(&self) -> &OpenEntries {
        &self.limits.entries
    }
}

/// Whether nothing but the store holds the entry `e`: no holder, and no reference but the map's.
pub(super) fn unused(e: &Arc<InProcEntry>) -> bool {
    Arc::strong_count(e) == 1 && e.holders() == 0
}

/// Takes the entry of `pack` out of `entries`, the map of `map` locked, and marks its pack
/// closing, if it is open, `same` says it is the entry asked for, and it is unused: the one
/// reference to the entry is then the one returned. `same` is asked first, so a reference it
/// takes to compare is dropped before the entry is checked unused.
pub(super) fn take_if(
    map: &Arc<Map>,
    entries: &mut Entries,
    pack: &PackId,
    same: &dyn Fn(&Arc<InProcEntry>) -> bool,
) -> Option<Taken> {
    let btree_map::Entry::Occupied(slot) = entries.open.entry(pack.clone()) else {
        return None;
    };
    if !same(slot.get()) || !unused(slot.get()) {
        return None;
    }
    let entry = slot.remove();
    entries
        .closing
        .insert(pack.clone(), closed::stem_of(&entry.path(FileKind::Data)));
    Some(Taken {
        entry,
        _closing: Closing {
            map: Arc::clone(map),
            pack: pack.clone(),
        },
    })
}

/// Drops the entry `taken` holds, which closes its descriptors, unlocks its data file and
/// releases the rest of its charge, then counts it closed, by the bytes its files take, and then
/// its pack leaves [`Entries::closing`]. The files are looked at once no descriptor of them is
/// open: a volume may count the blocks of data written and not yet flushed only once the file's
/// last descriptor is closed (APFS does), so a look before would count fewer bytes than the files
/// take once closed. The entry's cache bytes are released before the closed record charges its
/// files', so they are never charged twice; the record is made before the pack leaves
/// `closing`, so an open that waits for the pack finds it counted.
pub(super) fn close_taken(map: &Map, taken: Taken) {
    let Taken {
        entry,
        _closing: closing,
    } = taken;
    let stem = closed::stem_of(&entry.path(FileKind::Data));
    entry.release_cache_bytes();
    drop(entry);
    let bytes = map.files_bytes(&stem);
    map.lock().closed.close(stem, bytes);
    drop(closing);
}

/// An entry a let-go took out of the map ([`take_if`]). Dropped, it drops the entry first (fields
/// are dropped in the order they are declared), which closes its descriptors and unlocks its data
/// file, and then its pack's mark: so an open that waits for the pack finds the data file
/// unlocked, also when the close panics.
pub(super) struct Taken {
    entry: Arc<InProcEntry>,
    _closing: Closing,
}

/// A pack a let-go is closing ([`Entries::closing`]): dropped, it takes the pack out of the set
/// and wakes the opens that wait.
struct Closing {
    map: Arc<Map>,
    pack: PackId,
}

impl Drop for Closing {
    fn drop(&mut self) {
        self.map.lock().closing.remove(&self.pack);
        self.map.closed.notify_all();
    }
}

impl InProcStore {
    /// [`EntryStore::open`], or [`EntryStore::open_as`] with `pool` the owner of the holder's pool:
    /// a new entry's charge is drawn from that pool if it covers it, once; a pack open already
    /// gives back what the pool held for it (`pooled.rs`).
    fn open_for(
        &self,
        spec: &EntrySpec,
        mut pool: Option<Owner>,
    ) -> Result<Arc<dyn Entry>, EntryError> {
        let layout = StatePageLayout::for_pack(spec.size);
        let manager = &self.limits.manager.0;
        // The reservation a round of room-making gave, and whether one ran.
        let (mut reserved, mut made_room) = (None, false);
        let mut map = self.map.lock();
        let (reservation, layout) = loop {
            while map.closing.contains_key(&spec.pack) {
                #[cfg(test)]
                self.hooks.saw(Step::OpenWaits(spec.pack.clone()));
                map = self.wait_closed(map);
            }
            if let Some(e) = map.open.get(&spec.pack) {
                if e.size() != spec.size {
                    return Err(EntryError::SizeMismatch {
                        pack: spec.pack.clone(),
                        size: spec.size,
                        existing: e.size(),
                    });
                }
                pooled::give_back(manager, pool, spec.size);
                return Ok(e.clone());
            }
            let Some(layout) = layout else {
                return Err(EntryError::TooLarge {
                    pack: spec.pack.clone(),
                    size: spec.size,
                });
            };
            // A pack held by name at another size is refused before anything is reserved.
            map.held.named.check(&spec.pack, spec.size)?;
            let cost = cost_of(&layout);
            // The pool is drawn on once: an open past it reserves as any other open does.
            let over = match reserved
                .take()
                .or_else(|| pooled::draw(manager, pool.take(), &cost, &self.beyond_pool))
                .map_or_else(|| manager.try_reserve_uncounted(&cost), Ok)
            {
                Ok(reservation) => break (reservation, layout),
                Err(over) => over,
            };
            if made_room {
                // A close in flight gives back its entry's charge when it ends.
                if !map.closing.is_empty() {
                    #[cfg(test)]
                    self.hooks.saw(Step::AwaitsCloses);
                    map = self.wait_closed(map);
                    continue;
                }
                // Every entry holding the budget is in use: no room can be made. An entry still
                // unused is one another let-go is taking, which room-making passes over.
                if !map.open.values().any(unused) {
                    self.refused.fetch_add(1, Ordering::Relaxed);
                    manager.note_refusal(over.resource);
                    return Err(EntryError::Budget {
                        pack: spec.pack.clone(),
                        refusal: Box::new(over.refusal(Why::Full)),
                    });
                }
            }
            // The manager calls back into the store's kind, which takes the map's lock.
            drop(map);
            #[cfg(test)]
            self.hooks.saw(Step::MakesRoom(spec.pack.clone()));
            reserved = manager.reserve_uncounted(&cost).ok();
            made_room = true;
            map = self.map.lock();
        };
        let (dir, stem) = entry_dir(&self.dir, &spec.pack);
        let closed = dir.join(&stem);
        let charge = |me: &Weak<InProcEntry>, charge, stamp| {
            // The closed record's charge goes before the open entry's is made: the entry's files
            // are never charged twice.
            map.closed.forget(&closed);
            self.limits.lease(reservation, me, charge, stamp)
        };
        #[cfg(test)]
        self.hooks.before_open(&spec.pack);
        let entry = InProcEntry::open(spec, layout, (&dir, &stem), self.boot, self.punch, charge)?;
        let held = map.held.named.is_held(&spec.pack);
        Self::put_open(&mut map, spec.pack.clone(), entry.clone());
        if held {
            // Its holds by name, counted by its closed entry, are counted by its cells now.
            self.measure_packs(&mut map, [&spec.pack]);
        }
        Ok(entry)
    }
}

impl EntryStore for InProcStore {
    /// An open of a pack a let-go is closing waits until it is closed ([`Entries::closing`]),
    /// then opens it again. An open of a pack that is not open whose entry's charge does not fit
    /// the budget makes room, waits for a close in flight, or is refused (module docs); one whose
    /// charge fits waits for no let-go.
    fn open(&self, spec: &EntrySpec) -> Result<Arc<dyn Entry>, EntryError> {
        self.open_for(spec, None)
    }

    /// [`EntryStore::open`] on behalf of `holder`: an entry the open makes draws its charge from
    /// the pool of `holder`'s mount on the store's manager, when the pool covers it, and is then
    /// never refused nor makes room; the entry of a pack open already is given as `open` gives it,
    /// and what the pool held for it goes back to the budgets at once (`pooled.rs`). With no pool
    /// for `holder`, or one that does not cover the entry, it is `open`.
    fn open_as(&self, spec: &EntrySpec, holder: HolderId) -> Result<Arc<dyn Entry>, EntryError> {
        self.open_for(spec, Some(pooled::owner_of(holder)))
    }

    fn get(&self, pack: &PackId) -> Option<Arc<dyn Entry>> {
        self.map
            .lock()
            .open
            .get(pack)
            .map(|e| e.clone() as Arc<dyn Entry>)
    }

    /// Removes an unheld entry from the store and unlinks its data file, journal and snapshot.
    /// A file already gone counts as unlinked; a failure puts the entry back in the map, listed,
    /// and a retry unlinks what is left. The lock of the old data file is released when the last
    /// reference to the entry drops; the next [`EntryStore::open`] of the pack makes new files.
    ///
    /// The entry's journal is retired before the unlinks ([`InProcEntry::retire`]): a fill or the
    /// committer may still hold the entry, and its journal and snapshot are written by path, which
    /// the pack's next entry takes; a commit or fold of the removed entry would then mark its cells
    /// `present` over the next entry's data file, a hole, read as zeros. The retirement waits for a
    /// commit that is running, its `fdatasync`s included, so it runs as a let-go's fold does:
    /// without the map, the entry out of it and its pack marked closing ([`Entries::closing`]), so
    /// an open of the pack waits for the removal and every other call of the store goes on. An
    /// entry put back after a failed unlink stays retired: what it publishes from then on is not
    /// made durable, and is fetched again after a restart.
    fn remove(&self, pack: &PackId) -> Result<bool, EntryError> {
        let entry = {
            let mut map = self.map.lock();
            let btree_map::Entry::Occupied(slot) = map.open.entry(pack.clone()) else {
                return Ok(false);
            };
            if slot.get().holders() > 0 {
                return Ok(false);
            }
            let entry = slot.remove();
            map.closing
                .insert(pack.clone(), closed::stem_of(&entry.path(FileKind::Data)));
            entry
        };
        let _closing = Closing {
            map: Arc::clone(&self.map),
            pack: pack.clone(),
        };
        entry.retire();
        for file in REMOVAL_ORDER {
            if let Err(source) = unlink(&entry.path(file)) {
                Self::put_open(&mut self.map.lock(), pack.clone(), entry);
                return Err(EntryError::Io {
                    pack: pack.clone(),
                    op: "unlink entry file",
                    source,
                });
            }
        }
        Ok(true)
    }

    fn packs(&self) -> Vec<PackId> {
        self.map.lock().open.keys().cloned().collect()
    }

    fn closed_bytes(&self) -> u64 {
        self.map.lock().closed.bytes()
    }

    fn entries(&self) -> Vec<EntryInfo> {
        self.map
            .lock()
            .open
            .values()
            .map(|e| EntryInfo {
                pack: e.pack().clone(),
                size: e.size(),
                last_use: e.last_use(),
                holders: e.holders(),
                counts: e.counts(),
            })
            .collect()
    }

    fn register_holder(
        &self,
        holder: HolderId,
        counters: Arc<dyn HolderCounters>,
    ) -> Result<(), EntryError> {
        lock(&self.holders).entry(holder).or_insert(counters);
        Ok(())
    }

    /// Checks in the order of the trait (pack, holder, region), all under the map of entries, so
    /// neither a removal of the entry nor a [`EntryStore::drop_holder`] of the holder can come
    /// between the checks and the attachment.
    fn attach(
        &self,
        pack: &PackId,
        holder: HolderId,
        region: CounterRegion,
    ) -> Result<(), EntryError> {
        let map = self.map.lock();
        let entry = map
            .open
            .get(pack)
            .ok_or_else(|| EntryError::UnknownPack { pack: pack.clone() })?;
        let counters = lock(&self.holders)
            .get(&holder)
            .cloned()
            .ok_or(EntryError::UnknownHolder { holder })?;
        let bad = || EntryError::BadRegion {
            pack: pack.clone(),
            region,
        };
        let end = region_end(region, entry.group_count()).ok_or_else(bad)?;
        match entry.region_of(holder) {
            Some(known) if known == region => return Ok(()),
            Some(_) => return Err(bad()),
            None => {}
        }
        counters.ensure_len(end)?;
        entry.attach_region(holder, region, counters);
        Ok(())
    }

    /// Forgets the holder's counters first, so an [`EntryStore::attach`] that starts after can no
    /// longer find them, then its regions and holds on every entry, and its holds of packs that
    /// are not open (of groups, and of whole packs); then measures again, under one more hold of
    /// the map's lock, what of the holds left of the packs it held is on disk (`store_charged.rs`),
    /// before the ledger gives back the bytes of the groups no holder holds now, so what the
    /// account holds never reads less than what is on disk between the two.
    fn drop_holder(&self, holder: HolderId) -> u32 {
        lock(&self.holders).remove(&holder);
        let mut ledger = lock(&self.charged);
        let (entries, mut touched, not_open, mut freed) = {
            let mut map = self.map.lock();
            let by_name = map.held.named.packs_of(holder);
            let before = charged::held_by_name(&map, &by_name);
            let (not_open, freed) = map.held.release(holder);
            ledger.shift(&before, &charged::held_by_name(&map, &by_name));
            let entries = map.open.values().cloned().collect::<Vec<_>>();
            (entries, by_name, not_open, freed)
        };
        let forgotten = entries
            .iter()
            .filter(|e| self.forget(&mut ledger, e, holder, &mut freed));
        let before = touched.len();
        touched.extend(forgotten.map(|e| e.pack().clone()));
        let open = (touched.len() - before) as u32; // One entry per pack; never 2^32 of them.
        // The references this drop took go before the manager hears of the entries: one still
        // held would make an entry look in use (`Kind::in_use`) to the room-making the note
        // wakes, which would let go of nothing and hear no later note.
        drop(entries);
        self.measure_packs(&mut self.map.lock(), &touched);
        ledger.release(freed);
        drop(ledger);
        // An entry the holder let go of may be what a mount that waits for room lacks.
        self.limits.manager.0.note_unused();
        #[cfg(test)]
        self.hooks.saw(Step::Noted);
        open.saturating_add(not_open)
    }

    /// Forgets the holder's counters first, as [`EntryStore::drop_holder`] does, then its region
    /// and holds on the entry of each named pack, each looked up and forgotten under the map of
    /// entries, and its holds by name of each named pack that is not open: no other entry is
    /// visited or referenced, so an idle entry of another holder keeps the map's reference alone
    /// ([`unused`]) while a mount closes, and the work is the holder's packs, not every open entry,
    /// the measure of what of their holds is on disk included (`store_charged.rs`), under the same
    /// hold of the lock. The lock is not held across file work: forgetting a holder changes the
    /// entry's maps and the use of its charge, nothing on disk.
    fn drop_holder_on(&self, holder: HolderId, packs: &[PackId]) -> u32 {
        lock(&self.holders).remove(&holder);
        let mut ledger = lock(&self.charged);
        let released = {
            let mut map = self.map.lock();
            let before = charged::held_by_name(&map, packs);
            let by_name = map.held.named.release_on(holder, packs);
            ledger.shift(&before, &charged::held_by_name(&map, packs));
            let mut freed = by_name.iter().map(Released::bytes).sum::<u64>();
            let released = packs
                .iter()
                .filter_map(|pack| map.open.get(pack))
                .filter(|e| self.forget(&mut ledger, e, holder, &mut freed))
                .count();
            // Measured before the ledger gives the bytes back, as `drop_holder` does.
            self.measure_packs(&mut map, packs);
            ledger.release(freed);
            // At most one entry per pack named; a mount does not open 2^32 packs.
            (released as u32).saturating_add(by_name.len() as u32)
        };
        drop(ledger);
        // An entry the holder let go of may be what a mount that waits for room lacks.
        self.limits.manager.0.note_unused();
        #[cfg(test)]
        self.hooks.saw(Step::Noted);
        released
    }

    /// Under the map of entries: a pack that is open is held in its entry, one that is not (closed,
    /// being closed or removed, or never opened) by name.
    fn hold_groups(
        &self,
        holder: HolderId,
        spec: &EntrySpec,
        groups: &[u32],
    ) -> Result<u32, EntryError> {
        let (spec, groups) = (spec.clone(), groups.to_vec());
        self.hold_groups_charged(holder, spec, groups)
    }
}
