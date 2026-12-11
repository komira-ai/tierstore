//! The budget of the fetch engine over an S3 cold store ([`fetch_budget::of`]): the parts it lets
//! the engine send at once, whatever the store answered before. Counts only: a part that would
//! wait is one whose acquire is not ready, and the budget reads no clock.

use std::sync::Arc;

use futures::FutureExt as _;
use tierstore_fetch_api::budget::{Budget, Charge, Observation, Outcome, Permit};
use tierstore_fetch_api::ids::Class;
use tierstore_fetch_api::upstream::DriveSignals;
use tierstore_limits::{Manager, Resource};

use super::fetch_budget::{self, FetchBudget};
use super::upstream::STORE;

/// The connections to the store the process's budget allows in the tests.
const CONNECTIONS: u64 = 64;

/// The engine's budget over a process whose `s3_connections` budget is `connections`.
fn budget(connections: u64) -> Arc<FetchBudget> {
    let limits = Manager::builder()
        .budget(Resource::S3Connections, connections, "test")
        .build();
    Arc::new(fetch_budget::of(&limits))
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

/// Has the store answer `503 Slow Down` twenty times, slowly: what drove the drive budget of a
/// node to its floor.
fn slowed(budget: &dyn Budget) {
    for _ in 0..20 {
        budget.observe(Observation::Response {
            device: STORE,
            size_class: 0,
            first_byte_ms: Some(5_000),
            signals: DriveSignals::default(),
            outcome: Outcome::Busy,
        });
    }
}

/// Asserts that eight preparations' reads of their tree lists, sent after the store answered
/// `503` many times, all go out at once: a demand part, a prepare part and a background part each
/// granted at once, with no pacing between them, as long as connections are free. Catches a budget
/// that holds the store to one part at a time, paced, and gives a prepare part none, once one slow
/// spell drove it to its floor.
#[test]
fn eight_list_reads_after_a_slow_store_all_go_out_at_once() {
    let budget = budget(CONNECTIONS);
    slowed(&*budget);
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
    let budget = budget(8);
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
/// whole connection budget at its next request: 64 parts at once after the last `503`, and the
/// 65th waits. Catches a ceiling frozen at its floor on a quiet node, which only climbs back on
/// parts that finish.
#[test]
fn an_idle_node_has_its_whole_connection_budget_at_its_next_request() {
    let budget = budget(CONNECTIONS);
    slowed(&*budget);
    let granted: Vec<Permit> = (0..CONNECTIONS)
        .filter_map(|_| now(&*budget, Class::Demand))
        .collect();
    assert_eq!(granted.len(), 64);
    assert!(now(&*budget, Class::Demand).is_none());
}

/// Asserts the gauges' numbers: the ceiling is the connections and never moves, and the parts in
/// flight are the permits held, one fewer when one is dropped; and that a process whose budget
/// says no connection still sends one part at a time. Catches a budget of zero that grants nothing
/// and so stops every fill.
#[test]
fn the_ceiling_is_the_connections_and_at_least_one() {
    let budget = budget(3);
    let held: Vec<Permit> = (0..2)
        .filter_map(|_| now(&*budget, Class::Demand))
        .collect();
    assert_eq!((budget.ceiling(), budget.in_flight()), (3, 2));
    drop(held);
    assert_eq!((budget.ceiling(), budget.in_flight()), (3, 0));
    let none = FetchBudget::of_connections(0);
    let one = now(&none, Class::Background);
    assert_eq!((none.ceiling(), none.in_flight()), (1, 1));
    assert!(now(&none, Class::Demand).is_none());
    drop(one);
    assert!(now(&none, Class::Demand).is_some());
}

/// Asserts that a degraded read charged more parts than there are connections is granted the
/// whole budget rather than never, and holds every connection until it ends. Catches a charge that
/// waits forever for permits the budget does not have.
#[test]
fn a_charge_of_more_parts_than_connections_takes_them_all() {
    let budget = budget(4);
    let charge = Charge {
        parts: 6,
        ..part(Class::Demand)
    };
    let all = budget.acquire(charge).now_or_never();
    assert!(all.is_some());
    assert_eq!(budget.in_flight(), 4);
    assert!(now(&*budget, Class::Demand).is_none());
    drop(all);
    assert_eq!(budget.in_flight(), 0);
}

/// Asserts the part size of a pack of each size class (4.4): 32 MiB up to 512 MiB, 64 MiB above,
/// at the edges of the classes; and that it is the same after the store answered `503`. Catches a
/// part size that a slow spell halves.
#[test]
fn the_part_size_is_the_designs_for_the_packs_size_class() {
    const MIB: u64 = 1 << 20;
    let budget = budget(CONNECTIONS);
    let sizes = [
        1,
        32 * MIB,
        32 * MIB + 1,
        512 * MIB,
        512 * MIB + 1,
        4096 * MIB,
    ];
    let parts: Vec<u64> = sizes.iter().map(|size| budget.part_size(*size)).collect();
    let expected = [32 * MIB, 32 * MIB, 32 * MIB, 32 * MIB, 64 * MIB, 64 * MIB];
    assert_eq!(parts, expected);
    slowed(&*budget);
    assert_eq!(budget.part_size(4096 * MIB), 64 * MIB);
}
