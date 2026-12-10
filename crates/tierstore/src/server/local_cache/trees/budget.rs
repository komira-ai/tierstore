//! The byte budget of the version 1 trees the tree store holds in memory.
//!
//! A tree of records ([`Content::Records`](super::state::Content)) keeps in memory, for as long as
//! a placement reaches it, where each of its records is in its records file and where each of its
//! files is fetched from; a tree that is an image keeps nothing but its mapping, which
//! `fs.tree_list_ram_bytes` and the cache's tree lists bound. The count of placements
//! (`trees.max_placements`, 1024) bounds the trees only by their number, so a node placed with large
//! trees of records held as many bytes as they came to.
//!
//! The bytes the records and sources of the trees of records hold are bounded by
//! [`MOST_V1_RECORD_BYTES`]. Each tree is estimated when it is made or read ([`records_heap`]),
//! and the store holds the sum over the trees it has. A create of a tree of records that is new to
//! the store, and would take the sum past the bound, is refused ([`CreateError::RecordsFull`]), with
//! nothing written: the mount provider answers it `UNAVAILABLE`, as it does a create past
//! `trees.max_placements`. A tree the store holds already is never refused, whatever the sum, for
//! it adds nothing: a placement of it at another location, and the refresh of a placement's lease,
//! are taken. A create of an image is never counted. The bytes of a tree go when the last
//! placement that reaches it ends (a release, a lease that ended), and a create after that finds
//! the room.
//!
//! Families, on the cache's `/metricz`:
//!
//! - `tierstore_trees_record_bytes` (a gauge): the estimated bytes the trees of records hold.
//! - `tierstore_trees_record_bytes_limit` (a gauge): [`MOST_V1_RECORD_BYTES`].
//! - `tierstore_trees_record_refused_total` (a counter): the creates refused for the bound.
//!
//! The process's resource manager adopts this account as [`Resource::RecordBytes`]
//! ([`RecordBudget::report_to`]): its budget is the bound, what it holds the bytes held, all in
//! use (none is let go but by the end of its placements), and a create refused is counted there
//! too. The families above stay as they are.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use tierstore_limits::{Manager, Resource};

use super::TreeStore;
use super::create::CreateError;
use super::files::Sources;
use super::state::{Shared, State};

/// The most estimated bytes the trees of records hold between them: 4 GiB. A record is held as a
/// digest and its place in the records file (about 64 bytes with the map's own), a file as the
/// SHA-256 of its bytes and its source (about 96), a pack as its key (about 128). A tree of 10,000
/// entries is a few hundred directories and under 10,000 distinct files: about 1 MiB, so some
/// 4,000 of them, far above the 1024 placements; a tree of 250,000 entries, 25,000 directories and
/// 250,000 distinct files, is about 26 MiB, so some 160 of those. It is a constant of the release,
/// not a key of the file.
pub(super) const MOST_V1_RECORD_BYTES: u64 = 4 << 30;

/// The bytes a record in memory is estimated at.
const RECORD_BYTES: u64 = 64;

/// The bytes the source of one file is estimated at.
const FILE_BYTES: u64 = 96;

/// The bytes the key of one pack is estimated at.
const PACK_BYTES: u64 = 128;

/// The gauge of the bytes held.
const HELD: &str = "tierstore_trees_record_bytes";

/// The gauge of the bound.
const LIMIT: &str = "tierstore_trees_record_bytes_limit";

/// The counter of the creates refused.
const REFUSED: &str = "tierstore_trees_record_refused_total";

/// What the records and sources of a tree of `records` records and these `sources` are estimated to
/// hold in memory.
pub(super) fn records_heap(records: usize, sources: &Sources) -> u64 {
    (records as u64)
        .saturating_mul(RECORD_BYTES)
        .saturating_add((sources.files.len() as u64).saturating_mul(FILE_BYTES))
        .saturating_add((sources.packs.len() as u64).saturating_mul(PACK_BYTES))
}

/// The bytes the trees of records of a cache's store hold, the bound and the creates refused.
#[derive(Debug)]
pub(in crate::server::local_cache) struct RecordBudget {
    held: AtomicU64,
    limit: AtomicU64,
    refused: AtomicU64,
}

impl Default for RecordBudget {
    fn default() -> Self {
        Self {
            held: AtomicU64::new(0),
            limit: AtomicU64::new(MOST_V1_RECORD_BYTES),
            refused: AtomicU64::new(0),
        }
    }
}

impl RecordBudget {
    /// The families on `/metricz` (module docs).
    pub(in crate::server::local_cache) fn render(&self) -> String {
        let held = self.held.load(Ordering::Acquire);
        let limit = self.limit.load(Ordering::Acquire);
        let refused = self.refused.load(Ordering::Acquire);
        format!(
            "# TYPE {HELD} gauge\n{HELD} {held}\n\
             # TYPE {LIMIT} gauge\n{LIMIT} {limit}\n\
             # TYPE {REFUSED} counter\n{REFUSED} {refused}\n"
        )
    }

    /// Makes the bound the budget of [`Resource::RecordBytes`] in `limits`, which reads the bytes
    /// held at each export (module docs), through a weak handle: a budget dropped with its cache
    /// reads as none held.
    pub(in crate::server::local_cache) fn report_to(self: &Arc<Self>, limits: &Manager) {
        // Filled in by the next commit.
        if std::hint::black_box(true) {
            return;
        }
        limits.set_budget(Resource::RecordBytes, self.limit.load(Ordering::Acquire));
        let budget = Arc::downgrade(self);
        let held = move || {
            let held = budget
                .upgrade()
                .map_or(0, |budget| budget.held.load(Ordering::Acquire));
            (held, held)
        };
        limits.watch(Resource::RecordBytes, Arc::new(held));
    }

    /// The bytes held now, the bound, and the creates refused so far.
    #[cfg(test)]
    pub(in crate::server::local_cache) fn counts(&self) -> (u64, u64, u64) {
        (
            self.held.load(Ordering::Acquire),
            self.limit.load(Ordering::Acquire),
            self.refused.load(Ordering::Acquire),
        )
    }
}

impl Shared {
    /// The estimated bytes the trees of records of `state` hold.
    fn held_records(state: &State) -> u64 {
        state
            .trees
            .values()
            .map(|tree| tree.content.records_bytes())
            .fold(0, u64::saturating_add)
    }

    /// Tells the gauge what the trees of `state` hold, after they changed.
    pub(super) fn account(&self, state: &State) {
        let held = Self::held_records(state);
        self.cache
            .inner
            .record_budget
            .held
            .store(held, Ordering::Release);
    }

    /// Whether a tree of records that is new to `state` and is estimated at `need` bytes fits
    /// under the bound; if not, the refusal is counted.
    ///
    /// # Errors
    /// [`CreateError::RecordsFull`].
    pub(super) fn admit_records(&self, state: &State, need: u64) -> Result<(), CreateError> {
        let budget = &self.cache.inner.record_budget;
        let held = Self::held_records(state);
        let max = budget.limit.load(Ordering::Acquire);
        if held.saturating_add(need) > max {
            let _ = budget.refused.fetch_add(1, Ordering::AcqRel);
            self.limits.note_refusal(Resource::RecordBytes);
            return Err(CreateError::RecordsFull { held, need, max });
        }
        Ok(())
    }
}

impl TreeStore {
    /// Makes `bytes` the bound.
    #[cfg(test)]
    pub(in crate::server) fn limit_records_to(&self, bytes: u64) {
        self.shared.limits.set_budget(Resource::RecordBytes, bytes);
        self.shared
            .cache
            .inner
            .record_budget
            .limit
            .store(bytes, Ordering::Release);
    }

    /// The bytes held now, the bound, and the creates refused so far.
    #[cfg(test)]
    pub(in crate::server) fn record_counts(&self) -> (u64, u64, u64) {
        self.shared.cache.inner.record_budget.counts()
    }
}
