//! The maps and permits of the core that are bounded by construction: the directories above the fs
//! locations that lookups found ([`KnownDirs`]) and the counts of the reads of each tree that the
//! log line of a read says ([`ReadCounts`]). What each does at its bound, and the gauges and
//! counters the core reports (`local_cache/fs_bounds.rs`), are on each.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::server::local_cache::fs_bounds::FsBounds;

use super::super::fills::Report;
use super::{Core, locked};

/// The most directories [`KnownDirs`] holds. A directory is a path of about 100 bytes and its
/// map entry about 10 more, so the map is about 7 MB at the bound. The directories above the fs
/// locations of the live placements are a few hundred (`trees.max_placements` is 1024, and a
/// location has a few directories above it, most shared), so the bound is far above what the
/// mount shows at once.
pub(super) const MOST_KNOWN_DIRS: usize = 65_536;

/// The most trees [`ReadCounts`] counts. An entry is 16 bytes of payload and about 40 of map, so the
/// map is about 3.5 MB at the bound; at 300 job starts a minute it is full in about 3.6 hours of
/// distinct trees, and a count lost to a clear only makes one log line say a re-read as a first
/// read.
pub(super) const MOST_READ_COUNTS: usize = 65_536;

/// The directories above the fs locations, by inode number, that lookups found: a path is found
/// again from the locations there are (`Core::dir_path`), so the map is a cache. At
/// [`MOST_KNOWN_DIRS`] entries, the next directory that is new clears the map first and is kept as
/// its first entry; each clear is counted.
pub(super) struct KnownDirs {
    dirs: Mutex<HashMap<u64, String>>,
    /// The most entries.
    most: AtomicUsize,
    /// The times the map was cleared at its bound.
    cleared: AtomicU64,
}

impl Default for KnownDirs {
    fn default() -> Self {
        Self {
            dirs: Mutex::default(),
            most: AtomicUsize::new(MOST_KNOWN_DIRS),
            cleared: AtomicU64::new(0),
        }
    }
}

impl KnownDirs {
    /// The path of the directory `ino`, if the map has it.
    pub(super) fn get(&self, ino: u64) -> Option<String> {
        locked(&self.dirs).get(&ino).cloned()
    }

    /// Makes `path` the path of the directory `ino`.
    pub(super) fn note(&self, ino: u64, path: String) {
        let mut dirs = locked(&self.dirs);
        self.make_room(&mut dirs, ino);
        let _ = dirs.insert(ino, path);
    }

    /// Makes `path` the path of the directory `ino`, unless the map has one for it.
    pub(super) fn note_if_new(&self, ino: u64, path: &str) {
        let mut dirs = locked(&self.dirs);
        if !dirs.contains_key(&ino) {
            self.make_room(&mut dirs, ino);
            let _ = dirs.insert(ino, path.to_owned());
        }
    }

    /// Clears the map if the directory `ino` is new and the map is at its bound.
    fn make_room(&self, dirs: &mut HashMap<u64, String>, ino: u64) {
        if dirs.len() >= self.most.load(Ordering::Acquire) && !dirs.contains_key(&ino) {
            dirs.clear();
            let _ = self.cleared.fetch_add(1, Ordering::AcqRel);
        }
    }

    /// The directories held.
    pub(super) fn len(&self) -> usize {
        locked(&self.dirs).len()
    }

    /// The times the map was cleared at its bound.
    pub(super) fn cleared(&self) -> u64 {
        self.cleared.load(Ordering::Acquire)
    }

    /// Makes `most` the bound.
    #[cfg(test)]
    pub(super) fn limit_to(&self, most: usize) {
        self.most.store(most, Ordering::Release);
    }
}

/// How many times each tree number was read in this process, for the line a read says. At
/// [`MOST_READ_COUNTS`] entries, the next tree that is new clears the map first; each clear is
/// counted. A tree whose count was cleared is said to be read for the first time.
pub(super) struct ReadCounts {
    done: Mutex<HashMap<u64, u64>>,
    /// The most entries.
    most: AtomicUsize,
    /// The times the map was cleared at its bound.
    cleared: AtomicU64,
}

impl Default for ReadCounts {
    fn default() -> Self {
        Self {
            done: Mutex::default(),
            most: AtomicUsize::new(MOST_READ_COUNTS),
            cleared: AtomicU64::new(0),
        }
    }
}

impl ReadCounts {
    /// Counts a read of the tree `number`; how many there have been of it.
    pub(super) fn add(&self, number: u64) -> u64 {
        let mut done = locked(&self.done);
        if done.len() >= self.most.load(Ordering::Acquire) && !done.contains_key(&number) {
            done.clear();
            let _ = self.cleared.fetch_add(1, Ordering::AcqRel);
        }
        let times = done.entry(number).or_insert(0);
        *times += 1;
        *times
    }

    /// The reads counted of the tree `number`.
    #[cfg(test)]
    pub(super) fn get(&self, number: u64) -> u64 {
        locked(&self.done).get(&number).copied().unwrap_or(0)
    }

    /// The trees counted.
    pub(super) fn len(&self) -> usize {
        locked(&self.done).len()
    }

    /// The times the map was cleared at its bound.
    pub(super) fn cleared(&self) -> u64 {
        self.cleared.load(Ordering::Acquire)
    }

    /// Makes `most` the bound.
    #[cfg(test)]
    pub(super) fn limit_to(&self, most: usize) {
        self.most.store(most, Ordering::Release);
    }
}

impl Core {
    /// Tells the node the sizes of the maps of this module, and how many times
    /// each bound was reached (`fs_bounds`).
    pub(in crate::server::treefs) fn report_bounds(&self) {
        self.fills.report(Report::Bounds(FsBounds {
            mount: self.settings.mount_id.clone(),
            process: u64::from(std::process::id()),
            gauges: [self.dirs.len() as u64, self.reads.done.len() as u64],
            totals: [self.dirs.cleared(), self.reads.done.cleared()],
        }));
    }
}

#[cfg(test)]
#[path = "bounded_tests.rs"]
mod tests;
