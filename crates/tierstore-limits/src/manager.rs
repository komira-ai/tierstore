//! The manager: one account per resource, shared by every holder through an `Arc`, and the
//! reservations a request holds before its items exist.

use std::fmt;
use std::sync::Arc;

use crate::charge::Charge;
use crate::lease::Lease;
use crate::refusal::Over;
use crate::resource::Resource;
use crate::snapshot::{Row, Snapshot};

/// An external gauge of a resource, read when the accounts are exported, as `(held, in_use)`.
pub type Source = Arc<dyn Fn() -> (u64, u64) + Send + Sync>;

/// The settings of a manager before it is built.
pub struct Builder {
    _private: (),
}

impl Builder {
    /// Sets the budget of `resource` to `n`, read from `source`.
    #[must_use]
    pub fn budget(self, _resource: Resource, _n: u64, _source: impl Into<String>) -> Builder {
        todo!("not built yet")
    }

    /// Sets the thousandths of the budget of `resource` that reservations may fill.
    #[must_use]
    pub fn admit_permille(self, _resource: Resource, _permille: u32) -> Builder {
        todo!("not built yet")
    }

    /// The manager.
    pub fn build(self) -> Manager {
        todo!("not built yet")
    }
}

/// The process's one resource manager.
#[derive(Clone)]
pub struct Manager {
    _private: (),
}

impl Manager {
    /// A builder whose every budget is unlimited.
    pub fn builder() -> Builder {
        todo!("not built yet")
    }

    /// A manager with every budget unlimited.
    pub fn unlimited() -> Manager {
        todo!("not built yet")
    }

    /// Sets the budget of `resource`.
    pub fn set_budget(&self, _resource: Resource, _n: u64) {
        todo!("not built yet")
    }

    /// Sets the thousandths of the budget of `resource` this process uses.
    pub fn set_share(&self, _resource: Resource, _permille: u32) {
        todo!("not built yet")
    }

    /// Takes `n` of the budget of `resource` out for `user`.
    pub fn carve(&self, _resource: Resource, _user: &'static str, _n: u64) {
        todo!("not built yet")
    }

    /// Exports `resource` from now on.
    pub fn adopt(&self, _resource: Resource) {
        todo!("not built yet")
    }

    /// Sets the sampled in-use part of `resource`.
    pub fn set_in_use(&self, _resource: Resource, _n: u64) {
        todo!("not built yet")
    }

    /// Adds an external gauge of `resource`.
    pub fn watch(&self, _resource: Resource, _source: Source) {
        todo!("not built yet")
    }

    /// Charges the whole of `charge`, or nothing.
    pub fn try_reserve(&self, _charge: &Charge) -> Result<Reservation, Over> {
        todo!("not built yet")
    }

    /// Charges `charge` whatever the budgets, as a fixed lease.
    pub fn fixed(&self, _charge: Charge) -> Lease {
        todo!("not built yet")
    }

    /// The numbers of `resource` now.
    pub fn row(&self, _resource: Resource) -> Row {
        todo!("not built yet")
    }

    /// The numbers of every exported resource now.
    pub fn snapshot(&self) -> Snapshot {
        todo!("not built yet")
    }

    /// The text of the families of the accounts.
    pub fn render(&self) -> String {
        todo!("not built yet")
    }

    #[cfg(test)]
    pub(crate) fn inner_locks(&self) -> u64 {
        todo!("not built yet")
    }
}

/// A request's charge, held against the budgets before its items exist.
pub struct Reservation {
    _private: (),
}

impl Reservation {
    /// What the reservation holds.
    pub fn charge(&self) -> Charge {
        todo!("not built yet")
    }

    /// The reservation as a fixed lease of the same charge.
    pub fn into_fixed(self) -> Lease {
        todo!("not built yet")
    }

    /// Moves `part` of this reservation into a reservation of its own.
    pub fn split(&mut self, _part: &Charge) -> Option<Reservation> {
        todo!("not built yet")
    }

    /// Releases `part` of the reservation now.
    pub fn refund(&mut self, _part: &Charge) {
        todo!("not built yet")
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {}
}

impl fmt::Debug for Reservation {
    fn fmt(&self, _f: &mut fmt::Formatter<'_>) -> fmt::Result {
        todo!("not built yet")
    }
}
