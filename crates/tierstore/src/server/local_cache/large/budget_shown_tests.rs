//! The read path's budget on `/metricz` ([`budget_shown`](super::budget_shown)): the wait of each
//! part for its permits, by class, and the gauges of the budget's levels and devices.
//!
//! Catches: a permit wait not counted, counted under another class, timed from the grant rather
//! than the ask, or counted for an `acquire` dropped before its grant; a device's permits or
//! ladder step not shown, shown under another device's label, or a hot device labelled as a
//! drive; the ceiling's ladder step not shown; an observation or a part size not passed to the
//! budget.

use std::collections::BTreeMap;
use std::pin::pin;
use std::sync::Arc;

use futures::FutureExt as _;
use tierstore_budget::{
    BudgetConfig, ClientBudget, DeviceView, DriveStep, LevelStep, Quantities, Snapshot, Topology,
};
use tierstore_fetch::timer::ManualTimer;
use tierstore_fetch_api::budget::{Budget, Charge, Observation};
use tierstore_fetch_api::clock::ManualClock;
use tierstore_fetch_api::ids::Class;
use tierstore_fetch_api::upstream::DeviceRef;
use tierstore_format::ids::{DriveId, NodeId};
use tierstore_metrics::labels::BudgetReason;
use tierstore_metrics::{Fetch, FetchEngineConfig, Metrics};

use super::budget_shown::{Timed, show};

/// The store's one device, as the read path's budget names it.
const STORE: DeviceRef = DeviceRef::Hot(NodeId(0));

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
        devices: vec![STORE],
        node: None,
    }
}

/// The count and the sum (seconds) of `part_permit_wait_seconds{class}`.
fn waits(fetch: &Fetch, class: Class) -> (u64, f64) {
    let cell = fetch.part_permit_wait_seconds.get(class);
    cell.map_or((0, 0.0), |h| (h.count(), h.sum()))
}

#[tokio::test]
async fn a_part_that_waits_for_its_permits_counts_the_wait_into_its_class() {
    let clock = ManualClock::new();
    let timer = Arc::new(ManualTimer::new(clock.clone()));
    let topology = Topology {
        cold_drives: 0,
        hot_devices: 1,
        clients: 1,
        drive_streams: 1,
        hot_queue_depth: 1,
    };
    let budget = ClientBudget::new(BudgetConfig::new(topology), timer.clone()).unwrap();
    let (_metrics, fetch) = registry();
    let timed = Timed::new(budget.clone(), timer, fetch.clone());
    // What is not an `acquire` goes to the budget as it is.
    assert_eq!(timed.part_size(1 << 30), budget.part_size(1 << 30));
    timed.observe(Observation::ClientsActive(3));
    assert_eq!(budget.snapshot().quantities.clients_active, 3);

    // The store's one permit, granted at once: a wait of 0, as a prepare part.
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

#[test]
fn the_gauges_of_the_budget_are_its_snapshot() {
    let drive = DriveId([7; 16]);
    let view = |permits, step| DeviceView {
        permits,
        max: 8,
        in_flight: 0,
        demand_waiting: 0,
        pace_ms: 0,
        decrease: true,
        step,
    };
    let topology = Topology {
        cold_drives: 0,
        hot_devices: 1,
        clients: 1,
        drive_streams: 1,
        hot_queue_depth: 8,
    };
    let snapshot = Snapshot {
        quantities: Quantities::compute(&BudgetConfig::new(topology), 1, 1 << 20),
        ceiling: 2,
        parts_in_flight: 1,
        ceiling_step: LevelStep::FewerParts,
        part_steps: 0,
        reason: BudgetReason::DriveFirstByte,
        nodes: BTreeMap::new(),
        devices: BTreeMap::from([
            (STORE, view(6, DriveStep::Permits)),
            (
                DeviceRef::Drive(NodeId(3), drive),
                view(1, DriveStep::Pacing),
            ),
        ]),
    };
    let (metrics, fetch) = registry();
    show(&fetch, &snapshot);

    let drive = drive.to_string();
    assert_eq!(
        series(&metrics, "drive_permits"),
        [
            "tierstore_drive_permits{drive=\"hot-0\"} 6".to_owned(),
            format!("tierstore_drive_permits{{drive=\"{drive}\"}} 1"),
        ]
    );
    assert_eq!(
        series(&metrics, "drive_decrease_state"),
        [
            "tierstore_drive_decrease_state{drive=\"hot-0\"} 1".to_owned(),
            format!("tierstore_drive_decrease_state{{drive=\"{drive}\"}} 2"),
        ]
    );
    assert_eq!(
        series(&metrics, "budget_ladder_step"),
        ["tierstore_budget_ladder_step 1"]
    );
    assert_eq!(
        series(&metrics, "budget_ceiling_parts"),
        ["tierstore_budget_ceiling_parts 2"]
    );
    assert_eq!(
        series(&metrics, "parts_in_flight"),
        ["tierstore_parts_in_flight 1"]
    );
}
