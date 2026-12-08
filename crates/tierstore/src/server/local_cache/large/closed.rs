//! The entries of `packs-v2/` on disk that no process has open, and the evictor's count of them.
//!
//! An entry the store let go of (past [`KEEP_OPEN`](super::stack::KEEP_OPEN), or at a hand-over)
//! keeps its files, so that its next open replays its journal and serves its cells again; an entry
//! an earlier process had open is in the same state once that process is gone. No entry of the
//! store counts such an entry, so the evictor's target alone never reaches it. Unless it is
//! counted, `packs-v2/` grows past its budget with every let-go and every update, until the file
//! system is down to its free floor and stays there, and every fill of the local cache beside it
//! is refused for the floor.
//!
//! The evictor counts them ([`Closed`]) against its target at every pass (`Evicting::evict_for`):
//! what the last look at the directory found of them, plus what the entries the store let go of
//! since held. A look ([`sweep`], [`sweep_out`]) lists every data file under `packs-v2/`, takes as
//! closed the ones whose lock it can take, removes the oldest of them as far as it is asked to,
//! and counts the rest. It is made when the evictor takes its lock, when the file system is short
//! of its floor, and when the count is past the room the target leaves them: an entry counted as
//! closed and opened again since is counted twice until then, which makes the look come sooner and
//! costs no room, since a look counts what it finds.

use std::collections::HashMap;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use tierstore_fetch_api::entry::EntryInfo;
use tierstore_fetch_api::ids::PackId;
use tierstore_journal::FileKind;

/// The evictor's count of the entries on disk that no process has open.
#[derive(Debug, Default)]
pub(super) struct Closed {
    /// The bytes they take of the disk, as counted.
    bytes: u64,
    /// The entries the store had open at the last count, with the bytes of each: an entry among
    /// them that the store no longer has open was let go of since, and its bytes are closed.
    open: HashMap<PackId, u64>,
}

impl Closed {
    /// The bytes the closed entries take, as counted.
    pub(super) fn bytes(&self) -> u64 {
        self.bytes
    }

    /// Counts as closed the bytes of the entries the store had open at the last count and has no
    /// longer (`entries` are the store's open entries now), and remembers these.
    pub(super) fn note(&mut self, entries: &[EntryInfo]) {
        let open = open_bytes(entries);
        let let_go: u64 = (self.open.iter())
            .filter(|(pack, _)| !open.contains_key(*pack))
            .map(|(_, bytes)| *bytes)
            .sum();
        self.bytes = self.bytes.saturating_add(let_go);
        self.open = open;
    }

    /// Takes what a look at the directory found (`swept`) as the count, with `entries` the store's
    /// open entries now.
    pub(super) fn counted(&mut self, swept: &Swept, entries: &[EntryInfo]) {
        self.bytes = swept.left;
        self.seen(entries);
    }

    /// Remembers `entries` as the store's open entries now, without counting any as closed: those
    /// the evictor removed are gone.
    pub(super) fn seen(&mut self, entries: &[EntryInfo]) {
        self.open = open_bytes(entries);
    }
}

/// The bytes each of `entries` takes: its cells in use, each a whole cell.
fn open_bytes(entries: &[EntryInfo]) -> HashMap<PackId, u64> {
    let cell = tierstore_evict::CELL_BYTES;
    (entries.iter())
        .map(|info| (info.pack.clone(), info.counts.used().saturating_mul(cell)))
        .collect()
}

/// What a look at the directory did: the entries no process had open that it removed and the
/// bytes of disk they took, and the bytes of disk those it left take.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Swept {
    pub(super) removed: usize,
    pub(super) freed: u64,
    pub(super) left: u64,
}

/// An entry on disk that no process had open when the look was made: its data file, when it was
/// last written, and the bytes it takes.
struct Orphan {
    data: PathBuf,
    modified: u64,
    bytes: u64,
}

/// Removes the oldest of the entries under `packs` that no process has open until those left
/// take at most `room` bytes of the disk.
pub(super) fn sweep(packs: &Path, room: u64) -> Swept {
    let orphans = orphans_of(packs);
    let held: u64 = orphans.iter().map(|orphan| orphan.bytes).sum();
    remove_oldest(orphans, held.saturating_sub(room))
}

/// Removes the oldest of the entries under `packs` that no process has open until they took
/// `need` bytes of the disk, or none is left.
pub(super) fn sweep_out(packs: &Path, need: u64) -> Swept {
    remove_oldest(orphans_of(packs), need)
}

/// The entries under `packs` that no process has open, oldest first.
fn orphans_of(packs: &Path) -> Vec<Orphan> {
    let mut orphans = Vec::new();
    find_orphans(packs, &mut orphans);
    orphans.sort_by_key(|orphan| orphan.modified);
    orphans
}

/// Removes the entries of `orphans`, in order, until they took `excess` bytes of the disk; counts
/// the bytes of those it leaves. An entry that a process opened since the look is not removed and
/// not counted: it is that process's.
fn remove_oldest(orphans: Vec<Orphan>, excess: u64) -> Swept {
    let mut swept = Swept::default();
    for orphan in orphans {
        if swept.freed >= excess {
            swept.left = swept.left.saturating_add(orphan.bytes);
            continue;
        }
        // Locked again for its removal: an entry that a process opened since the look is kept.
        let Some(_lock) = unlocked(&orphan.data) else {
            continue;
        };
        swept.freed = swept.freed.saturating_add(orphan.bytes);
        let stem = orphan.data.with_extension("");
        for kind in FileKind::ALL {
            let mut name = stem.clone().into_os_string();
            name.push(kind.suffix());
            let _ = std::fs::remove_file(name);
        }
        swept.removed += 1;
    }
    swept
}

/// The data files (`.pack`) under `dir`, to two levels of directories, that no open file holds
/// the lock of.
fn find_orphans(dir: &Path, out: &mut Vec<Orphan>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            find_orphans(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "pack") {
            out.extend(orphan(path));
        }
    }
}

/// The data file `data`, opened and locked, if no other open file holds its lock now.
fn unlocked(data: &Path) -> Option<std::fs::File> {
    let file = std::fs::File::open(data).ok()?;
    file.try_lock().ok()?;
    Some(file)
}

/// The entry of the data file `data`, if no process has it open now (the lock taken to look is
/// let go at once).
fn orphan(data: PathBuf) -> Option<Orphan> {
    let meta = unlocked(&data)?.metadata().ok()?;
    let modified = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some(Orphan {
        data,
        modified: u64::try_from(modified.as_nanos()).unwrap_or(u64::MAX),
        bytes: meta.blocks().saturating_mul(512),
    })
}
