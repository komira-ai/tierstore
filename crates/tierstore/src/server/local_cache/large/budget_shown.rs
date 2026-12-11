//! The read path's budget (section 4.3) on `/metricz`: the time each part waited for its permits,
//! and, at each scrape, the state of the budget's levels: the client ceiling, its ladder step and
//! the reason it last moved, the parts in flight, and the permits and the ladder step of each
//! device the budget has state for (the store's one device, `hot-0`).

use std::sync::Arc;

use tierstore_budget::{ClientBudget, Snapshot};
use tierstore_fetch_api::budget::{Budget, Charge, Observation, Permit};
use tierstore_fetch_api::clock::Clock;
use tierstore_metrics::Fetch;
use tierstore_metrics::labels::Device;

/// The budget the engine is given: the client's budget, with the time each `acquire` waited
/// counted into `part_permit_wait_seconds{class}`. An `acquire` dropped before it is granted
/// counts nothing.
pub(crate) struct Timed {
    budget: ClientBudget,
    clock: Arc<dyn Clock>,
    fetch: Arc<Fetch>,
}

impl Timed {
    /// `budget`, its waits timed by `clock` into `fetch`.
    pub(crate) fn new(budget: ClientBudget, clock: Arc<dyn Clock>, fetch: Arc<Fetch>) -> Self {
        Self {
            budget,
            clock,
            fetch,
        }
    }
}

#[async_trait::async_trait]
impl Budget for Timed {
    async fn acquire(&self, charge: Charge) -> Permit {
        let class = charge.class;
        let asked = self.clock.now_ms();
        let permit = self.budget.acquire(charge).await;
        let waited = self.clock.now_ms().saturating_sub(asked);
        self.fetch
            .part_permit_wait_seconds
            .observe_ms(class, waited);
        permit
    }

    fn observe(&self, observation: Observation) {
        self.budget.observe(observation);
    }

    fn part_size(&self, pack_size: u64) -> u64 {
        self.budget.part_size(pack_size)
    }
}

/// Sets the gauges of the budget in `fetch` from `snapshot`.
pub(crate) fn show(fetch: &Fetch, snapshot: &Snapshot) {
    fetch
        .budget_ceiling_parts
        .set((), f64::from(snapshot.ceiling));
    fetch
        .parts_in_flight
        .set((), f64::from(snapshot.parts_in_flight));
    fetch.budget_reason.set((), snapshot.reason);
    fetch
        .budget_ladder_step
        .set((), f64::from(snapshot.ceiling_step.gauge()));
    for (device, view) in &snapshot.devices {
        let device = Device::from(*device);
        fetch.drive_permits.set(device, f64::from(view.permits));
        fetch
            .drive_decrease_state
            .set(device, f64::from(view.step.gauge()));
    }
}
