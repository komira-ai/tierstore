//! The budget of the fetch engine over an S3 cold store ([`fetch_budget::of`]): the parts it lets
//! the engine send at once, whatever the store answered before. Counts only: the clock is the
//! test's, and a part that would wait is one whose acquire is not ready.

use std::sync::Arc;

use futures::FutureExt as _;
use tierstore_fetch::timer::ManualTimer;
use tierstore_fetch_api::budget::{Budget, Charge, Observation, Outcome, Permit};
use tierstore_fetch_api::clock::ManualClock;
use tierstore_fetch_api::ids::Class;
use tierstore_fetch_api::upstream::DriveSignals;
use tierstore_limits::{Manager, Resource};

use super::fetch_budget;
use super::upstream::STORE;

/// The connections to the store the process's budget allows in the tests.
const CONNECTIONS: u64 = 64;

/// The engine's budget over a process whose `s3_connections` budget is `connections`, and the
/// clock it reads.
fn budget(connections: u64) -> (Arc<dyn Budget>, ManualClock) {
    let limits = Manager::builder()
        .budget(Resource::S3Connections, connections, "test")
        .build();
    let timer = ManualTimer::new(ManualClock::new());
    let clock = timer.clock().clone();
    let budget: Arc<dyn Budget> = Arc::new(fetch_budget::of(&limits, Arc::new(timer)).unwrap());
    (budget, clock)
}

/// One part of `class` from the store, as the engine charges it.
fn part(class: Class) -> Charge {
    Charge {
        class,
        parts: 1,
        devices: vec![STORE],
        node: None,
    }
}

/// The permit of a part of `class`, if the budget grants it now: `None` for a part that would
/// wait.
fn now(budget: &dyn Budget, class: Class) -> Option<Permit> {
    budget.acquire(part(class)).now_or_never()
}

/// Has the store answer `503 Slow Down` twenty times, a cooldown apart: what drove the budget of
/// a node to its floor.
fn slowed(budget: &dyn Budget, clock: &ManualClock) {
    for _ in 0..20 {
        budget.observe(Observation::Response {
            device: STORE,
            size_class: 0,
            first_byte_ms: Some(5_000),
            signals: DriveSignals::default(),
            outcome: Outcome::Busy,
        });
        clock.advance(3_001);
    }
}

/// Asserts that eight preparations' reads of their tree lists, sent after the store answered
/// `503` many times, all go out at once: a demand part, a prepare part and a background part each
/// granted at once, with no pacing between them, as long as connections are free. Catches a budget
/// that holds the store to one part at a time, paced, and gives a prepare part none, once one slow
/// spell drove it to its floor.
#[test]
fn eight_list_reads_after_a_slow_store_all_go_out_at_once() {
    let (budget, clock) = budget(CONNECTIONS);
    slowed(&*budget, &clock);
    let classes = [Class::Demand, Class::Prepare, Class::Background];
    let granted: Vec<Permit> = (0..8)
        .filter_map(|i| now(&*budget, classes[i % 3]))
        .collect();
    assert_eq!(granted.len(), 8);
}

/// Asserts that the parts in flight are bounded by the process's `s3_connections` budget, and by
/// nothing less: with 8 connections, 8 parts are granted at once and the ninth waits until one of
/// them ends, then goes out. Catches a fixed queue depth of its own in place of the connections.
#[test]
fn the_parts_in_flight_are_the_connection_budget() {
    let (budget, _clock) = budget(8);
    let mut granted: Vec<Permit> = (0..8)
        .filter_map(|_| now(&*budget, Class::Prepare))
        .collect();
    assert_eq!(granted.len(), 8);
    let mut ninth = budget.acquire(part(Class::Prepare)).boxed();
    assert!((&mut ninth).now_or_never().is_none());
    drop(granted.pop());
    assert!(ninth.now_or_never().is_some());
}

/// Asserts that a node whose store was slow earlier and that has had no traffic since gets its
/// whole connection budget at its next request: 64 parts at once, ten minutes after the last
/// `503`. Catches a ceiling frozen at its floor on a quiet node, which only climbs back on parts
/// that finish.
#[test]
fn an_idle_node_has_its_whole_connection_budget_at_its_next_request() {
    let (budget, clock) = budget(CONNECTIONS);
    slowed(&*budget, &clock);
    clock.advance(600_000);
    let granted: Vec<Permit> = (0..CONNECTIONS)
        .filter_map(|_| now(&*budget, Class::Demand))
        .collect();
    assert_eq!(granted.len(), 64);
    assert!(now(&*budget, Class::Demand).is_none());
}
