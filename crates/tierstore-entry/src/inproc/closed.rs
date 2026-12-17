//! The closed entries of an [`InProcStore`](super::InProcStore): the entries a let-go or a drop
//! took out of the map of open entries, and those another process left on the volume
//! ([`InProcStore::count_left`](super::InProcStore::count_left), which looks at them again at each
//! count). Their files stay until the
//! evictor removes them, so they take the volume's space as an open entry does; the store counts
//! them, by the blocks of their files, until a pack is opened again or its entry removed.
//!
//! Each is known by its stem, the path of its files without their suffix
//! (`packs-v2/aa/bb/<hash>`), in the order the evictor removes them: the entries an earlier process
//! left first, least recently written first, then those this store closed, in the order it closed
//! them (a let-go at the budget of descriptors or memory closes the least recently used first).
//!
//! Each is charged on the store's resource manager the bytes it is counted with, the cache's bytes
//! of a fixed lease the record owns (`tierstore-limits`): from when it is counted until it is
//! forgotten (its pack opened again, which charges the open entry instead, or the entry removed).

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io;
use std::ops::Bound;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use tierstore_fetch_api::ids::PackId;
use tierstore_journal::FileKind;
use tierstore_journal::format::Snapshot;
use tierstore_limits::{Charge, Lease, Manager, Resource};

use super::charge::On;
use super::holes::REMOVAL_ORDER;
use crate::layout::unlink;

/// Where a closed entry stands in the evictor's order: its kind ([`LEFT`] before [`CLOSED`]),
/// then, for an entry left, when its data file was last written (nanoseconds since the epoch), and
/// for one this store closed, its number in the order of the closes.
type Rank = (u8, u64);

/// The kind of an entry an earlier process left.
const LEFT: u8 = 0;

/// The kind of an entry this store closed.
const CLOSED: u8 = 1;

/// A closed entry's place in the order: its rank and its stem.
pub(super) type Place = (Rank, PathBuf);

/// The closed entries of a store, with the bytes of their files and the charge of each.
#[derive(Debug)]
pub(super) struct Closed {
    /// Each entry's rank, by its stem.
    stems: BTreeMap<PathBuf, Rank>,
    /// The bytes of each entry's files, in the evictor's order.
    order: BTreeMap<Place, u64>,
    /// The number the next entry this store closes takes.
    next: u64,
    /// The bytes of every entry counted.
    bytes: u64,
    /// The charge of each entry's bytes, by its stem.
    leases: BTreeMap<PathBuf, Lease>,
    /// The pack of each entry whose snapshot was read ([`pack_of`]), by its stem: read once for as
    /// long as the entry is counted (a stem is the hash of its pack's key and root, so it names
    /// that one pack whatever is written to it).
    packs: BTreeMap<PathBuf, PackId>,
    /// What the charges are made on.
    manager: On,
}

impl Closed {
    /// No closed entry, each one counted from now on charged on `manager`.
    pub(super) fn new(manager: Manager) -> Self {
        Self {
            stems: BTreeMap::new(),
            order: BTreeMap::new(),
            next: 0,
            bytes: 0,
            leases: BTreeMap::new(),
            packs: BTreeMap::new(),
            manager: On(manager),
        }
    }

    /// Charges the entries counted from now on on `manager` (those counted before stay charged on
    /// the manager they were).
    pub(super) fn charge_on(&mut self, manager: Manager) {
        self.manager = On(manager);
    }

    /// The bytes of every entry counted.
    pub(super) fn bytes(&self) -> u64 {
        self.bytes
    }

    /// The stems of the entries counted that an earlier process left.
    pub(super) fn left_stems(&self) -> impl Iterator<Item = &PathBuf> {
        self.of_kind(LEFT)
    }

    /// The stems of the entries counted that this store closed.
    pub(super) fn closed_stems(&self) -> impl Iterator<Item = &PathBuf> {
        self.of_kind(CLOSED)
    }

    /// The stems of the entries counted of `kind`.
    fn of_kind(&self, kind: u8) -> impl Iterator<Item = &PathBuf> {
        self.stems
            .iter()
            .filter(move |(_, rank)| rank.0 == kind)
            .map(|(stem, _)| stem)
    }

    /// Counts the entry of `stem`, whose files take `bytes`, as this store's newest close.
    pub(super) fn close(&mut self, stem: PathBuf, bytes: u64) {
        let rank = (CLOSED, self.next);
        self.next += 1;
        self.insert(stem, rank, bytes);
    }

    /// Counts the entry of `stem`, which an earlier process left, last written at `written`.
    pub(super) fn left(&mut self, stem: PathBuf, written: u64, bytes: u64) {
        self.insert(stem, (LEFT, written), bytes);
    }

    /// Counts the entry of `stem` at `rank`, once, and charges its bytes: a count of it before
    /// is taken back first, its charge released (the pack read of it is kept).
    fn insert(&mut self, stem: PathBuf, rank: Rank, bytes: u64) {
        self.uncount(&stem);
        self.order.insert((rank, stem.clone()), bytes);
        let lease = self.manager.0.fixed(Charge::of(Resource::CacheDisk, bytes));
        self.leases.insert(stem.clone(), lease);
        self.stems.insert(stem, rank);
        self.bytes = self.bytes.saturating_add(bytes);
    }

    /// Stops counting the entry of `stem`, and releases its charge, if it is counted: it was
    /// opened again or removed. Its pack is forgotten too.
    pub(super) fn forget(&mut self, stem: &Path) {
        self.uncount(stem);
        self.packs.remove(stem);
    }

    /// Whether the entry of `stem` is counted.
    pub(super) fn counts(&self, stem: &Path) -> bool {
        self.stems.contains_key(stem)
    }

    /// The bytes the entry of `stem` is counted with, 0 when it is not counted.
    pub(super) fn bytes_of(&self, stem: &Path) -> u64 {
        self.stems
            .get(stem)
            .and_then(|rank| self.order.get(&(*rank, stem.to_owned())))
            .copied()
            .unwrap_or(0)
    }

    /// The pack of the entry of `stem`, if it is counted and its snapshot was read.
    pub(super) fn pack(&self, stem: &Path) -> Option<&PackId> {
        self.packs.get(stem)
    }

    /// Records `pack`, read from the snapshot of the entry of `stem`, which is counted.
    pub(super) fn remember(&mut self, stem: &Path, pack: PackId) {
        self.packs.insert(stem.to_owned(), pack);
    }

    /// Stops counting the entry of `stem`, and releases its charge, if it is counted.
    fn uncount(&mut self, stem: &Path) {
        if let Some(rank) = self.stems.remove(stem) {
            let bytes = self.order.remove(&(rank, stem.to_owned())).unwrap_or(0);
            self.leases.remove(stem);
            self.bytes = self.bytes.saturating_sub(bytes);
        }
    }

    /// The first entry in the order after `cursor` (the first of all with none), and its bytes.
    pub(super) fn after(&self, cursor: Option<&Place>) -> Option<(Place, u64)> {
        let from = cursor.map_or(Bound::Unbounded, Bound::Excluded);
        self.order
            .range((from, Bound::Unbounded))
            .next()
            .map(|(place, bytes)| (place.clone(), *bytes))
    }
}

/// The stem of the entry whose data file is `data`.
pub(super) fn stem_of(data: &Path) -> PathBuf {
    data.with_extension("")
}

/// The path of the file of `kind` of the entry `stem`.
fn file_of(stem: &Path, kind: FileKind) -> PathBuf {
    let mut name = stem.as_os_str().to_owned();
    name.push(kind.suffix());
    PathBuf::from(name)
}

/// The bytes the files of the entry `stem` take on the volume: their blocks (a sparse data file
/// takes the cells written into it, not its length); a file that is not there takes none.
pub(super) fn files_bytes(stem: &Path) -> u64 {
    FileKind::ALL
        .iter()
        .map(|kind| std::fs::metadata(file_of(stem, *kind)).map_or(0, |m| m.blocks() * 512))
        .sum()
}

/// The pack of the entry `stem`, as its snapshot names it: none when the snapshot is not there or
/// cannot be read as one (an open of such an entry starts it empty, its data file punched whole,
/// so nothing of it is kept by keeping its files).
pub(super) fn pack_of(stem: &Path) -> Option<PackId> {
    let bytes = std::fs::read(file_of(stem, FileKind::Snapshot)).ok()?;
    Snapshot::decode(&bytes).ok().map(|snapshot| snapshot.pack)
}

/// What an open of an entry's data file, to remove it or count it, found.
enum Data {
    /// The file, whose lock this open now holds: no other open file has it.
    Locked(File),
    /// The file is not there.
    Gone,
    /// Another open file holds its lock (the entry is open, in this process or another), or it
    /// cannot be opened.
    Kept,
}

/// Opens the data file `data` and takes its lock, as an open of the entry does.
fn lock_data(data: &Path) -> Data {
    match File::open(data) {
        Ok(file) if file.try_lock().is_ok() => Data::Locked(file),
        Ok(_) => Data::Kept,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Data::Gone,
        Err(_) => Data::Kept,
    }
}

/// Removes the files of the closed entry `stem`, its data file locked meanwhile so that no other
/// process opens it between the look and the unlinks: whether they are all gone. An entry whose
/// data file another open file holds (another process opened it since), or cannot be opened, is
/// kept, and so is one a file of which cannot be unlinked; one whose data file is gone already
/// has its other files removed.
pub(super) fn remove_files(stem: &Path) -> bool {
    let _lock = match lock_data(&file_of(stem, FileKind::Data)) {
        Data::Locked(file) => Some(file),
        Data::Gone => None,
        Data::Kept => return false,
    };
    REMOVAL_ORDER
        .iter()
        .all(|kind| unlink(&file_of(stem, *kind)).is_ok())
}

/// The entries in the `aa/bb/` directories of `packs` whose data file no open file holds the lock
/// of now, skipping the stems in `known`: the stem of each, when its data file was last written
/// (nanoseconds since the epoch), and the bytes its files take. A file whose name is not 64 hex
/// digits and `.pack` names no entry, and a directory that cannot be read is passed over.
pub(super) fn unlocked_in(packs: &Path, known: &BTreeSet<PathBuf>) -> Vec<(PathBuf, u64, u64)> {
    let mut found = Vec::new();
    walk(packs, 0, known, &mut found);
    found
}

/// [`unlocked_in`] from `dir`, `depth` directories below `packs`.
fn walk(dir: &Path, depth: u8, known: &BTreeSet<PathBuf>, out: &mut Vec<(PathBuf, u64, u64)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if depth < 2 {
            walk(&path, depth + 1, known, out);
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Some(hash) = name.strip_suffix(FileKind::Data.suffix()) else {
            continue;
        };
        let stem = stem_of(&path);
        let named = hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit());
        if named
            && !known.contains(&stem)
            && let Data::Locked(file) = lock_data(&path)
        {
            let written = file.metadata().map_or(0, |m| {
                let secs = u64::try_from(m.mtime()).unwrap_or(0);
                let nanos = u64::try_from(m.mtime_nsec()).unwrap_or(0);
                secs.saturating_mul(1_000_000_000).saturating_add(nanos)
            });
            out.push((stem.clone(), written, files_bytes(&stem)));
        }
    }
}
