//! The charge of one live item, released when the item goes.

use std::fmt;
use std::sync::Arc;

use crate::charge::Charge;
use crate::kind::ItemId;
use crate::manager::Shared;
use crate::resource::Resource;

/// The charge of one live item, held for as long as the lease lives.
///
/// A fixed lease (made by [`Manager::fixed`](crate::Manager::fixed) or
/// [`Reservation::into_fixed`](crate::Reservation::into_fixed)) is of an item that is never let
/// go: all of it is in use. Every change of it and its drop are atomic operations on the
/// accounts; none takes the manager's lock, so an item may be dropped under its owner's lock.
pub struct Lease {
    shared: Arc<Shared>,
    charge: Charge,
}

impl Lease {
    pub(crate) fn new(shared: Arc<Shared>, charge: Charge) -> Lease {
        Lease { shared, charge }
    }

    /// What the lease holds.
    pub fn charge(&self) -> Charge {
        self.charge
    }

    /// The item's id on the list, or `None` for a fixed lease.
    pub fn id(&self) -> Option<ItemId> {
        todo!()
    }

    /// Notes that the item was used at `now`.
    pub fn touch(&self, _now: u64) {
        todo!()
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
        let account = self.shared.account(resource);
        if n > now {
            account.charge(n - now);
        } else {
            account.release(now - n);
        }
    }

    /// Keeps only `keep` of the lease: each resource down to its amount in `keep` (a resource
    /// `keep` does not name, to 0), never up. The rest is released.
    pub fn shrink_to(&mut self, keep: &Charge) {
        let kept = self.charge.min(keep);
        self.shared.release_all(&self.charge.saturating_sub(&kept));
        self.charge = kept;
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.shared.release_all(&self.charge);
    }
}

impl fmt::Debug for Lease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Lease")
            .field("charge", &self.charge)
            .finish()
    }
}
