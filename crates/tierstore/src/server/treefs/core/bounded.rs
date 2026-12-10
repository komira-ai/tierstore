//! The maps and permits of the core that are bounded by construction: the directories above the fs
//! locations that lookups found ([`KnownDirs`]), the counts of the reads of each tree that the
//! log line of a read says ([`ReadCounts`]), and the reads of trees of manifests that run at once
//! ([`TreeReads`]). What each does at its bound, and the gauges and counters the core reports
//! (`local_cache/fs_bounds.rs`), are on each.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use tierstore_limits::Resource;

use crate::server::local_cache::fs_bounds::FsBounds;

use super::super::fills::Report;
use super::limits::Noted;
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

/// The most reads of trees of manifests that run at once ([`TreeReads`]). A read holds the
/// manifests it has fetched and the entries of its tree: about 1.5 MB for a tree of 10 000
/// entries, about 40 MB for one of 250 000, so 32 reads are about 48 MB for the first and 1.3 GB
/// for the second; each read has up to 16 helper threads, so at most 512. It is twice the
/// default of `fs.reattach_concurrency` (16), so a start that makes the attachments again never
/// waits for a permit, and above the few trees of manifests a node reads at once. A placed tree of
/// records (version 1), which the node's tree store flattens and the core copies, takes a permit
/// too, for both; a placed tree that is a list (version 2) takes none.
pub(super) const MOST_TREE_READS: usize = 32;

/// The directories above the fs locations, by inode number, that lookups found: a path is found
/// again from the locations there are (`Core::dir_path`), so the map is a cache. At
/// [`MOST_KNOWN_DIRS`] entries, the next directory that is new clears the map first and is kept as
/// its first entry; each clear is counted.
pub(super) struct KnownDirs {
    /// Shared with the resource manager, which reads its length at each export (`core/limits.rs`).
    pub(super) dirs: Arc<Mutex<HashMap<u64, String>>>,
    /// The most entries.
    pub(super) most: AtomicUsize,
    /// The times the map was cleared at its bound.
    cleared: AtomicU64,
}

impl Default for KnownDirs {
    fn default() -> Self {
        Self {
            dirs: Arc::default(),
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

/// The permits for the reads of trees of manifests: at most [`MOST_TREE_READS`] reads run at once.
/// A read that finds none waits for one to be given back, as long as it takes, and no read is
/// refused for want of a permit: the wait is part of the read's one bound (`TREE_READ`), so a
/// fill of a manifest after it has what is left of that time, and a manifest the cache holds is
/// read whatever the time.
pub(super) struct TreeReads {
    /// The reads that run; shared with the resource manager, which reads it at each export
    /// (`core/limits.rs`).
    pub(super) running: Arc<Mutex<usize>>,
    /// Told when a permit is given back.
    freed: Condvar,
    /// The most reads that run at once.
    pub(super) most: AtomicUsize,
    /// The reads waiting for a permit now.
    waiting: AtomicU64,
    /// The process's resource manager, once the core is given it, told of each read that waits.
    pub(super) limits: Noted,
}

impl Default for TreeReads {
    fn default() -> Self {
        Self {
            running: Arc::new(Mutex::new(0)),
            freed: Condvar::new(),
            most: AtomicUsize::new(MOST_TREE_READS),
            waiting: AtomicU64::new(0),
            limits: Noted::default(),
        }
    }
}

/// The permit of one read of a tree of manifests, given back when it is dropped.
pub(super) struct ReadPermit<'a> {
    reads: &'a TreeReads,
}

impl Drop for ReadPermit<'_> {
    fn drop(&mut self) {
        *locked(&self.reads.running) -= 1;
        self.reads.freed.notify_one();
    }
}

impl TreeReads {
    /// A permit for a read, waiting for one to be given back.
    pub(super) fn enter(&self) -> ReadPermit<'_> {
        let mut running = locked(&self.running);
        if *running >= self.most.load(Ordering::Acquire) {
            self.limits.waited(Resource::TreeReads);
        }
        while *running >= self.most.load(Ordering::Acquire) {
            let _ = self.waiting.fetch_add(1, Ordering::AcqRel);
            running = self
                .freed
                .wait(running)
                .unwrap_or_else(PoisonError::into_inner);
            let _ = self.waiting.fetch_sub(1, Ordering::AcqRel);
        }
        *running += 1;
        ReadPermit { reads: self }
    }

    /// The reads that run now.
    pub(super) fn running(&self) -> usize {
        *locked(&self.running)
    }

    /// The reads waiting for a permit now.
    pub(super) fn waiting(&self) -> u64 {
        self.waiting.load(Ordering::Acquire)
    }

    /// Makes `most` the bound.
    #[cfg(test)]
    pub(super) fn limit_to(&self, most: usize) {
        self.most.store(most, Ordering::Release);
    }
}

impl Core {
    /// Tells the node the sizes of the maps and the permits of this module, and how many times
    /// each bound was reached (`fs_bounds`).
    pub(in crate::server::treefs) fn report_bounds(&self) {
        self.fills.report(Report::Bounds(FsBounds {
            mount: self.settings.mount_id.clone(),
            process: u64::from(std::process::id()),
            gauges: [
                self.dirs.len() as u64,
                self.read_buffers.in_use() as u64,
                self.reads.done.len() as u64,
                self.tree_reads.running() as u64,
                self.tree_reads.waiting(),
            ],
            totals: [
                self.dirs.cleared(),
                self.read_buffers.waits(),
                self.reads.done.cleared(),
            ],
        }));
    }
}

#[cfg(test)]
#[path = "bounded_tests.rs"]
mod tests;
