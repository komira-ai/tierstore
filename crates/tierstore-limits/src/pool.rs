//! Pools: what a request was admitted for, kept for its owner to draw on as it makes its items
//! (a mount admitted for its whole tree draws as it opens each pack).

use crate::account::How;
use crate::charge::Charge;
use crate::manager::{Manager, Reservation};

/// The owner of a pool: a number the caller chooses (a mount's holder id), unique among the
/// pools of one manager while its pool lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Owner(pub u64);

impl Manager {
    /// Keeps what `reservation` holds in `owner`'s pool (added to what it holds already). It
    /// stays charged until it is drawn or refunded. `reservation` is one of this manager's.
    ///
    /// # Panics
    ///
    /// When the pool and the reservation together name more than
    /// [`MAX_PARTS`](crate::MAX_PARTS) resources, as [`Charge::and`].
    pub fn pool(&self, owner: Owner, reservation: Reservation) {
        let mut inner = self.shared.inner();
        let pooled = inner.pools.entry(owner).or_default();
        // Summed before the reservation gives up its charge: if the sum panics, the lock is
        // dropped first and then the reservation, which releases what it holds.
        *pooled = pooled.saturating_add(&reservation.charge());
        drop(inner);
        let _pooled = reservation.into_charge();
    }

    /// Draws `charge` out of `owner`'s pool, as a reservation of its own, or `None` when `owner`
    /// has no pool. A draw is never refused and never waits: the owner was admitted already. What
    /// the pool lacks of `charge` (its estimate was short) is charged whatever the budgets.
    pub fn draw(&self, owner: Owner, charge: &Charge) -> Option<Reservation> {
        let taken = self.take_pooled(owner, charge)?;
        self.shared
            .charge_all(&charge.saturating_sub(&taken), How::Reserved);
        Some(self.reservation(*charge))
    }

    /// What `owner`'s pool holds now, or `None` when `owner` has no pool: for an owner that draws
    /// from its pool only what the pool covers, and reserves what goes beyond it as any request
    /// does.
    pub fn pooled(&self, owner: Owner) -> Option<Charge> {
        self.shared.inner().pools.get(&owner).copied()
    }

    /// Gives `charge` of `owner`'s pool back to the budgets now (no more of a resource than the
    /// pool holds; nothing when `owner` has no pool): room the owner will not need after all.
    pub fn refund(&self, owner: Owner, charge: &Charge) {
        let back = self.take_pooled(owner, charge).unwrap_or_default();
        self.shared.release_all(&back, How::Reserved);
    }

    /// Ends `owner`'s pool, giving what it still holds (the surplus of its estimate) back to the
    /// budgets. What was drawn of it is released when each drawn reservation is.
    pub fn refund_pool(&self, owner: Owner) {
        let back = self.shared.inner().pools.remove(&owner).unwrap_or_default();
        self.shared.release_all(&back, How::Reserved);
    }

    /// Takes up to `charge` out of `owner`'s pool and says what it took, or `None` when `owner`
    /// has no pool. What is taken stays charged.
    fn take_pooled(&self, owner: Owner, charge: &Charge) -> Option<Charge> {
        let mut inner = self.shared.inner();
        let pooled = inner.pools.get_mut(&owner)?;
        let taken = pooled.min(charge);
        *pooled = pooled.saturating_sub(&taken);
        Some(taken)
    }
}
