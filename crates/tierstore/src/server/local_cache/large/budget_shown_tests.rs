//! The read path's budget on `/metricz` ([`budget_shown`](super::budget_shown)): the wait of each
//! part for its permit, by class, and the gauges of the budget.
//!
//! Catches: a permit wait not counted, counted under another class, timed from the grant rather
//! than the ask, or counted for an `acquire` dropped before its grant; an observation or a part
//! size not passed to the budget; a ceiling, parts in flight, reason or ladder step not shown.

use std::pin::pin;
use std::sync::Arc;

use futures::FutureExt as _;
use tierstore_fetch_api::budget::{Budget, Charge, Observation};
use tierstore_fetch_api::clock::ManualClock;
use tierstore_fetch_api::ids::Class;
use tierstore_fetch_api::upstream::DeviceRef;
use tierstore_format::ids::NodeId;
use tierstore_metrics::{Fetch, FetchEngineConfig, Metrics};

use super::budget_shown::{Timed, show};
use super::fetch_budget::FetchBudget;

/// A registry of the read path's families, and its fetch group.
fn registry() -> (Metrics, Arc<Fetch>) {
    let metrics = Metrics::new("test");
    let fetch = metrics
        .fetch_engine(&FetchEngineConfig { drives: Vec::new() })
        .fetch;
    (metrics, fetch)
}

/// The lines of `family` on the page, its `# HELP` and `# TYPE` left out.
fn series(metrics: &Metrics, family: &str) -> Vec<String> {
    let name = format!("tierstore_{family}");
    metrics
        .render()
        .lines()
        .filter(|l| {
            l.strip_prefix(&name)
                .is_some_and(|rest| rest.starts_with(' ') || rest.starts_with('{'))
        })
        .map(str::to_owned)
        .collect()
}

/// A charge of one part of `class` on the store.
fn charge(class: Class) -> Charge {
    Charge {
        class,
        parts: 1,
        devices: vec![DeviceRef::Hot(NodeId(0))],
        node: None,
    }
}

/// The count and the sum (seconds) of `part_permit_wait_seconds{class}`.
fn waits(fetch: &Fetch, class: Class) -> (u64, f64) {
    let cell = fetch.part_permit_wait_seconds.get(class);
    cell.map_or((0, 0.0), |h| (h.count(), h.sum()))
}

#[tokio::test]
async fn a_part_that_waits_for_its_permit_counts_the_wait_into_its_class() {
    let clock = ManualClock::new();
    clock.advance(1_000);
    let budget = Arc::new(FetchBudget::of_connections(1));
    let (_metrics, fetch) = registry();
    let timed = Timed::new(budget.clone(), Arc::new(clock.clone()), fetch.clone());
    // What is not an `acquire` goes to the budget as it is.
    assert_eq!(timed.part_size(1 << 30), budget.part_size(1 << 30));
    timed.observe(Observation::ClientsActive(3));

    // The one permit, granted at once: a wait of 0, as a prepare part.
    let held = timed.acquire(charge(Class::Prepare)).await;
    assert_eq!(waits(&fetch, Class::Prepare), (1, 0.0));

    // A demand part waits 250 ms for it.
    let mut waiting = pin!(timed.acquire(charge(Class::Demand)));
    assert!(waiting.as_mut().now_or_never().is_none());
    clock.advance(250);
    drop(held);
    let granted = waiting.await;
    assert_eq!(waits(&fetch, Class::Demand), (1, 0.25));

    // A part that gives up before its grant counts nothing.
    {
        let gave_up = pin!(timed.acquire(charge(Class::Background)));
        assert!(gave_up.now_or_never().is_none());
    }
    clock.advance(1_000);
    assert_eq!(waits(&fetch, Class::Background), (0, 0.0));
    assert_eq!(waits(&fetch, Class::Demand), (1, 0.25));
    drop(granted);
}

#[tokio::test]
async fn the_gauges_of_the_budget_are_its_state() {
    let budget = FetchBudget::of_connections(4);
    let one = budget.acquire(charge(Class::Demand)).await;
    let (metrics, fetch) = registry();
    show(&fetch, &budget);

    assert_eq!(
        series(&metrics, "budget_ceiling_parts"),
        ["tierstore_budget_ceiling_parts 4"]
    );
    assert_eq!(
        series(&metrics, "parts_in_flight"),
        ["tierstore_parts_in_flight 1"]
    );
    assert_eq!(
        series(&metrics, "budget_ladder_step"),
        ["tierstore_budget_ladder_step 0"]
    );
    let steady = "tierstore_budget_reason{reason=\"steady\"} 1".to_owned();
    assert!(series(&metrics, "budget_reason").contains(&steady));
    drop(one);
}
