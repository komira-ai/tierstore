//! What an open entry of an [`InProcStore`](super::InProcStore) is charged on the process's one
//! resource manager (`tierstore-limits`): the descriptors it holds open ([`FDS_PER_ENTRY`]), the
//! memory of its cells and readers ([`memory_of`]), and the cache bytes of its cells that count as
//! use (`present`, `claimed` and `recheck`, a whole cell each), kept by a tally each transition
//! of a cell changes, so that no count of the cells is needed to know them.
//!
//! The charge is an entry's [`Lease`], on the manager's list of the items its sweep may let go; the
//! lease's stamp is the entry's last use. While a holder holds the entry, the lease is marked in
//! use, so that what the entry holds counts in use exactly; otherwise it is in use only as far as
//! the census of the store's kind (`kind.rs`) finds the entry referenced.

use std::fmt;
use std::sync::Mutex;

use tierstore_fetch_api::cell::{CellState, Transition};
use tierstore_fetch_api::page::{CELL_SHIFT, StatePageLayout};
use tierstore_limits::{Charge, Lease, Manager, Resource};

use super::lock;

/// The descriptors an open entry holds. On Linux three: its data file read-write (locked), the
/// read-only descriptor of its data file it passes to mounts, and its state memfd.
#[cfg(target_os = "linux")]
pub const FDS_PER_ENTRY: u64 = 3;

/// The descriptors an open entry holds. On macOS one: its data file, read-write and locked; its
/// cells are on the heap and it passes no descriptor.
#[cfg(not(target_os = "linux"))]
pub const FDS_PER_ENTRY: u64 = 1;

/// The bytes of a cell, what each cell that counts as use is charged of the cache.
const CELL_BYTES: u64 = 1 << CELL_SHIFT;

/// The bytes of one reader counter of a 16-cell group.
const COUNTER_BYTES: u64 = std::mem::size_of::<u32>() as u64;

/// The memory an open entry of `layout` holds for its cells. On Linux its state memfd, whose pages
/// hold the cell bytes and the touch epochs, and a reader counter per 16-cell group.
#[cfg(target_os = "linux")]
#[must_use]
pub fn memory_of(layout: &StatePageLayout) -> u64 {
    layout.len() + COUNTER_BYTES * u64::from(layout.group_count())
}

/// The memory an open entry of `layout` holds for its cells. On macOS a byte per cell and, per
/// 16-cell group, a touch epoch and a reader counter, on the heap.
#[cfg(not(target_os = "linux"))]
#[must_use]
pub fn memory_of(layout: &StatePageLayout) -> u64 {
    u64::from(layout.cell_count) + 2 * COUNTER_BYTES * u64::from(layout.group_count())
}

/// Whether a cell in `state` counts as use: `present + claimed + recheck`, as
/// [`CellCounts::used`](tierstore_fetch_api::entry::CellCounts::used) counts.
pub(super) fn counts_as_use(state: Option<CellState>) -> bool {
    matches!(
        state,
        Some(CellState::Present | CellState::Claimed | CellState::Recheck)
    )
}

/// What a transition `t` changes of the cells that count as use: one more, one less, or none.
pub(super) fn use_delta(t: Transition) -> i64 {
    i64::from(counts_as_use(Some(t.to()))) - i64::from(counts_as_use(Some(t.from())))
}

/// The charge of an open entry of `layout` with `used` cells that count as use.
pub(super) fn charge_of(layout: &StatePageLayout, used: u64) -> Charge {
    cost_of(layout).and(Resource::CacheDisk, used.saturating_mul(CELL_BYTES))
}

/// What an open of an entry of `layout` reserves before it opens it: its descriptors and the
/// memory of its cells, the part of its charge known before its journal is replayed.
pub(super) fn cost_of(layout: &StatePageLayout) -> Charge {
    Charge::of(Resource::Descriptors, FDS_PER_ENTRY).and(Resource::Memory, memory_of(layout))
}

/// What an open of a new entry of a pack of `size` bytes reserves ([`cost_of`]): its descriptors
/// and the memory of its cells, or nothing for a pack too large to open. A mount admitted for its
/// tree as a whole is admitted for this of each of its packs, which its opens draw on.
#[must_use]
pub fn open_charge(size: u64) -> Charge {
    StatePageLayout::for_pack(size).map_or(Charge::EMPTY, |layout| cost_of(&layout))
}

/// The open entries the budget of descriptors of `manager` holds: its budget (times this
/// process's share, less the carve-outs) over [`FDS_PER_ENTRY`], rounded down. What the store
/// shows as the limit of its open entries ([`InProcStore::open_counts`]): it has no bound of the
/// count of its own, and the budget moves with the manager's.
///
/// [`InProcStore::open_counts`]: super::InProcStore::open_counts
#[must_use]
pub fn entries_limit(manager: &Manager) -> usize {
    let budget = manager.row(Resource::Descriptors).budget;
    usize::try_from(budget / FDS_PER_ENTRY).unwrap_or(usize::MAX)
}

/// The manager a store charges its entries on, shown by its `Debug` as no more than that.
pub(super) struct On(pub(super) Manager);

impl fmt::Debug for On {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Manager")
    }
}

/// A callback a test runs when an entry's charge is about to be released.
#[cfg(test)]
type OnRelease = Box<dyn FnOnce() + Send>;

/// The charge of one open entry: its lease and the tally of its cells that count as use.
///
/// It is the entry's last field, so it is dropped after every other: the lease is released once
/// the entry's files, its state memfd and its read-only descriptor have closed (the fields of a
/// struct are dropped in the order they are declared).
pub(crate) struct Charged {
    /// The cells that count as use, under the lock every change of the lease's cache bytes takes,
    /// so that concurrent transitions resize the lease in the order they changed the tally.
    used: Mutex<u64>,
    #[cfg(test)]
    on_release: Mutex<Option<OnRelease>>,
    lease: Lease,
}

impl Charged {
    /// The charge `lease` of an entry with `used` cells that count as use.
    pub(super) fn new(lease: Lease, used: u64) -> Self {
        Self {
            used: Mutex::new(used),
            #[cfg(test)]
            on_release: Mutex::new(None),
            lease,
        }
    }

    /// Notes a use at `now`: one `fetch_max` on the lease's stamp.
    pub(super) fn touch(&self, now: u64) {
        self.lease.touch(now);
    }

    /// The last use: the lease's stamp.
    pub(super) fn last_use(&self) -> u64 {
        self.lease.stamp().unwrap_or_default()
    }

    /// Changes the tally of the cells that count as use by `delta`, and the lease's cache bytes
    /// with it.
    pub(super) fn shift(&self, delta: i64) {
        let mut used = lock(&self.used);
        *used = used.saturating_add_signed(delta);
        self.lease
            .resize(Resource::CacheDisk, used.saturating_mul(CELL_BYTES));
    }

    /// Releases the lease's cache bytes, before the entry is counted closed by the bytes of its
    /// files: the bytes are then never charged twice. The tally is left as it is.
    pub(super) fn release_cache_bytes(&self) {
        let _used = lock(&self.used);
        self.lease.resize(Resource::CacheDisk, 0);
    }

    /// The cells that count as use now.
    pub(super) fn used_cells(&self) -> u64 {
        *lock(&self.used)
    }

    /// What the entry is charged now.
    pub(super) fn charge(&self) -> Charge {
        self.lease.charge()
    }

    /// Marks the charge in use exactly while a holder holds the entry (`held`), or not.
    pub(crate) fn held(&self, held: bool) {
        self.lease.set_in_use(held);
    }

    /// Runs `f` when the charge is about to be released: after the entry's other fields are
    /// dropped, before its lease is.
    #[cfg(test)]
    pub(crate) fn on_release(&self, f: impl FnOnce() + Send + 'static) {
        *lock(&self.on_release) = Some(Box::new(f));
    }
}

#[cfg(test)]
impl Drop for Charged {
    fn drop(&mut self) {
        let f = self
            .on_release
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        f.into_iter().for_each(|f| f());
    }
}

impl fmt::Debug for Charged {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Charged")
            .field("used", &self.used_cells())
            .field("lease", &self.lease)
            .finish()
    }
}
