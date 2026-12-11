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
//! take. A removal keeps the entries of the packs its caller names ([`InProcStore::keep_packs`]),
//! by the key each entry's snapshot holds, and every entry while the caller names none yet.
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
//! once, by the store ([`OpenCounts::refused`]) and the manager.

use std::any::Any;
use std::collections::{BTreeMap, BTreeSet, btree_map};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};

use tierstore_fetch_api::entry::{
    Entry, EntryError, EntryInfo, EntrySpec, EntryStore, HolderCounters,
};
use tierstore_fetch_api::ids::{HolderId, PackId, PackKey, PackRoot};
use tierstore_fetch_api::page::{CounterRegion, StatePageLayout};
use tierstore_journal::{BootId, DirFiles, EntryFiles, FileKind};
use tierstore_limits::{Charge, KindId, Lease, Manager, Reservation, Resource, Why};

use super::charge::{FDS_PER_ENTRY, On, cost_of};
use super::closed::{self, Closed};
#[cfg(test)]
use super::fold_hooks::{FoldHooks, Step};
use super::holes::REMOVAL_ORDER;
use super::kind::OpenEntries;
use super::{InProcEntry, lock};
use crate::layout::{StoreError, entry_dir, packs_dir, region_end, unlink};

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

/// What a removal of closed entries asks, once, before it removes any
/// ([`InProcStore::keep_packs`]): the keys of the packs whose entries it keeps, or `None` to keep
/// every closed entry (the caller cannot say yet which packs are needed).
pub type KeepPacks = Arc<dyn Fn() -> Option<BTreeSet<PackKey>> + Send + Sync>;

/// The [`KeepPacks`] of a store, if it was given one.
#[derive(Default)]
struct Keep(Option<KeepPacks>);

impl std::fmt::Debug for Keep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Keep").field(&self.0.is_some()).finish()
    }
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
    /// The packs a let-go took out of `open` and has not closed yet: the entry is folded and
    /// dropped (which unlocks its data file) after the map's lock is released, and its pack leaves
    /// this set, with [`Map::closed`] notified, once it is. An open of such a pack waits
    /// until then, so it never meets the data file still locked or the journal mid-fold.
    pub(super) closing: BTreeSet<PackId>,
    /// The entries closed or left on the volume and not opened again ([`closed`]). A let-go
    /// counts its entry here before the entry is dropped (and its pack leaves `closing`), so an
    /// open that waited for the pack finds it counted, and forgets it.
    pub(super) closed: Closed,
}

impl Entries {
    /// No entry, the closed ones charged on `manager`.
    fn new(manager: Manager) -> Self {
        Self {
            open: BTreeMap::new(),
            closing: BTreeSet::new(),
            closed: Closed::new(manager),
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
    /// The most of them the store holds ([`InProcStore::with_open_most`]); `usize::MAX` for a
    /// store with no such bound (its manager's budget bounds them).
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
    /// The most entries open at once, those closing included, as [`InProcStore::with_open_most`]
    /// gave it.
    open_most: usize,
    /// The opens refused at the budget.
    refused: AtomicU64,
    /// What a removal of closed entries keeps ([`Self::keep_packs`]).
    keep: Mutex<Keep>,
    /// What the entries are charged on ([`InProcStore::with_limits`]).
    limits: Limits,
    #[cfg(test)]
    hooks: FoldHooks,
}

impl InProcStore {
    /// The store of the cache directory `cache` in boot `boot` (`None` when the boot id could
    /// not be read: every restored cell is then `recheck`, section 8): its entries live in
    /// `cache/packs-v2`, which is made if it is missing, and whether eviction may punch is probed
    /// there once ([`punches_inside_a_file`]). It starts with no entry open: an entry is opened,
    /// locked and restored from its journal by [`EntryStore::open`]. It charges its entries on a
    /// manager of its own that bounds nothing, unless [`InProcStore::with_limits`] (or
    /// [`InProcStore::with_open_most`]) gives another.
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
            open_most: usize::MAX,
            refused: AtomicU64::new(0),
            keep: Mutex::default(),
            limits,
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
        lock(&self.map.entries).closed.charge_on(manager.clone());
        self.limits = Limits::new(manager, &self.map);
        self
    }

    /// The manager the store charges its entries on.
    #[must_use]
    pub fn limits(&self) -> &Manager {
        &self.limits.manager.0
    }

    /// This store holding at most `most` entries open at once (0 is taken as 1), those a let-go
    /// is closing included: its entries charged on a manager of their own whose descriptor
    /// budget is `most` entries' ([`FDS_PER_ENTRY`] each), as [`InProcStore::with_limits`]
    /// charges them (module docs). `usize::MAX` bounds nothing: the store keeps its manager. Any
    /// other bound replaces a manager given before it, as [`InProcStore::with_limits`] does, and a
    /// later [`InProcStore::with_limits`] replaces the bound's manager.
    #[must_use]
    pub fn with_open_most(mut self, most: usize) -> Self {
        self.open_most = most.max(1);
        if most == usize::MAX {
            return self;
        }
        let budget = u64::try_from(self.open_most)
            .unwrap_or(u64::MAX)
            .saturating_mul(FDS_PER_ENTRY);
        self.with_limits(
            Manager::builder()
                .budget(Resource::Descriptors, budget, "open entries")
                .build(),
        )
    }

    /// The entries open now against the store's bound, and the opens refused at it.
    #[must_use]
    pub fn open_counts(&self) -> OpenCounts {
        let map = lock(&self.map.entries);
        OpenCounts {
            open: map.open.len() + map.closing.len(),
            limit: self.open_most,
            refused: self.refused.load(Ordering::Relaxed),
        }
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
        lock(&self.map.entries).open.get(pack).cloned()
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
        lock(&self.map.entries)
            .open
            .range(first..)
            .take_while(|(pack, _)| pack.key == *key)
            .map(|(_, entry)| Arc::clone(entry))
            .collect()
    }

    /// The lock of the map of entries, taken once no let-go is closing an entry: every entry a
    /// let-go took out of the map is closed and its data file unlocked.
    fn lock_no_closing(&self) -> MutexGuard<'_, Entries> {
        let mut map = lock(&self.map.entries);
        while !map.closing.is_empty() {
            #[cfg(test)]
            self.hooks.saw(Step::AwaitsCloses);
            map = self.wait_closed(map);
        }
        map
    }

    /// Waits on [`Map::closed`] with `entries`, the lock of the map of entries.
    fn wait_closed<'a>(&self, entries: MutexGuard<'a, Entries>) -> MutexGuard<'a, Entries> {
        self.map
            .closed
            .wait(entries)
            .unwrap_or_else(PoisonError::into_inner)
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
            let map = lock(&self.map.entries);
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
        take_if(&self.map, &mut lock(&self.map.entries), pack, &|_| true)
    }

    /// Drops every entry nothing but the store holds (the entries [`Self::let_go_unused`] lets
    /// go), without closing them: no journal is folded, so the call does no file work but the
    /// closing of each entry's descriptors, which unlocks its data file, and a look at the sizes
    /// of its files (under the map), to count it closed. It is what a crash leaves: the next open
    /// of a pack replays its journal, whose committed cells come back, and folds it then. The
    /// process an update takes over from calls it while its successor waits for the node's writes
    /// to end, and at each pass of its evictor after that, for the entries in use then; a fold per
    /// entry, of thousands, is minutes of `fdatasync` there. What a fold would
    /// have recorded and the journal does not is lost: the entry's last use since its last fold,
    /// and a failed recheck, which is checked again. How many were dropped.
    ///
    /// Under the map of entries, so no [`EntryStore::get`] or [`EntryStore::open`] takes a
    /// reference to an entry between the look and its removal; taken once no let-go (the
    /// evictor's pass) is closing an entry, so every entry nothing uses is unlocked when it
    /// returns.
    pub fn drop_unused(&self) -> usize {
        let mut map = self.lock_no_closing();
        let mut dropped = Vec::new();
        map.open.retain(|_, e| {
            let keep = !unused(e);
            if !keep {
                dropped.push(closed::stem_of(&e.path(FileKind::Data)));
            }
            keep
        });
        let count = dropped.len();
        for stem in dropped {
            let bytes = closed::files_bytes(&stem);
            map.closed.close(stem, bytes);
        }
        count
    }

    /// The bytes on the volume of the closed entries: those a let-go or a drop of this store
    /// closed, and those an earlier process left that [`Self::count_left`] counted, which are not
    /// opened again nor removed. Their files take the volume as an open entry's do, and no open of
    /// this store holds them: the evictor counts them against its target and removes them first
    /// ([`Self::remove_closed`]).
    #[must_use]
    pub fn closed_bytes(&self) -> u64 {
        lock(&self.map.entries).closed.bytes()
    }

    /// Counts closed the entries another process left in the store's directory: each entry whose
    /// data file no open file holds the lock of, that this store neither has open nor closed
    /// itself. They come first in the order of [`Self::remove_closed`], the least recently written
    /// first. A count again looks again at the entries counted so before: one another process has
    /// opened since (its data file locked) or removed since leaves the count, and one written since
    /// is counted by the bytes its files take now. The successor of an update calls it when it
    /// takes the write role, while the process it took over from still runs (what that one let go
    /// of at the hand-over is then unlocked), and the evictor when it takes the evictor lock. The
    /// directory is read, and each data file locked and let go, without the map of entries; the
    /// entries found are counted under it, so an entry opened meanwhile is not. One count runs at
    /// a time. What it counted that was not counted before.
    pub fn count_left(&self) -> ClosedEntries {
        let _counting = lock(&self.counting);
        let own = self.own();
        let found = closed::unlocked_in(&self.dir, &own);
        let mut map = lock(&self.map.entries);
        let own = Self::own_in(&map);
        let before: BTreeSet<PathBuf> = map.closed.left_stems().cloned().collect();
        let mut seen = BTreeSet::new();
        let mut counted = ClosedEntries::default();
        for (stem, written, bytes) in found.into_iter().filter(|(stem, _, _)| !own.contains(stem)) {
            if !before.contains(&stem) {
                counted.entries += 1;
                counted.bytes = counted.bytes.saturating_add(bytes);
            }
            map.closed.left(stem.clone(), written, bytes);
            seen.insert(stem);
        }
        for stem in before.difference(&seen) {
            map.closed.forget(stem);
        }
        counted
    }

    /// The stems of the entries the store has open or closed itself.
    fn own(&self) -> BTreeSet<PathBuf> {
        Self::own_in(&lock(&self.map.entries))
    }

    /// The stems of the entries `map` has open or counts closed by this store.
    fn own_in(map: &Entries) -> BTreeSet<PathBuf> {
        map.open
            .values()
            .map(|e| closed::stem_of(&e.path(FileKind::Data)))
            .chain(map.closed.closed_stems().cloned())
            .collect()
    }

    /// Has each removal of closed entries from now on ask `keep` which packs' entries it keeps
    /// ([`Self::remove_closed`]), in place of the one given before. A store given none keeps no
    /// entry for its pack.
    pub fn keep_packs(&self, keep: KeepPacks) {
        lock(&self.keep).0 = Some(keep);
    }

    /// Removes closed entries, the first of the order first (those an earlier process left, the
    /// least recently written first, then those this store closed, in the order it closed them),
    /// until their files took at least `excess` bytes or none is left: what it removed, each entry
    /// by the bytes it was counted with or those its files take now, whichever is more. Each is
    /// removed under the map of entries, its data file locked (so an open of its pack, here or in
    /// another process, comes before the removal or after it, and makes the entry anew), with its
    /// journal and snapshot. An entry another process has open now (the instance an update hands
    /// the node to, or the one it took it from) is kept, and stays counted: its files take the
    /// volume still. So is one whose data file cannot be opened or whose files cannot all be
    /// unlinked; one whose data file is gone already is removed. And so is the entry of a pack
    /// [`Self::keep_packs`] names, by the key its snapshot holds (one whose snapshot cannot be read
    /// is removed: an open of it starts it empty), or every entry while that names none: it is
    /// asked once, before the map of entries is locked, and only for an `excess`; the snapshot is
    /// read out of the map's lock.
    pub fn remove_closed(&self, excess: u64) -> ClosedEntries {
        let mut removed = ClosedEntries::default();
        if excess == 0 {
            return removed;
        }
        let keep = lock(&self.keep).0.clone();
        let named = match keep.map(|keep| keep()) {
            None => BTreeSet::new(),
            Some(None) => return removed,
            Some(Some(named)) => named,
        };
        let mut cursor = None;
        while removed.bytes < excess {
            let Some((place, bytes)) = lock(&self.map.entries).closed.after(cursor.as_ref()) else {
                break;
            };
            // The key is read out of the map's lock: a read of the snapshot is file work, and an
            // open of the pack meanwhile locks the data file, which the removal then finds.
            let kept = !named.is_empty()
                && closed::key_of(&place.1).is_some_and(|key| named.contains(&key));
            if !kept {
                let mut map = lock(&self.map.entries);
                // Its files may have grown since it was counted (another process opened it
                // meanwhile).
                let freed = bytes.max(closed::files_bytes(&place.1));
                if closed::remove_files(&place.1) {
                    map.closed.forget(&place.1);
                    removed.entries += 1;
                    removed.bytes = removed.bytes.saturating_add(freed);
                }
            }
            cursor = Some(place);
        }
        removed
    }

    /// The store with eviction by punch turned off, as on a volume that cannot punch.
    #[cfg(test)]
    pub(crate) fn without_punch(mut self) -> Self {
        self.punch = false;
        self
    }

    /// Forgets `holder` on the entry `e`, which a drop of the holder visits; whether the entry
    /// had a region or a hold of it.
    fn forget(&self, e: &InProcEntry, holder: HolderId) -> bool {
        #[cfg(test)]
        self.hooks.saw(Step::Forgets(e.pack().clone()));
        e.forget_holder(holder)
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
    entries.closing.insert(pack.clone());
    Some(Taken {
        entry,
        _closing: Closing {
            map: Arc::clone(map),
            pack: pack.clone(),
        },
    })
}

/// Counts the entry `taken` holds closed, by the bytes its files take, and drops it, which closes
/// its descriptors, unlocks its data file and releases the rest of its charge; then its pack
/// leaves [`Entries::closing`]. The entry's cache bytes are released before the closed record
/// charges its files', so they are never charged twice; the record is made before the pack
/// leaves `closing`, so an open that waits for the pack finds it counted.
pub(super) fn close_taken(map: &Map, taken: Taken) {
    let stem = closed::stem_of(&taken.entry.path(FileKind::Data));
    let bytes = closed::files_bytes(&stem);
    taken.entry.release_cache_bytes();
    lock(&map.entries).closed.close(stem, bytes);
    drop(taken);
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
        lock(&self.map.entries).closing.remove(&self.pack);
        self.map.closed.notify_all();
    }
}

impl EntryStore for InProcStore {
    /// An open of a pack a let-go is closing waits until it is closed ([`Entries::closing`]),
    /// then opens it again. An open of a pack that is not open whose entry's charge does not fit
    /// the budget makes room, waits for a close in flight, or is refused (module docs); one whose
    /// charge fits waits for no let-go.
    fn open(&self, spec: &EntrySpec) -> Result<Arc<dyn Entry>, EntryError> {
        let layout = StatePageLayout::for_pack(spec.size);
        let manager = &self.limits.manager.0;
        // The reservation a round of room-making gave, and whether one ran.
        let (mut reserved, mut made_room) = (None, false);
        let mut map = lock(&self.map.entries);
        let (reservation, layout) = loop {
            while map.closing.contains(&spec.pack) {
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
                return Ok(e.clone());
            }
            let Some(layout) = layout else {
                return Err(EntryError::TooLarge {
                    pack: spec.pack.clone(),
                    size: spec.size,
                });
            };
            let cost = cost_of(&layout);
            let over = match reserved
                .take()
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
            map = lock(&self.map.entries);
        };
        let (dir, stem) = entry_dir(&self.dir, &spec.pack);
        let closed = dir.join(&stem);
        let charge = |me: &Weak<InProcEntry>, charge, stamp| {
            // The closed record's charge goes before the open entry's is made: the entry's files
            // are never charged twice.
            map.closed.forget(&closed);
            self.limits.lease(reservation, me, charge, stamp)
        };
        let entry = InProcEntry::open(spec, layout, (&dir, &stem), self.boot, self.punch, charge)?;
        map.open.insert(spec.pack.clone(), entry.clone());
        Ok(entry)
    }

    fn get(&self, pack: &PackId) -> Option<Arc<dyn Entry>> {
        lock(&self.map.entries)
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
            let mut map = lock(&self.map.entries);
            let btree_map::Entry::Occupied(slot) = map.open.entry(pack.clone()) else {
                return Ok(false);
            };
            if slot.get().holders() > 0 {
                return Ok(false);
            }
            let entry = slot.remove();
            map.closing.insert(pack.clone());
            entry
        };
        let _closing = Closing {
            map: Arc::clone(&self.map),
            pack: pack.clone(),
        };
        entry.retire();
        for file in REMOVAL_ORDER {
            if let Err(source) = unlink(&entry.path(file)) {
                lock(&self.map.entries).open.insert(pack.clone(), entry);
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
        lock(&self.map.entries).open.keys().cloned().collect()
    }

    fn closed_bytes(&self) -> u64 {
        lock(&self.map.entries).closed.bytes()
    }

    fn entries(&self) -> Vec<EntryInfo> {
        lock(&self.map.entries)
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
        let map = lock(&self.map.entries);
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
    /// longer find them, then its regions and holds on every entry.
    fn drop_holder(&self, holder: HolderId) -> u32 {
        lock(&self.holders).remove(&holder);
        let entries: Vec<Arc<InProcEntry>> =
            lock(&self.map.entries).open.values().cloned().collect();
        // One entry per pack; a store does not hold 2^32 of them.
        entries.iter().filter(|e| self.forget(e, holder)).count() as u32
    }

    /// Forgets the holder's counters first, as [`EntryStore::drop_holder`] does, then its region
    /// and holds on the entry of each named pack, each looked up and forgotten under the map of
    /// entries: no other entry is visited or referenced, so an idle entry of another holder keeps
    /// the map's reference alone ([`unused`]) while a mount closes, and the work is the holder's
    /// packs, not every open entry. The lock is not held across file work: forgetting a holder
    /// changes the entry's maps and the use of its charge, nothing on disk.
    fn drop_holder_on(&self, holder: HolderId, packs: &[PackId]) -> u32 {
        lock(&self.holders).remove(&holder);
        let map = lock(&self.map.entries);
        let released = packs
            .iter()
            .filter_map(|pack| map.open.get(pack))
            .filter(|e| self.forget(e, holder))
            .count();
        // At most one entry per pack named; a mount does not open 2^32 packs.
        released as u32
    }
}
