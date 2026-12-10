//! The charge of one live item, released when the item goes.

use std::fmt;
use std::sync::Arc;

use crate::MANAGER_ITEM_BYTES;
use crate::charge::Charge;
use crate::kind::ItemId;
use crate::lru::Cell;
use crate::manager::Shared;
use crate::resource::Resource;

/// The charge of one live item, held for as long as the lease lives.
///
/// A fixed lease (made by [`Manager::fixed`](crate::Manager::fixed) or
/// [`Reservation::into_fixed`](crate::Reservation::into_fixed)) is of an item that is never let
/// go: all of it is in use. A listed lease (made by [`Manager::register`](crate::Manager::register))
/// is of an item on the manager's list, which the sweep may let go while it is not in use: what it
/// holds is in use only as far as its kind's census says. Every change of either and its drop are
/// atomic operations on the accounts and on the item's cell; none takes the manager's lock unless
/// what it releases lets a waiting request fit (the manager's lock is the last one taken), so an
/// item may be dropped under its owner's lock. A dropped listed lease leaves its place on the list
/// marked dead; the sweep takes it out.
pub struct Lease {
    shared: Arc<Shared>,
    charge: Charge,
    /// The item's id and cell, for a listed lease.
    item: Option<(ItemId, Arc<Cell>)>,
}

impl Lease {
    pub(crate) fn new(shared: Arc<Shared>, charge: Charge) -> Lease {
        Lease {
            shared,
            charge,
            item: None,
        }
    }

    pub(crate) fn listed(
        shared: Arc<Shared>,
        charge: Charge,
        id: ItemId,
        cell: Arc<Cell>,
    ) -> Lease {
        Lease {
            shared,
            charge,
            item: Some((id, cell)),
        }
    }

    /// What the lease holds (for a listed lease, without the manager's own bytes for its place on
    /// the list).
    pub fn charge(&self) -> Charge {
        self.charge
    }

    /// The item's id on the list, or `None` for a fixed lease.
    pub fn id(&self) -> Option<ItemId> {
        self.item.as_ref().map(|(id, _)| *id)
    }

    /// Notes that the item was used at `now` (any clock that only moves forward, the same for
    /// every item of the manager): one `fetch_max` on the stamp the sweep reads, no lock, no move
    /// on the list. Does nothing for a fixed lease.
    pub fn touch(&self, now: u64) {
        if let Some((_, cell)) = &self.item {
            cell.touch(now);
        }
    }

    /// Sets what the lease holds of `resource` to `n`, charging or releasing the difference
    /// whatever the budget (the item already holds it: a file that grew).
    ///
    /// # Panics
    ///
    /// When `resource` is not in the charge and it already names
    /// [`MAX_PARTS`](crate::MAX_PARTS) resources, as [`Charge::and`].
    pub fn resize(&mut self, resource: Resource, n: u64) {
        let now = self.charge.get(resource);
        self.charge = self.charge.with(resource, n);
        let listed = self.item.is_some();
        if n > now {
            self.shared.charge(resource, n - now, listed);
        } else {
            self.shared.release(resource, now - n, listed);
        }
        self.publish();
    }

    /// Keeps only `keep` of the lease: each resource down to its amount in `keep` (a resource
    /// `keep` does not name, to 0), never up. The rest is released.
    pub fn shrink_to(&mut self, keep: &Charge) {
        let kept = self.charge.min(keep);
        self.shared
            .release_all(&self.charge.saturating_sub(&kept), self.item.is_some());
        self.charge = kept;
        self.publish();
    }

    /// Publishes the charge of a listed lease to the sweep.
    fn publish(&self) {
        if let Some((_, cell)) = &self.item {
            cell.publish(&self.charge);
        }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let listed = self.item.is_some();
        self.shared.release_all(&self.charge, listed);
        if let Some((_, cell)) = &self.item {
            self.shared
                .release(Resource::Memory, MANAGER_ITEM_BYTES, true);
            // Counted before the cell is marked, so the count is never below the dead slots the
            // list can see.
            self.shared
                .dead
                .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            cell.kill();
        }
    }
}

impl fmt::Debug for Lease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Lease")
            .field("charge", &self.charge)
            .finish()
    }
}
