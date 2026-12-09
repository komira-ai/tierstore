//! Pools: what a request was admitted for, kept for its owner to draw on (not yet written).

use crate::charge::Charge;
use crate::manager::{Manager, Reservation};

/// The owner of a pool.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Owner(pub u64);

impl Manager {
    /// Keeps what `reservation` holds in `owner`'s pool.
    pub fn pool(&self, _owner: Owner, _reservation: Reservation) {
        todo!()
    }

    /// Draws `charge` out of `owner`'s pool.
    pub fn draw(&self, _owner: Owner, _charge: &Charge) -> Option<Reservation> {
        todo!()
    }

    /// Gives `charge` of `owner`'s pool back to the budgets.
    pub fn refund(&self, _owner: Owner, _charge: &Charge) {
        todo!()
    }

    /// Ends `owner`'s pool, giving what it holds back to the budgets.
    pub fn refund_pool(&self, _owner: Owner) {
        todo!()
    }
}
