//! The charge of one live item, released when the item goes.

use std::fmt;

use crate::charge::Charge;
use crate::resource::Resource;

/// The charge of one live item, held for as long as the lease lives.
pub struct Lease {
    _private: (),
}

impl Lease {
    /// What the lease holds.
    pub fn charge(&self) -> Charge {
        todo!("not built yet")
    }

    /// Sets what the lease holds of `resource` to `n`.
    pub fn resize(&mut self, _resource: Resource, _n: u64) {
        todo!("not built yet")
    }

    /// Keeps only `keep` of the lease.
    pub fn shrink_to(&mut self, _keep: &Charge) {
        todo!("not built yet")
    }
}

impl Drop for Lease {
    fn drop(&mut self) {}
}

impl fmt::Debug for Lease {
    fn fmt(&self, _f: &mut fmt::Formatter<'_>) -> fmt::Result {
        todo!("not built yet")
    }
}
