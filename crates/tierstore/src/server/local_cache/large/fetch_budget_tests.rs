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

/// A part's acquire, polled once so that it waits in the budget's queue if it is not granted at
/// once.
type Asked = futures::future::BoxFuture<'static, Permit>;

/// Asks `budget` for `parts` parts of `class`, and polls the ask once: `Err` with the ask still
/// waiting, or `Ok` with the permit granted at once.
fn ask(budget: &Arc<FetchBudget>, class: Class, parts: u32) -> Result<Permit, Asked> {
    let budget = Arc::clone(budget);
    let charge = Charge {
        parts,
        ..part(class)
    };
    let mut asked: Asked = async move { budget.acquire(charge).await }.boxed();
    (&mut asked).now_or_never().ok_or(asked)
}

/// Asks for one part of `class`, which must wait.
fn waiting(budget: &Arc<FetchBudget>, class: Class) -> Asked {
    match ask(budget, class, 1) {
        Ok(_) => panic!("a {} part was granted at once", class.header()),
        Err(asked) => asked,
    }
}

/// The labels of the asks in `asks` granted now, each polled once; those granted are taken out,
/// with their permits.
fn granted(asks: &mut Vec<(&'static str, Asked)>) -> Vec<(&'static str, Permit)> {
    let mut granted = Vec::new();
    let mut left = Vec::new();
    for (label, mut asked) in asks.drain(..) {
        match (&mut asked).now_or_never() {
            Some(permit) => granted.push((label, permit)),
            None => left.push((label, asked)),
        }
    }
    *asks = left;
    granted
}

/// Lets `held` go, and gives the label and the permit of the one ask of `asks` granted for it.
fn pass(asks: &mut Vec<(&'static str, Asked)>, held: Permit) -> (&'static str, Permit) {
    drop(held);
    let mut now = granted(asks);
    assert_eq!(now.len(), 1, "one ask granted for one permit let go");
    now.remove(0)
}

/// Asserts that with every connection taken by pack parts and prepare and background parts
/// waiting, a job's demand part takes the next connection let go, ahead of every part queued
/// before it; and that the waiting parts then take theirs, prepare before background, each in the
/// order it asked. Catches a budget that grants its connections in the order the parts asked.
#[test]
fn a_demand_part_takes_the_next_connection_ahead_of_waiting_pack_parts() {
    let budget = budget(2);
    let first = now(&*budget, Class::Prepare).unwrap();
    let _second = now(&*budget, Class::Background).unwrap();
    let mut asks: Vec<(&'static str, Asked)> = [
        ("b1", Class::Background),
        ("p1", Class::Prepare),
        ("b2", Class::Background),
        ("p2", Class::Prepare),
        ("d1", Class::Demand),
    ]
    .into_iter()
    .map(|(label, class)| (label, waiting(&budget, class)))
    .collect();
    let mut held = first;
    let mut order = Vec::new();
    for _ in 0..5 {
        let (label, permit) = pass(&mut asks, held);
        order.push(label);
        held = permit;
    }
    assert_eq!(order, ["d1", "p1", "p2", "b1", "b2"]);
    assert_eq!(budget.in_flight(), 2);
}

/// Asserts that prepare and background parts are not starved while demand parts keep coming at a
/// bounded rate, one for every two connections let go: every waiting pack part takes a
/// connection, prepare first, between the demand parts.
#[test]
fn pack_parts_all_take_a_connection_while_demand_parts_keep_coming() {
    let budget = budget(1);
    let mut held = now(&*budget, Class::Prepare).unwrap();
    let mut asks: Vec<(&'static str, Asked)> = [
        ("p1", Class::Prepare),
        ("p2", Class::Prepare),
        ("b1", Class::Background),
        ("b2", Class::Background),
    ]
    .into_iter()
    .map(|(label, class)| (label, waiting(&budget, class)))
    .collect();
    let coming = ["d0", "d2", "d4", "d6"];
    let mut order = Vec::new();
    for round in 0..8 {
        if round % 2 == 0 {
            asks.push((coming[round / 2], waiting(&budget, Class::Demand)));
        }
        let (label, permit) = pass(&mut asks, held);
        order.push(label);
        held = permit;
    }
    assert_eq!(order, ["d0", "p1", "d2", "p2", "d4", "b1", "d6", "b2"]);
    assert!(asks.is_empty());
}

/// Asserts that an ask dropped while it waits leaves the queue, and that one dropped after a
/// connection was granted to it, before it was polled again, gives the connection on to the next
/// waiting ask: nothing is lost, and once every permit is dropped none is in flight.
#[test]
fn an_ask_dropped_while_waiting_or_once_granted_passes_nothing_by() {
    let budget = budget(1);
    let held = now(&*budget, Class::Prepare).unwrap();
    let gone = waiting(&budget, Class::Demand);
    let handed = waiting(&budget, Class::Demand);
    let mut asks = vec![("p1", waiting(&budget, Class::Prepare))];
    drop(gone);
    // The connection goes to `handed`, which is dropped before it is polled again.
    drop(held);
    drop(handed);
    let mut now = granted(&mut asks);
    assert_eq!(now.len(), 1);
    let (label, permit) = now.remove(0);
    assert_eq!((label, budget.in_flight()), ("p1", 1));
    drop(permit);
    assert_eq!(budget.in_flight(), 0);
}

/// Asserts that a waiting charge of several parts that does not fit the connections let go so far
/// holds the ones let go for itself, so that a later part of a worse class does not pass it, and
/// takes them once enough are let go; a demand part asked before still goes first.
#[test]
fn a_waiting_charge_of_several_parts_is_not_passed_by_a_worse_class() {
    let budget = budget(3);
    let mut held: Vec<Permit> = (0..3)
        .filter_map(|_| now(&*budget, Class::Prepare))
        .collect();
    let mut asks = vec![("two", ask(&budget, Class::Prepare, 2).unwrap_err())];
    asks.push(("d1", waiting(&budget, Class::Demand)));
    let (label, _d1) = pass(&mut asks, held.pop().unwrap());
    assert_eq!(label, "d1");
    drop(held.pop());
    asks.push(("b1", waiting(&budget, Class::Background)));
    assert!(granted(&mut asks).is_empty(), "one free, two needed");
    let (label, _two) = pass(&mut asks, held.pop().unwrap());
    assert_eq!(label, "two");
    assert_eq!(budget.in_flight(), 3);
    assert_eq!(asks.len(), 1, "b1 waits");
}
