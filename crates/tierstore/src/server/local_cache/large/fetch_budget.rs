//! The budget of the fetch engine of a read path over an S3 cold store
//! ([`stack::start`](super::stack::start)): the parts it sends the store at once.
//!
//! It is the budget of section 4.3 over one device (the store,
//! [`STORE`](super::upstream::STORE)) that takes [`QUEUE_DEPTH`] parts at once.

use std::sync::Arc;

use tierstore_budget::{BudgetConfig, ClientBudget, Topology};
use tierstore_fetch::timer::Timer;
use tierstore_limits::Manager;

/// The parts the store is sent at once (the queue depth of its one device, 4.3).
pub(crate) const QUEUE_DEPTH: u32 = 8;

/// The budget of the engine of a read path whose entries `limits` charges, on `timer`'s time.
///
/// # Errors
///
/// A line saying why the budget could not be made.
pub(super) fn of(limits: &Manager, timer: Arc<dyn Timer>) -> Result<ClientBudget, String> {
    let _ = limits;
    let topology = Topology {
        cold_drives: 0,
        hot_devices: 1,
        clients: 1,
        drive_streams: 1,
        hot_queue_depth: QUEUE_DEPTH,
    };
    let client = ClientBudget::new(BudgetConfig::new(topology), timer);
    client.map_err(|error| format!("the budget of the new cache: {error}"))
}
