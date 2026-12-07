//! The bounds of the cache's index in memory: how many objects it holds, and how many names the
//! eviction pass and the scrub hold at once.
//!
//! The index keeps, for each object, an entry, a place in the order of use and a record of its
//! last use: about 430 bytes. The byte budget bounds the bytes of the objects and nothing else, so
//! objects of no bytes or a few cost the budget nothing. Three constants bound what is held:
//!
//! - [`MOST_CACHE_OBJECTS`], 16,777,216 objects and entries by extents together (an index of about
//!   6.7 GiB at 430 bytes each; no measurement of the object count of a build node's cache is
//!   kept in the repository, so this is the count at which the index alone would be a large part
//!   of a build node's memory). The eviction pass takes it as part of its need, as it does the
//!   bytes: above the high water mark of it (`high_water` percent) the pass evicts the least
//!   recently used objects until the count is at the low water mark of it (`low_water`
//!   percent). Nothing is refused: the object that goes is read again from the upstream.
//! - [`EVICT_BATCH`], 1024 names: a pass that has something to evict takes the oldest names in
//!   batches of this many, and none when nothing is due, so a pass holds at most this many names
//!   (about 100 KiB), not one for each object of the cache.
//! - [`SCRUB_BATCH`], 4096 names: the scrub takes the names of a round in batches of this many, in
//!   the order of the names, by a cursor on the last name taken.
//!
//! Families:
//!
//! - `tierstore_cache_objects_limit` (a gauge): [`MOST_CACHE_OBJECTS`].
//! - `tierstore_cache_evict_names_most` (a gauge): the most names one batch of an eviction pass
//!   has held since the process started.
//! - `tierstore_cache_scrub_names_most` (a gauge): the most names one batch of the scrub has held
//!   since the process started.
//!
//! The objects evicted for the count are `tierstore_cache_evictions_total{reason="count"}`.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

/// The most objects and entries by extents the index holds before the eviction takes the oldest.
pub(super) const MOST_CACHE_OBJECTS: usize = 16_777_216;

/// The most names a batch of the eviction pass holds.
pub(super) const EVICT_BATCH: usize = 1024;

/// The most names a batch of the scrub holds.
pub(super) const SCRUB_BATCH: usize = 4096;

/// The gauge of the bound on the objects.
const OBJECTS_LIMIT: &str = "tierstore_cache_objects_limit";

/// The gauge of the most names an eviction batch held.
const EVICT_NAMES_MOST: &str = "tierstore_cache_evict_names_most";

/// The gauge of the most names a scrub batch held.
const SCRUB_NAMES_MOST: &str = "tierstore_cache_scrub_names_most";

/// The bounds of one cache's index, and what its batches have held.
#[derive(Debug)]
pub(super) struct IndexBounds {
    most_objects: AtomicUsize,
    evict_batch: AtomicUsize,
    scrub_batch: AtomicUsize,
    evict_names_most: AtomicU64,
    scrub_names_most: AtomicU64,
}

impl Default for IndexBounds {
    fn default() -> Self {
        Self {
            most_objects: AtomicUsize::new(MOST_CACHE_OBJECTS),
            evict_batch: AtomicUsize::new(EVICT_BATCH),
            scrub_batch: AtomicUsize::new(SCRUB_BATCH),
            evict_names_most: AtomicU64::new(0),
            scrub_names_most: AtomicU64::new(0),
        }
    }
}

impl IndexBounds {
    /// The bound on the objects.
    pub(super) fn most_objects(&self) -> usize {
        self.most_objects.load(Ordering::Relaxed)
    }

    /// The names of a batch of the eviction pass (at least one).
    pub(super) fn evict_batch(&self) -> usize {
        self.evict_batch.load(Ordering::Relaxed).max(1)
    }

    /// The names of a batch of the scrub (at least one).
    pub(super) fn scrub_batch(&self) -> usize {
        self.scrub_batch.load(Ordering::Relaxed).max(1)
    }

    /// The objects the eviction must remove for the count: none while `held` is at or under the
    /// high water mark (`high` percent of the bound), else down to the low water mark (`low`
    /// percent).
    pub(super) fn objects_need(&self, held: usize, high: u8, low: u8) -> usize {
        let share = |percent: u8| {
            let share = (self.most_objects() as u128) * u128::from(percent) / 100;
            usize::try_from(share).unwrap_or(usize::MAX)
        };
        if held > share(high) {
            held.saturating_sub(share(low))
        } else {
            0
        }
    }

    /// Notes a batch of `names` of the eviction pass.
    pub(super) fn note_evict_names(&self, names: usize) {
        let _ = self
            .evict_names_most
            .fetch_max(names as u64, Ordering::Relaxed);
    }

    /// Notes a batch of `names` of the scrub.
    pub(super) fn note_scrub_names(&self, names: usize) {
        let _ = self
            .scrub_names_most
            .fetch_max(names as u64, Ordering::Relaxed);
    }

    /// The most names a batch of the eviction pass and of the scrub has held.
    #[cfg(test)]
    pub(super) fn names_most(&self) -> (u64, u64) {
        (
            self.evict_names_most.load(Ordering::Relaxed),
            self.scrub_names_most.load(Ordering::Relaxed),
        )
    }

    /// Lowers the bounds, for a test that drives the index past them.
    #[cfg(test)]
    pub(super) fn lower(&self, most_objects: usize, evict_batch: usize, scrub_batch: usize) {
        self.most_objects.store(most_objects, Ordering::Relaxed);
        self.evict_batch.store(evict_batch, Ordering::Relaxed);
        self.scrub_batch.store(scrub_batch, Ordering::Relaxed);
    }

    /// The families on `/metricz` (module docs).
    pub(super) fn render(&self) -> String {
        let limit = self.most_objects();
        let evict = self.evict_names_most.load(Ordering::Relaxed);
        let scrub = self.scrub_names_most.load(Ordering::Relaxed);
        format!(
            "# TYPE {OBJECTS_LIMIT} gauge\n{OBJECTS_LIMIT} {limit}\n\
             # TYPE {EVICT_NAMES_MOST} gauge\n{EVICT_NAMES_MOST} {evict}\n\
             # TYPE {SCRUB_NAMES_MOST} gauge\n{SCRUB_NAMES_MOST} {scrub}\n"
        )
    }
}

#[cfg(test)]
#[path = "index_bounds_tests.rs"]
mod tests;
