//! What a cache that waited for the lock of its directory reads again when it takes the write
//! role: only the directories of objects that changed since its read-only open read them.
//!
//! The take of the write role (`Inner::promote`, at a tick that finds the lock free or with a lock
//! handed over) that does not load the saved index (`saved_index`: the holder wrote none, or a fill
//! ran since it did) must index every whole object of `obj/` and delete what is not whole. A read-only
//! open has already read every directory `obj/<aa>/<bb>`, without deleting. So it notes, for each
//! directory, the device, the inode and the time of last change it had when it read it
//! ([`Snapshot`]), and the take reads again only the directories whose stamp is no longer the
//! one noted; it takes the objects of the others from the index the open made (`Index::listed`).
//! On a cache of millions of objects, which the holder changed in a few directories since the
//! open, that is the difference between reading every sidecar again and reading a few.
//!
//! It holds because of how the holder writes the directory: it changes a name in a directory for
//! every change of an object in it. A publish renames the sidecar in and links the data file, a
//! removal (a delete, an eviction, a scrub) unlinks them, and the rename of an old fill entry
//! renames them; a system moves the time of last change of a directory at each. The one change in
//! place is the time of a data file, the record of its recency: it moves no name, so the order of
//! use of an object in a directory that did not change is the one the open read, and the uses the
//! holder recorded after the open are not seen, which makes the eviction's order less exact and
//! changes nothing else.
//!
//! The open notes a directory only if every file in it was part of a whole object (a file that is
//! not is the middle of a publish, or what a process that ended in one left: the take reads the
//! directory again and deletes it), none of its objects has a key of the previous release's fills
//! (the take renames those), and its time of last change was at least [`SETTLED_MS`] before the
//! cache's clock when the open began to read it. A system stamps a change with a clock that may
//! be behind the machine's by as much as its granularity (a second on some), so without the
//! margin a change made just after the open read a directory could carry the very time the open
//! noted. A directory the open did not note, one that is new, and one whose stamp is not the one
//! noted are read again with deletes, as the take read every directory before; the objects of a
//! directory that is gone leave the index.
//!
//! The snapshot is used once, by the first take after a read-only open, and only if the cache has
//! not held the directory since the open: a cache that held it and lost it reads every directory
//! at its next take, as does one whose take failed.

use std::collections::{HashMap, HashSet};
use std::io;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use super::index::Index;
use super::layout::{self, Whole};
use super::metrics::{Counters, add};
use super::saved_index::{self, DirStamp, Written};
use super::{CacheConfig, Inner, extents, locked, pins};
use crate::Clock;

/// How long before the clock read, when the open began to list the directories, the last change
/// of one must have been for the open to note it: more than the granularity of any system's times.
pub(super) const SETTLED_MS: u64 = 5_000;

/// What identifies the state of a directory: the device, the inode and the time of last change
/// (seconds and nanoseconds).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Stamp {
    dev: u64,
    inode: u64,
    mtime: (i64, i64),
}

impl Stamp {
    /// The stamp of the directory whose metadata is `meta`; none if it is not a directory.
    pub(super) fn of(meta: &std::fs::Metadata) -> Option<Self> {
        meta.is_dir().then(|| Self {
            dev: meta.dev(),
            inode: meta.ino(),
            mtime: (meta.mtime(), meta.mtime_nsec()),
        })
    }

    /// Whether the last change was at least [`SETTLED_MS`] before `now`, in milliseconds.
    fn settled_at(&self, now: u64) -> bool {
        let (seconds, nanos) = self.mtime;
        let changed = i128::from(seconds) * 1000 + i128::from(nanos) / 1_000_000;
        changed + i128::from(SETTLED_MS) <= i128::from(now)
    }
}

/// The directories of objects a read-only open read whole, by their four digits, each with the
/// stamp it had when the open read it.
#[derive(Default)]
pub(super) struct Snapshot {
    noted: HashMap<[u8; 4], Stamp>,
}

impl Snapshot {
    /// Notes the directory of `digits`, which the open read whole and which had `stamp` when it was
    /// listed, after the clock read `now`: only if it had not changed for [`SETTLED_MS`] by then.
    pub(super) fn note(&mut self, digits: [u8; 4], stamp: Stamp, now: u64) {
        if stamp.settled_at(now) {
            let _ = self.noted.insert(digits, stamp);
        }
    }

    /// The number of directories noted.
    pub(super) fn len(&self) -> usize {
        self.noted.len()
    }

    /// Whether the directory `leaf` is the one the open read: noted, and with the same stamp now.
    fn unchanged(&self, leaf: &layout::Leaf) -> bool {
        let noted = leaf.digits.and_then(|digits| self.noted.get(&digits));
        noted == Some(&leaf.stamp)
    }
}

/// What the open of a cache read: the index, what a read-only open saw of each directory for its
/// first take (none for one that loaded the saved index, or holds the directory), whether the
/// index was loaded from the saved index, and the write of the saved index it stands at.
pub(super) struct Opened {
    pub index: Index,
    pub snapshot: Option<Snapshot>,
    pub loaded: bool,
    pub written: Written,
}

/// The read of the directory at the open of a cache. A cache that may write to it (it holds the
/// lock, or takes none) empties `.stage/` and loads the saved index if it holds what the directory
/// does (`saved_index`), else reads `obj/` and `extents-v1/` with deletes, as a take does. One that
/// waits for the lock loads the saved index without its entries by extents, or, if there is none
/// that reads, reads `obj/` read-only and notes what it saw of each directory for its first take
/// ([`Snapshot`]). It says on stderr which it did and how long it took.
///
/// # Errors
/// What the system said about emptying `.stage/` or making `obj/`.
pub(super) fn open_index(
    config: &CacheConfig,
    counters: &Counters,
    clock: &dyn Clock,
    writable: bool,
) -> io::Result<Opened> {
    let root = &config.path;
    let started = clock.now();
    if writable {
        // Looked at before `.stage/` is emptied, which changes it.
        let mut parts = Parts::new(clock, started);
        let stage = saved_index::stage_stamp(root);
        let loaded = saved_index::load_held(root, stage);
        parts.done("the saved index");
        saved_index::remove_leftovers(root, false);
        let removed = layout::clear_stage(root)?;
        layout::make_dirs(root, &layout::objects_dir(root))?;
        add(&counters.discarded_at_start, removed);
        parts.done(".stage/");
        let (index, loaded) = match loaded {
            Ok(entries) => {
                let mut index = saved_index::index_of(entries, true);
                pins::restore(config, &mut index, &HashMap::new());
                parts.done("the index and its pins");
                (index, Ok(()))
            }
            Err(why) => {
                let scanned = layout::scan(root, &config.content_addressed)?;
                add(&counters.discarded_at_start, scanned.discarded);
                parts.done("obj/");
                let found: Vec<Whole> = scanned.found.into_iter().map(Into::into).collect();
                let partials = extents::scan(config, counters, &found, true);
                parts.done("extents-v1/");
                let mut index = extents::build_index(root, found, partials, &|_| false);
                pins::restore(config, &mut index, &scanned.renamed);
                parts.done("the index and its pins");
                (index, Err(why))
            }
        };
        let ms = clock.now().saturating_sub(started);
        say_opened(root, &index, &loaded, ms, &parts.said());
        let written = written_after(&index, loaded.is_ok().then_some(stage), clock.now());
        return Ok(Opened {
            index,
            snapshot: None,
            loaded: loaded.is_ok(),
            written,
        });
    }
    if let saved_index::Loaded::Read(file) = saved_index::read(root) {
        let index = saved_index::index_of(file.entries, false);
        tracing::info!(
            "tierstore: local cache at {}: loaded the saved index read-only: {} objects in {} ms",
            root.display(),
            index.len(),
            clock.now().saturating_sub(started),
        );
        return Ok(Opened {
            index,
            snapshot: None,
            loaded: true,
            written: Written::default(),
        });
    }
    let (scanned, snapshot) = layout::read_only_noting(root, &|| clock.now());
    tracing::info!(
        "tierstore: local cache at {}: read read-only: {} objects in {} directories in {} ms, {} \
         of them noted for the take of the write role",
        root.display(),
        scanned.found.len(),
        scanned.dirs,
        clock.now().saturating_sub(started),
        snapshot.len()
    );
    let found: Vec<Whole> = scanned.found.into_iter().map(Into::into).collect();
    Ok(Opened {
        index: extents::build_index(root, found, Vec::new(), &|_| false),
        snapshot: Some(snapshot),
        loaded: false,
        written: Written::default(),
    })
}

/// The write of the saved index a cache that just read its directory stands at: one that loaded
/// the file, written with the stamp `loaded` of `.stage/`, holds what the file holds, and writes
/// it again once the index or `.stage/` changes; one that read the directory (`None`) writes it at
/// its first tick.
pub(super) fn written_after(index: &Index, loaded: Option<Option<DirStamp>>, now: u64) -> Written {
    match loaded {
        Some(stage) => Written {
            at: Some(now),
            stamp: index.stamp(),
            stage,
            handed: false,
        },
        None => Written::default(),
    }
}

/// Says on stderr how a cache that holds its directory read it: the saved index loaded, or the
/// directory read, and why the saved index was not loaded.
pub(super) fn say_opened(
    root: &Path,
    index: &Index,
    loaded: &Result<(), String>,
    ms: u64,
    parts: &str,
) {
    let (objects, extents) = (index.len(), index.partials.len());
    match loaded {
        Ok(()) => tracing::info!(
            "tierstore: local cache at {}: loaded the saved index: {objects} objects and \
             {extents} entries by extents in {ms} ms ({parts}); their files are checked at their \
             first use and behind the serving",
            root.display(),
        ),
        Err(why) => tracing::info!(
            "tierstore: local cache at {}: read the directory: {objects} objects and {extents} \
             entries by extents in {ms} ms ({parts}); the saved index was not loaded: {why}",
            root.display(),
        ),
    }
}

/// The parts of the open of a cache that holds its directory, each with the milliseconds it took
/// on the clock of the open: what its line on stderr says of where the open's time went.
struct Parts<'a> {
    clock: &'a dyn Clock,
    /// When the part before ended.
    last: u64,
    took: Vec<(&'static str, u64)>,
}

impl<'a> Parts<'a> {
    /// The parts of an open that began at `started` on `clock`.
    fn new(clock: &'a dyn Clock, started: u64) -> Self {
        Self {
            clock,
            last: started,
            took: Vec::new(),
        }
    }

    /// Notes that `part` ended now.
    fn done(&mut self, part: &'static str) {
        let now = self.clock.now();
        self.took.push((part, now.saturating_sub(self.last)));
        self.last = now;
    }

    /// The parts as the line says them: `<part> <n> ms`, in order, comma separated.
    fn said(&self) -> String {
        let each: Vec<String> = (self.took.iter())
            .map(|(part, ms)| format!("{part} {ms} ms"))
            .collect();
        each.join(", ")
    }
}

/// What the take of the write role found in `obj/`, before the notes of deleted names are
/// applied: the objects to index, and what it took to find them.
pub(super) struct Listing {
    /// The whole objects.
    pub listed: Vec<Whole>,
    /// The files that were not part of a whole object and were deleted.
    pub discarded: u64,
    /// The old fill entries given the name of their digest (see `layout::Scanned::renamed`).
    pub renamed: HashMap<String, String>,
    /// The directories of objects there are.
    pub dirs: usize,
    /// The directories read again: those that changed since the open, or all of them.
    pub read_dirs: usize,
    /// The objects whose sidecars were read again; the others are the open's.
    pub read_objects: usize,
}

impl Listing {
    /// The listing of a scan that read every directory.
    pub(super) fn of(scanned: layout::Scanned) -> Self {
        let read_objects = scanned.found.len();
        Self {
            listed: scanned.found.into_iter().map(Whole::from).collect(),
            discarded: scanned.discarded,
            renamed: scanned.renamed,
            dirs: scanned.dirs,
            read_dirs: scanned.dirs,
            read_objects,
        }
    }
}

impl Inner {
    /// The objects of `obj/` for the take of the write role, read again from the directories that
    /// changed since the read-only open that made `snapshot` and taken from the index for the
    /// others. The cache is read-only while this runs, so the index holds what the open read of
    /// those directories, less the names a delete or put through the cache took out, which it
    /// noted for the take (`Inner::may_delete`) and the take removes the files of.
    ///
    /// # Errors
    /// What the system said about making `obj/`.
    pub(super) fn list_changed(&self, snapshot: &Snapshot) -> io::Result<Listing> {
        let root = &self.config.path;
        layout::make_dirs(root, &layout::objects_dir(root))?;
        let leaves = layout::leaves(root);
        let dirs = leaves.len();
        let (same, changed): (Vec<_>, Vec<_>) = leaves
            .into_iter()
            .partition(|leaf| snapshot.unchanged(leaf));
        let same: HashSet<[u8; 4]> = same.iter().filter_map(|leaf| leaf.digits).collect();
        let kept = locked(&self.index)
            .listed(|hex| layout::digits_of(hex).is_some_and(|digits| same.contains(&digits)));
        let names: HashSet<&str> = kept.iter().map(|listed| listed.hex.as_str()).collect();
        let changed: Vec<PathBuf> = changed.into_iter().map(|leaf| leaf.path).collect();
        let scanned =
            layout::scan_leaves((root, &self.config.content_addressed), &changed, &|hex| {
                names.contains(hex)
            });
        let mut listing = Listing::of(scanned);
        listing.dirs = dirs;
        listing.listed.extend(kept);
        Ok(listing)
    }
}

/// What the last take of the write role read, for a test.
#[cfg(test)]
impl super::LocalCache {
    pub(in crate::server) fn last_take(&self) -> Option<super::hold::Taken> {
        *locked(&self.inner.hold.taken)
    }
}

#[cfg(test)]
#[path = "rescan_tests.rs"]
mod tests;
