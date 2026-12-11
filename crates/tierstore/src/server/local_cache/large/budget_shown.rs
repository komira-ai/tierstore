//! The read path's budget ([`FetchBudget`]) on `/metricz`: the time each part waited for its
//! permit, and, at each scrape, the budget's state. Its ceiling is the store's connections and
//! never moves, its reason is always `steady`, and it has no ladder, so `budget_ladder_step` is 0.

use std::sync::Arc;

use tierstore_fetch_api::budget::{Budget, Charge, Observation, Permit};
use tierstore_fetch_api::clock::Clock;
use tierstore_metrics::Fetch;
use tierstore_metrics::labels::BudgetReason;

use super::fetch_budget::FetchBudget;

/// The budget the engine is given: the read path's budget, with the time each `acquire` waited
/// counted into `part_permit_wait_seconds{class}`. An `acquire` dropped before it is granted
/// counts nothing.
pub(crate) struct Timed {
    budget: Arc<FetchBudget>,
    clock: Arc<dyn Clock>,
    fetch: Arc<Fetch>,
}

impl Timed {
    /// `budget`, its waits timed by `clock` into `fetch`.
    pub(crate) fn new(budget: Arc<FetchBudget>, clock: Arc<dyn Clock>, fetch: Arc<Fetch>) -> Self {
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

/// Sets the gauges of the budget in `fetch` from `budget`.
pub(crate) fn show(fetch: &Fetch, budget: &FetchBudget) {
    fetch
        .budget_ceiling_parts
        .set((), f64::from(budget.ceiling()));
    fetch.parts_in_flight.set((), f64::from(budget.in_flight()));
    fetch.budget_reason.set((), BudgetReason::Steady);
    fetch.budget_ladder_step.set((), 0.0);
}
