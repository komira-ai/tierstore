//! [`InProcEntry`]: the cells of one pack in process (5.6 (a)).

use std::collections::BTreeMap;
use std::io;
#[cfg(target_os = "linux")]
use std::os::fd::AsFd;
use std::os::unix::fs::FileExt as _;
use std::path::Path;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64};
use std::sync::{Arc, Mutex, Weak};

use rustix::fs::FlockOperation;
use tierstore_fetch_api::cell::{CellByte, CellState, STATE_MASK, Transition};
use tierstore_fetch_api::entry::{
    CellCounts, ClaimedCell, CommitReport, Entry, EntryError, EntryFds, EntrySpec, EvictStep,
    HolderCounters, PunchReport, ReaderCounters, Settle, StateView,
};
use tierstore_fetch_api::holds::{GroupHolds, HeldBy, group_bytes};
use tierstore_fetch_api::ids::{CellRun, HolderId, PackId};
use tierstore_fetch_api::page::{
    CELL_SHIFT, CounterRegion, GROUP_CELLS, StatePageLayout, epoch_of,
};
use tierstore_journal::{BootId, CellStates, DirFiles, EntryFiles, EntryJournal, FileKind};
use tierstore_limits::{Charge, Lease};

use super::cells::Cells;
use super::charge::{Charged, charge_of, counts_as_use, use_delta};
use super::holes::{cells_in, holes};
use super::kind::{IDLE_FOLD_MS, JOURNAL_FOLD_BYTES};
use super::{SEQ, lock};
use crate::layout::flock_err;

/// A holder's region of this entry and the counters it lives in.
type Attached = (CounterRegion, Arc<dyn HolderCounters>);

/// The files of an entry, shared by the entry (which writes and reads the data file) and its
/// journal (which orders the syncs).
pub(crate) type Files = Arc<DirFiles>;

/// One cache entry in process: the sparse data file held under `flock(LOCK_EX)`, its journal and
/// snapshot ([`EntryJournal`], shared with the Linux store's design: section 8), the cell bytes
/// and touch epochs, a reader counter per 16-cell group, the counter regions of attached holders
/// and the holds.
///
/// **On Linux** the cell bytes and touch epochs live in a sealed state memfd, as the Linux
/// store's do (`MOUNT_SEALS`: a mount maps it read-only and can never write it), filled from the
/// journal's recovery, and the entry passes it with a read-only descriptor of its data file
/// ([`Entry::fds`] is `Some`): the daemon's in-process store can serve the tree mounts of its own
/// process through the mount protocol (5.1, 5.4), and keeps the journal replay the Linux store
/// lacks. A mount's counters are read through the holders' [`HolderCounters`] its server
/// registered.
///
/// **On macOS** the cells and epochs are atomics on the heap: the NFS server runs in the
/// tierstore process, so nothing is passed to another process (no state memfd, no counter memfd,
/// no descriptor: [`Entry::fds`] is `None`).
///
/// The process's own reads take this entry's own counters ([`ReaderCounters`]) under the reader
/// protocol of 5.1 ([`InProcEntry::read_at`]). Every transition is the same `SeqCst` CAS as the
/// Linux store's.
///
/// The process that opened the entry holds the lock for the entry's life (the lock is released
/// when the last reference drops); another process cannot open the entry, so it reads and evicts
/// nothing of it (7).
///
/// The entry is charged on its store's resource manager for what it holds (`charge.rs`): its
/// descriptors, the memory of its cells, and the cache's bytes of its cells that count as use,
/// which each transition of a cell keeps up to date. Its last use is the stamp of that charge. The
/// charge is released when the last reference drops, after the entry's files have closed.
#[derive(Debug)]
pub struct InProcEntry {
    pack: PackId,
    size: u64,
    layout: StatePageLayout,
    files: Files,
    journal: EntryJournal<Files>,
    /// The cell bytes and touch epochs: the state memfd's page on Linux, the heap elsewhere.
    cells: Cells,
    /// A read-only descriptor of the data file, the one [`Entry::fds`] passes (opened after the
    /// lock, as the Linux store's is).
    #[cfg(target_os = "linux")]
    data_ro: std::fs::File,
    /// The readers of this process (the NFS server's reads, a re-hash), per 16-cell group.
    readers: Box<[AtomicU32]>,
    holders: Mutex<BTreeMap<HolderId, u32>>,
    /// The holds of groups ([`tierstore_fetch_api::entry::EntryStore::hold_groups`]).
    groups: GroupHolds,
    attached: Mutex<BTreeMap<HolderId, Attached>>,
    /// Whether the volume releases a punched run inside the file; when it does not,
    /// [`Entry::punch`] refuses and eviction takes whole entries only (5.6 (b)).
    punch: bool,
    /// The last use the entry's snapshot records: the one its open restored, then the one each
    /// fold of [`InProcEntry::close`] was asked to write (whether or not the fold succeeded).
    folded: AtomicU64,
    /// The entry's charge and the stamp of its last use. The last field, so it is released after
    /// every other is dropped: the files, the state memfd and the read-only descriptor first.
    charged: Charged,
}

/// The error of `op` on `pack`'s files.
pub(crate) fn io_err(pack: &PackId, op: &'static str) -> impl FnOnce(io::Error) -> EntryError {
    let pack = pack.clone();
    move |source| EntryError::Io { pack, op, source }
}

/// An entry whose files [`InProcEntry::open`] has opened, locked and replayed, not charged yet:
/// [`Opened::register`] makes it the entry. Dropped instead, it closes its files, which unlocks
/// its data file.
#[derive(Debug)]
pub(crate) struct Opened {
    pack: PackId,
    size: u64,
    layout: StatePageLayout,
    files: Files,
    journal: EntryJournal<Files>,
    cells: Cells,
    #[cfg(target_os = "linux")]
    data_ro: std::fs::File,
    /// The groups of the entry's cells.
    groups: u32,
    punch: bool,
    /// The last use the snapshot records.
    last_use: u64,
    /// The cells that count as use.
    used: u64,
}

impl Opened {
    /// The entry, its lease given by `register`, called once with the entry, the charge of what
    /// it holds and its last use. No file work and no failure: the store calls it under its
    /// map's lock, with the entry's place in the map.
    pub(crate) fn register(
        self,
        register: impl FnOnce(&Weak<InProcEntry>, Charge, u64) -> Lease,
    ) -> Arc<InProcEntry> {
        let charge = charge_of(&self.layout, self.used);
        Arc::new_cyclic(|me| InProcEntry {
            pack: self.pack,
            size: self.size,
            layout: self.layout,
            files: self.files,
            journal: self.journal,
            cells: self.cells,
            #[cfg(target_os = "linux")]
            data_ro: self.data_ro,
            readers: (0..self.groups).map(|_| AtomicU32::new(0)).collect(),
            holders: Mutex::new(BTreeMap::new()),
            groups: GroupHolds::new(self.groups),
            attached: Mutex::new(BTreeMap::new()),
            punch: self.punch,
            folded: AtomicU64::new(self.last_use),
            charged: Charged::new(register(me, charge, self.last_use), self.used),
        })
    }
}

/// Removes the journal and the snapshots of the entry of `files`; one that is not there is not
/// an error.
fn remove_journal_state(files: &DirFiles) -> io::Result<()> {
    for kind in [
        FileKind::Journal,
        FileKind::Snapshot,
        FileKind::SnapshotTemp,
    ] {
        match std::fs::remove_file(files.path(kind)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    Ok(())
}

impl InProcEntry {
    /// Runs `read` on the data file, the offset of `cell` in it and its length, under the reader
    /// protocol of [`Entry::read_cell`]; an error of `read` is that of a `pread`.
    fn under_protocol<T>(
        &self,
        cell: u32,
        read: impl FnOnce(&std::fs::File, u64, usize) -> io::Result<T>,
    ) -> Result<T, EntryError> {
        let slot = self.slot(cell)?;
        let group = cell / GROUP_CELLS;
        self.enter(group);
        let byte = CellByte(slot.load(SEQ));
        let result = match byte.state() {
            Some(CellState::Recheck | CellState::Present) => {
                let (offset, len) = self.byte_range(CellRun {
                    first: cell,
                    count: 1,
                });
                // A cell is at most 1 MiB.
                read(self.data(), offset, len as usize).map_err(io_err(&self.pack, "pread"))
            }
            _ => Err(EntryError::NotReadable {
                pack: self.pack.clone(),
                cell,
                state: byte,
            }),
        };
        self.leave(group);
        result
    }

    /// Opens the entry `spec` in the directory `dir`, its files named `<stem>.pack` and so on, in
    /// boot `boot` (`None` when the boot id could not be read): opens the data file (creating
    /// it), locks it, gives it the pack's size if it has another (a power loss can lose an
    /// `ftruncate` that was never synced), syncs the directory when it created the file, then
    /// replays the snapshot and journal ([`EntryJournal::open`]). Cells committed in this boot
    /// come back `present` (and durable), cells of another boot `recheck`, every other `absent`;
    /// a cell committed in this boot over a hole of the data file comes back `recheck` too. A
    /// data file of another size (one the open made is empty) has its journal and snapshot
    /// removed first: they name the cells of the file before it.
    ///
    /// Nothing is changed on disk unless the lock is won: a data file another process (or another
    /// store in this one: `flock` is per open file) has locked is
    /// [`EntryError::HeldByOtherProcess`], and any other failure of the lock [`EntryError::Io`]
    /// with the op `"flock"`. `layout` is the pack's ([`StatePageLayout::for_pack`] of its size),
    /// which the caller found before it charged the entry.
    ///
    /// This is the whole of the entry's file work: what it returns is made into the entry by
    /// [`Opened::register`], which does none, so the store runs this out of its map's lock and the
    /// registration under it.
    pub(crate) fn open(
        spec: &EntrySpec,
        layout: StatePageLayout,
        (dir, stem): (&Path, &str),
        boot: Option<BootId>,
        punch: bool,
    ) -> Result<Opened, EntryError> {
        let pack = &spec.pack;
        std::fs::create_dir_all(dir).map_err(io_err(pack, "make entry directory"))?;
        let created = !dir
            .join(format!("{stem}{}", FileKind::Data.suffix()))
            .exists();
        let files = Arc::new(DirFiles::open(dir, stem).map_err(io_err(pack, "open data file"))?);
        rustix::fs::flock(files.data(), FlockOperation::NonBlockingLockExclusive)
            .map_err(flock_err(pack))?;
        let len = files
            .data()
            .metadata()
            .map_err(io_err(pack, "stat data file"))?
            .len();
        if len != spec.size {
            // A data file not of the entry's size is new (this open made it: a removal cut short,
            // or a sweep of an older release, which unlinked the data file first, left the journal
            // state of the one before; or it was never sized) or was cut short: the journal and
            // snapshot beside it name cells of another file, which would be read from its hole.
            // Made durable before the file is sized: a sized file is never left beside them.
            #[cfg(test)]
            super::cost::count(|c| c.syncs += 1);
            remove_journal_state(&files)
                .and_then(|()| files.sync_dir())
                .map_err(io_err(
                    pack,
                    "remove the journal state of another data file",
                ))?;
            files
                .set_len(FileKind::Data, spec.size)
                .map_err(io_err(pack, "size data file"))?;
        }
        if created {
            #[cfg(test)]
            super::cost::count(|c| c.syncs += 1);
            files
                .sync_dir()
                .map_err(io_err(pack, "fsync entry directory"))?;
        }
        #[cfg(test)]
        super::cost::count(|c| c.syncs += 1);
        let (journal, mut recovery) = EntryJournal::open(files.clone(), spec, boot)?;
        if recovery.count(CellState::Present) > 0 {
            // A cell committed in this boot over a hole of the data file (a data file made again
            // beside the journal state of the one before) reads as zeros: it is re-hashed before
            // it is served, never trusted.
            let found = holes(files.data(), spec.size)
                .map_err(io_err(pack, "find the holes of the data file"))?;
            for cell in journal.distrust(&cells_in(&found)) {
                recovery.cells[cell as usize] = CellByte::new(CellState::Recheck, false);
            }
        }
        let groups = layout.group_count();
        let cells =
            Cells::new(layout, &recovery.cells).map_err(io_err(pack, "create state memfd"))?;
        #[cfg(target_os = "linux")]
        let data_ro = std::fs::File::open(files.path(FileKind::Data))
            .map_err(io_err(pack, "open data file read-only"))?;
        let used = recovery
            .cells
            .iter()
            .filter(|b| counts_as_use(b.state()))
            .count() as u64;
        Ok(Opened {
            pack: pack.clone(),
            size: spec.size,
            layout,
            files,
            journal,
            cells,
            #[cfg(target_os = "linux")]
            data_ro,
            groups,
            punch,
            last_use: recovery.last_use,
            used,
        })
    }

    /// The cells that count as use (`present + claimed + recheck`), as the tally each transition
    /// keeps.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn used_cells(&self) -> u64 {
        self.charged.used_cells()
    }

    /// What the entry is charged now.
    pub(crate) fn charge(&self) -> Charge {
        self.charged.charge()
    }

    /// The bytes of the cells of the held groups that count as use (`present + claimed +
    /// recheck`, a whole cell each, as the entry's charge counts them), each group at most its
    /// size ([`group_bytes`]): what of the holds of the entry its charge of the cache's bytes
    /// counts already. Each cell of a held group is loaded once; a group no holder holds is not
    /// looked at.
    pub(crate) fn held_present(&self) -> u64 {
        (0..self.group_count())
            .filter(|&group| self.groups.is_held(group))
            .fold(0u64, |sum, group| {
                let first = group.saturating_mul(GROUP_CELLS);
                let used = (first..first.saturating_add(GROUP_CELLS))
                    .filter(|&cell| counts_as_use(self.state_of(cell)))
                    .count() as u64;
                let bytes = (used << CELL_SHIFT).min(group_bytes(self.size, group));
                sum.saturating_add(bytes)
            })
    }

    /// Releases the entry's charge of the cache's bytes, before it is counted closed.
    pub(super) fn release_cache_bytes(&self) {
        self.charged.release_cache_bytes();
    }

    /// The path of the entry's `file`.
    #[must_use]
    pub fn path(&self, file: FileKind) -> std::path::PathBuf {
        self.files.path(file)
    }

    /// Whether [`Entry::punch`] releases runs (the volume punches inside a file; 5.6 (b)).
    #[must_use]
    pub fn can_punch(&self) -> bool {
        self.punch
    }

    /// The number of 16-cell groups, the length of a holder's region for this pack.
    pub(crate) fn group_count(&self) -> u32 {
        self.layout.group_count()
    }

    /// Folds the journal into a new snapshot with the last use (section 8: at entry close), so the
    /// next open in this boot replays nothing.
    pub fn close(&self) -> Result<(), EntryError> {
        #[cfg(test)]
        super::cost::count(|c| {
            c.folds += 1;
            c.syncs += 1;
        });
        let last = Entry::last_use(self);
        // Recorded before the fold: a fold that fails is not due again until the entry is used.
        self.folded.store(last, SEQ);
        self.journal.fold(last)
    }

    /// Whether the store's background fold is due for the entry (`kind.rs`): it has been idle
    /// for [`IDLE_FOLD_MS`] at `now_ms` since a use its snapshot does not record, or its journal
    /// reached [`JOURNAL_FOLD_BYTES`]. The caller checks first that nothing else holds the entry,
    /// so no commit holds its journal's lock.
    pub(crate) fn fold_due(&self, now_ms: u64) -> bool {
        let last = Entry::last_use(self);
        let idle = last > self.folded.load(SEQ) && now_ms.saturating_sub(last) >= IDLE_FOLD_MS;
        idle || self.journal.bytes() >= JOURNAL_FOLD_BYTES
    }

    /// Retires the entry's journal, before its store unlinks its files: a reference that outlives
    /// the removal commits and folds nothing into the paths the pack's next entry takes
    /// ([`EntryJournal::retire`]).
    pub(crate) fn retire(&self) {
        self.journal.retire();
    }

    /// The region `holder` attached, if any.
    pub(crate) fn region_of(&self, holder: HolderId) -> Option<CounterRegion> {
        lock(&self.attached).get(&holder).map(|(r, _)| *r)
    }

    /// Records `holder`'s `region` (the store checked it and mapped it) and takes its hold.
    pub(crate) fn attach_region(
        &self,
        holder: HolderId,
        region: CounterRegion,
        counters: Arc<dyn HolderCounters>,
    ) {
        lock(&self.attached).insert(holder, (region, counters));
        self.hold(holder);
    }

    /// The lifeline of `holder` hung up: forgets its region and every hold of it, those of groups
    /// included. Whether it had any, and the groups whose last holder it was.
    pub(crate) fn release_holder(&self, holder: HolderId) -> (bool, Vec<u32>) {
        let region = lock(&self.attached).remove(&holder).is_some();
        let mut holders = lock(&self.holders);
        let held = holders.remove(&holder).is_some();
        let groups = self.groups.release(holder);
        self.mark_held(&holders);
        let had = region || held || groups.is_some();
        (had, groups.unwrap_or_default())
    }

    /// Which of `groups` no holder holds now.
    pub(crate) fn unheld(&self, groups: &[u32]) -> Vec<u32> {
        self.groups.unheld(groups)
    }

    /// Adds to `into` what each holder holds of the entry's groups, each group counted to the
    /// holder of the lowest id that holds it ([`GroupHolds::held_by`]).
    pub(crate) fn held_by(&self, into: &mut BTreeMap<HolderId, HeldBy>) {
        self.groups.held_by(self.size(), into);
    }

    /// Whether `holder` holds a group of the entry ([`GroupHolds::holds`]).
    pub(crate) fn holds_groups(&self, holder: HolderId) -> bool {
        self.groups.holds(holder)
    }

    /// Holds `groups` (checked by the store) for `holder`: how many no holder held before.
    pub(crate) fn hold_groups(&self, holder: HolderId, groups: &[u32]) -> u32 {
        let holders = lock(&self.holders);
        let new = self.groups.hold(holder, groups);
        self.mark_held(&holders);
        new
    }

    /// Marks the entry's charge in use while a holder holds it or a group of it (`holders`, the
    /// entry's holders, locked by the caller so that two changes mark in their order).
    fn mark_held(&self, holders: &BTreeMap<HolderId, u32>) {
        self.charged
            .held(!holders.is_empty() || self.groups.holders_besides(|_| false) > 0);
    }

    /// The data file, for reads.
    pub(crate) fn data(&self) -> &std::fs::File {
        self.files.data()
    }

    pub(crate) fn slot(&self, cell: u32) -> Result<&AtomicU8, EntryError> {
        self.cells
            .cell(cell)
            .ok_or_else(|| EntryError::CellOutOfRange {
                pack: self.pack.clone(),
                cell,
                cells: self.layout.cell_count,
            })
    }

    /// The CAS of `t` on `cell`, from the byte loaded (the `durable` bit included); whether it
    /// won. A cell outside the pack never wins. A won transition into or out of the cells that
    /// count as use changes the tally of the entry's charge.
    fn cas(&self, cell: u32, t: Transition) -> bool {
        let won = self.cells.cell(cell).is_some_and(|slot| {
            slot.fetch_update(SEQ, SEQ, |b| t.apply(CellByte(b)).map(|n| n.0))
                .is_ok()
        });
        let delta = use_delta(t);
        if won && delta != 0 {
            self.charged.shift(delta);
        }
        won
    }

    /// The state of `cell`, `None` outside the pack.
    fn state_of(&self, cell: u32) -> Option<CellState> {
        StateView::load(self, cell).and_then(CellByte::state)
    }

    /// The pack's byte range of `run` (clipped at the pack's end), as `(offset, length)`.
    pub(crate) fn byte_range(&self, run: CellRun) -> (u64, u64) {
        let start = u64::from(run.first) << CELL_SHIFT;
        let end = ((u64::from(run.first) + u64::from(run.count)) << CELL_SHIFT).min(self.size);
        (start, end - start)
    }

    /// Sets the byte of `cell` with a plain store: a test's way to make a state no trait method
    /// makes in place (`recheck`, which a restart in another boot makes).
    #[cfg(test)]
    pub(crate) fn force(&self, cell: u32, byte: CellByte) {
        let was = CellByte(self.slot(cell).unwrap().swap(byte.0, SEQ));
        self.charged
            .shift(i64::from(counts_as_use(byte.state())) - i64::from(counts_as_use(was.state())));
    }

    /// The entry's charge, for the test hook of its release.
    #[cfg(test)]
    pub(crate) fn charged(&self) -> &Charged {
        &self.charged
    }

    /// The entry's files, held weakly: dropped once the entry and its journal are.
    #[cfg(test)]
    pub(crate) fn files_weak(&self) -> std::sync::Weak<DirFiles> {
        Arc::downgrade(&self.files)
    }
}

impl CellStates for InProcEntry {
    fn load(&self, cell: u32) -> Option<CellByte> {
        StateView::load(self, cell)
    }

    fn mark_durable(&self, cell: u32) -> bool {
        self.cas(cell, Transition::Durable)
    }

    fn last_use(&self) -> u64 {
        self.charged.last_use()
    }
}

impl StateView for InProcEntry {
    fn cell_count(&self) -> u32 {
        self.layout.cell_count
    }

    fn load(&self, cell: u32) -> Option<CellByte> {
        self.cells.cell(cell).map(|c| CellByte(c.load(SEQ)))
    }
}

impl ReaderCounters for InProcEntry {
    fn enter(&self, group: u32) {
        if let Some(c) = self.readers.get(group as usize) {
            c.fetch_add(1, SEQ);
        }
    }

    fn leave(&self, group: u32) {
        if let Some(c) = self.readers.get(group as usize) {
            c.fetch_sub(1, SEQ);
        }
    }
}

impl Entry for InProcEntry {
    fn pack(&self) -> &PackId {
        &self.pack
    }

    fn size(&self) -> u64 {
        self.size
    }

    fn state(&self) -> &dyn StateView {
        self
    }

    fn claim(&self, run: CellRun) -> Vec<ClaimedCell> {
        run.cells()
            .filter(|c| self.cas(*c, Transition::Claim))
            .map(ClaimedCell::won)
            .collect()
    }

    fn abandon(&self, cell: ClaimedCell) {
        self.cas(cell.cell(), Transition::Abandon);
    }

    /// Checks the cell is claimed and the length, writes the bytes with `pwrite` while the cell is
    /// still `claimed` (no reader serves a claimed cell), then CAS `claimed -> present` and tells
    /// the journal, so the next commit makes it durable. A wrong length or a failed write returns
    /// the cell to `absent`.
    fn publish(&self, cell: ClaimedCell, bytes: &[u8]) -> Result<(), EntryError> {
        let c = cell.cell();
        if self.state_of(c) != Some(CellState::Claimed) {
            return Err(EntryError::NotClaimed {
                pack: self.pack.clone(),
                cell: c,
            });
        }
        let (offset, len) = self.byte_range(CellRun { first: c, count: 1 });
        let written = if bytes.len() as u64 == len {
            self.files
                .write_at(FileKind::Data, offset, bytes)
                .map_err(io_err(&self.pack, "pwrite"))
        } else {
            Err(EntryError::CellLength {
                pack: self.pack.clone(),
                cell: c,
                expected: len,
                got: bytes.len() as u64,
            })
        };
        if let Err(e) = written {
            self.cas(c, Transition::Abandon);
            return Err(e);
        }
        // Claimed, and only its token (consumed here) leaves that state.
        self.cas(c, Transition::Publish);
        self.journal.published(c);
        Ok(())
    }

    fn mark_bad(&self, cell: ClaimedCell) {
        self.cas(cell.cell(), Transition::MarkBad);
    }

    /// The CAS of the step. An abort that returns a cell that is not durable to `present` tells
    /// the journal again: a commit that met the cell `evicting` left it pending, and this makes
    /// sure the next commit sees it.
    fn evict_cell_cas(&self, cell: u32, step: EvictStep) -> bool {
        let won = self.cas(cell, step.transition());
        let undurable = StateView::load(self, cell).is_some_and(|b| !b.durable());
        if won && step == EvictStep::Abort && undurable {
            self.journal.published(cell);
        }
        won
    }

    /// On a volume that punches: the journal's batch ([`EntryJournal::punch`]: one `PUNCH`
    /// record per run, one journal sync, then the punches). On one that does not
    /// ([`InProcEntry::can_punch`] is `false`), the cells are checked as the journal checks them
    /// ([`EntryError::CellOutOfRange`], [`EntryError::NotEvicting`]) and then a non-empty batch is
    /// refused with [`EntryError::Io`] (`"punch"`, [`io::ErrorKind::Unsupported`]) before any
    /// effect: the evictor aborts the cells back to `present` and evicts whole entries instead.
    fn punch(&self, runs: &[CellRun]) -> Result<PunchReport, EntryError> {
        if self.punch {
            #[cfg(test)]
            super::cost::count(|c| c.syncs += 1);
            return self.journal.punch(self, runs);
        }
        for cell in runs.iter().flat_map(|r| r.cells()) {
            if CellByte(self.slot(cell)?.load(SEQ)).state() != Some(CellState::Evicting) {
                return Err(EntryError::NotEvicting {
                    pack: self.pack.clone(),
                    cell,
                });
            }
        }
        if runs.iter().all(|r| r.count == 0) {
            return Ok(PunchReport::default());
        }
        Err(EntryError::Io {
            pack: self.pack.clone(),
            op: "punch",
            source: io::Error::new(
                io::ErrorKind::Unsupported,
                "the volume does not punch inside a file: evict whole entries",
            ),
        })
    }

    fn settle(&self, cell: u32, how: Settle) -> bool {
        let won = self.cas(cell, how.transition());
        if won {
            self.journal.settled(cell, how);
        }
        won
    }

    fn group_readers(&self, group: u32) -> u64 {
        let in_process = self
            .readers
            .get(group as usize)
            .map_or(0, |c| u64::from(c.load(SEQ)));
        lock(&self.attached)
            .values()
            .filter_map(|(region, counters)| counters.load(region.counter_offset(group)?))
            .fold(in_process, |sum, n| sum + u64::from(n))
    }

    fn counts(&self) -> CellCounts {
        // Indexed by the 3 state bits; 6 and 7 are no state and stay 0.
        let mut by_state = [0u32; 8];
        self.cells
            .iter()
            .for_each(|cell| by_state[usize::from(cell.load(SEQ) & STATE_MASK)] += 1);
        let n = |s: CellState| by_state[usize::from(s.bits())];
        CellCounts {
            absent: n(CellState::Absent),
            claimed: n(CellState::Claimed),
            present: n(CellState::Present),
            recheck: n(CellState::Recheck),
            evicting: n(CellState::Evicting),
            bad: n(CellState::Bad),
        }
    }

    fn last_use(&self) -> u64 {
        self.charged.last_use()
    }

    /// One `fetch_max` on the stamp of the entry's charge, as the touch of any item of the
    /// manager's list, then the group's epoch from it.
    fn touch(&self, now_ms: u64, group: u32) {
        self.charged.touch(now_ms);
        let last = self.charged.last_use();
        if let Some(epoch) = self.cells.epoch(group) {
            epoch.store(epoch_of(last), SEQ);
        }
    }

    fn touch_epoch(&self, group: u32) -> Option<u32> {
        self.cells.epoch(group).map(|e| e.load(SEQ))
    }

    /// Reads under the reader protocol of 5.1, so the evictor cannot punch the cell mid-read: the
    /// group's counter is raised, then the cell's state is loaded (`SeqCst` both); only a
    /// `recheck` or `present` cell is read; the counter is lowered after the read.
    fn read_cell(&self, cell: u32) -> Result<Vec<u8>, EntryError> {
        self.under_protocol(cell, |data, offset, len| {
            let mut bytes = vec![0u8; len];
            data.read_exact_at(&mut bytes, offset).map(|()| bytes)
        })
    }

    /// [`Entry::read_cell`] into `buf`, under the same protocol, with no allocation.
    fn read_cell_into(&self, cell: u32, buf: &mut [u8]) -> Result<usize, EntryError> {
        self.under_protocol(cell, |data, offset, len| match buf.get_mut(..len) {
            Some(into) => data.read_exact_at(into, offset).map(|()| len),
            None => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("the buffer is shorter than the cell's {len} bytes"),
            )),
        })
    }

    /// On Linux the read-only descriptor of the data file and the sealed state memfd, for
    /// `open-pack`.
    #[cfg(target_os = "linux")]
    fn fds(&self) -> Option<EntryFds<'_>> {
        Some(EntryFds {
            data: self.data_ro.as_fd(),
            state: self.cells.fd(),
        })
    }

    /// `None`: on macOS an in-process entry passes no descriptor.
    #[cfg(not(target_os = "linux"))]
    fn fds(&self) -> Option<EntryFds<'_>> {
        None
    }

    /// A hold marks the entry's charge in use exactly, until no holder holds it.
    fn hold(&self, holder: HolderId) {
        let mut holders = lock(&self.holders);
        *holders.entry(holder).or_default() += 1;
        self.mark_held(&holders);
    }

    fn release(&self, holder: HolderId) -> bool {
        let mut holders = lock(&self.holders);
        let Some(count) = holders.get_mut(&holder) else {
            return false;
        };
        *count -= 1;
        if *count == 0 {
            holders.remove(&holder);
        }
        self.mark_held(&holders);
        true
    }

    fn holders(&self) -> u32 {
        let holders = lock(&self.holders);
        // One map entry per distinct holder; holder ids are per mount session and Prepare.
        holders.len() as u32 + self.groups.holders_besides(|h| holders.contains_key(h))
    }

    fn group_held(&self, group: u32) -> bool {
        self.groups.is_held(group)
    }

    /// The journal's commit ([`EntryJournal::commit_batch`]): one `F_FULLFSYNC` (macOS) or
    /// `fdatasync` (Linux) of the data file for the cells published since the last commit, the
    /// `durable` bit on each still `present`, one `ADD` record per run and one journal sync.
    fn commit_batch(&self) -> Result<CommitReport, EntryError> {
        #[cfg(test)]
        super::cost::count(|c| c.syncs += 1);
        self.journal.commit_batch(self)
    }
}
