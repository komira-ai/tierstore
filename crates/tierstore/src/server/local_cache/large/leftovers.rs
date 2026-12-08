//! The entries of `packs-v2/` that no process has open: those a let-go of this process closed,
//! and those an earlier process left (the instance an update took over from, once it let them go).
//! They are a cache nothing reads now, so they give way before anything is refused for space:
//! - a fill of the cache beside the read path that finds the file system short of its floor has
//!   them removed first, oldest first and for no more than it lacks, at once
//!   ([`Leftovers::room`], through [`LocalCache::share_leftovers`]);
//! - a tree the admission refuses for the device has the entries left counted
//!   ([`Leftovers::count`]): the admission counts the room of the entries the store counts closed
//!   as its own, and an entry left is counted only by a count;
//! - a process that is not the evictor (the instance an update starts, until the one it took
//!   over from stops and lets the evictor lock go) removes them, in each pass of its loop, for
//!   what the file system lacks of the free space kept ([`Leftovers::bytes`]).
//!
//! None of these needs the evictor lock: each entry is removed with its data file locked, so an
//! entry another process has open (the instance a hand-over is taken from still holds those it
//! uses) is kept. A count reads the whole of `packs-v2/`, so it runs at most once in
//! [`COUNT_EVERY_MS`]. The eviction of open entries, held or not, is the evictor's alone and is not
//! touched here.
//!
//! [`LocalCache::share_leftovers`]: crate::server::local_cache::LocalCache::share_leftovers

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use tierstore_entry::inproc::{ClosedEntries, InProcStore};
use tierstore_fetch_api::clock::Clock;

use super::stack::locked;
use crate::server::local_cache::Disk;

/// The time after a count of the entries left within which a removal does not count them again
/// ([`InProcStore::count_left`] reads the whole of `packs-v2/`, and locks each data file it has not
/// counted yet): the time between two passes of the evictor's loop.
pub(in crate::server) const COUNT_EVERY_MS: u64 = 1_000;

/// The entries of a store that no process has open, removed on demand (see the module).
pub(in crate::server) struct Leftovers {
    store: Arc<InProcStore>,
    /// The file system of the store, whose free space [`Leftovers::room`] makes.
    disk: Arc<dyn Disk>,
    root: PathBuf,
    clock: Arc<dyn Clock>,
    /// When the entries left were last counted, on `clock`; held for each removal and count.
    counted: Mutex<Option<u64>>,
}

impl Leftovers {
    /// The entries no process has open of `store`, in `root` on the file system `disk`, their
    /// counts timed on `clock`.
    pub(in crate::server) fn new(
        store: Arc<InProcStore>,
        disk: Arc<dyn Disk>,
        root: PathBuf,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            store,
            disk,
            root,
            clock,
            counted: Mutex::new(None),
        }
    }

    /// Removes entries no process has open until the file system of the store has `free` bytes
    /// free, or none is left: what it removed. It is a fill's, on the thread of the fill: while
    /// another removal or count runs it does nothing (the fill finds the room that one makes, or
    /// is refused), so the fills refused at once do not each wait and read the store. A file
    /// system whose space cannot be read lacks nothing.
    pub(in crate::server) fn room(&self, free: u64) -> ClosedEntries {
        let Ok(mut counted) = self.counted.try_lock() else {
            return ClosedEntries::default();
        };
        let lacking = self
            .disk
            .space(&self.root)
            .map_or(0, |space| free.saturating_sub(space.free));
        self.remove(&mut counted, lacking, "a fill")
    }

    /// Removes entries no process has open until they took `need` bytes, or none is left: what it
    /// removed. It waits for a removal or a count that runs.
    pub(in crate::server) fn bytes(&self, need: u64) -> ClosedEntries {
        let mut counted = locked(&self.counted);
        self.remove(&mut counted, need, "the free space kept")
    }

    /// Counts closed the entries an earlier process left that the store does not count yet, unless
    /// they were counted within [`COUNT_EVERY_MS`]: what it counted. It waits for a removal or a
    /// count that runs.
    pub(in crate::server) fn count(&self) -> ClosedEntries {
        let mut counted = locked(&self.counted);
        self.count_now(&mut counted)
    }

    /// The lock of the removals, held, as a fill running beside a removal finds it.
    #[cfg(test)]
    pub(in crate::server) fn busy(&self) -> MutexGuard<'_, Option<u64>> {
        locked(&self.counted)
    }

    /// [`count`](Self::count), with its lock (`counted`) held.
    fn count_now(&self, counted: &mut MutexGuard<'_, Option<u64>>) -> ClosedEntries {
        let now = self.clock.now_ms();
        if counted.is_some_and(|at| now.saturating_sub(at) < COUNT_EVERY_MS) {
            return ClosedEntries::default();
        }
        **counted = Some(now);
        self.store.count_left()
    }

    /// The removal of [`room`](Self::room) and [`bytes`](Self::bytes), with its lock (`counted`)
    /// held: the entries the store counts closed first, then, if they do not cover `need`, those
    /// left that it counts now ([`count`](Self::count)). `short` says what lacked the bytes, in the
    /// line that says what was removed.
    fn remove(
        &self,
        counted: &mut MutexGuard<'_, Option<u64>>,
        need: u64,
        short: &str,
    ) -> ClosedEntries {
        if need == 0 {
            return ClosedEntries::default();
        }
        let mut removed = self.store.remove_closed(need);
        if removed.bytes < need && self.count_now(counted).entries > 0 {
            let more = self.store.remove_closed(need - removed.bytes);
            removed.entries += more.entries;
            removed.bytes = removed.bytes.saturating_add(more.bytes);
        }
        if removed.entries > 0 {
            tracing::info!(
                "tierstore: new cache: removed {} entries no process had open ({} bytes): {short} \
                 lacked {need} bytes",
                removed.entries,
                removed.bytes
            );
        }
        removed
    }
}
