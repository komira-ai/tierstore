//! The pools as one account of a process's resource manager (feature `limits`): the refusals name
//! the budget, what is held and what was needed; the manager reads the semaphores at each export
//! and counts the waits and the refusals; and a take never takes the manager's lock.

use std::sync::mpsc;
use std::time::Duration;

use futures::FutureExt;
use tierstore_limits::{Manager, Resource};

use super::*;

/// The pools of [`pools`] reported to a manager whose budget of S3 connections is theirs.
fn reported(per_endpoint: usize, most_waiting: usize) -> (Connections, Manager) {
    let manager = Manager::builder()
        .budget(Resource::S3Connections, 2 * per_endpoint as u64, "settings")
        .build();
    let pools = pools(per_endpoint, most_waiting);
    pools.report_to(&manager);
    (pools, manager)
}

/// Asserts that a request refused because the queue is full is told the places of its endpoint
/// (the budget), those taken (held) and the one it needed, in its cause and its text, with three
/// places to an endpoint so that the budget is not a coincidence of one. Catches a refusal that
/// names only the queue's bound, as before the pools were an account.
#[tokio::test]
async fn queue_full_refusal_names_budget_held_needed() {
    let pools = pools(3, 0);
    let mut held = Vec::new();
    for _ in 0..3 {
        held.push(
            pools
                .take(0, RequestClass::Demand, only(0), Duration::ZERO)
                .await
                .unwrap(),
        );
    }
    let error = pools
        .take(0, RequestClass::Demand, only(0), Duration::ZERO)
        .await
        .unwrap_err();
    assert_eq!(
        cause(&error),
        Some(&NoConnection::QueueFull {
            class: RequestClass::Demand,
            waiting: 0,
            budget: 3,
            held: 3,
            needed: 1
        })
    );
    assert_eq!(
        text(&error),
        "request to the store failed: not sent: s3_connections of its endpoint: budget 3, held 3, needed 1: 0 demand requests already wait for a connection to the store"
    );
}

/// Asserts that a request that waited its limit is told the same three numbers as one refused at
/// the queue, in its cause and its text; tokio's paused clock passes the limit once nothing else
/// can run. Catches a wait that ran out told only how long it waited.
#[tokio::test(start_paused = true)]
async fn waited_out_refusal_names_the_same_numbers() {
    let pools = pools(2, 4);
    let _first = pools
        .take(1, RequestClass::Demand, only(1), Duration::ZERO)
        .await
        .unwrap();
    let _second = pools
        .take(1, RequestClass::Demand, only(1), Duration::ZERO)
        .await
        .unwrap();
    let error = pools
        .take(
            1,
            RequestClass::Demand,
            only(1),
            Duration::from_millis(1500),
        )
        .await
        .unwrap_err();
    assert_eq!(
        cause(&error),
        Some(&NoConnection::WaitedOut {
            class: RequestClass::Demand,
            waited: Duration::from_millis(1500),
            budget: 2,
            held: 2,
            needed: 1
        })
    );
    assert_eq!(
        text(&error),
        "request to the store failed: not sent: s3_connections of its endpoint: budget 2, held 2, needed 1: no connection to the store came free for this demand request in 1.5s"
    );
}

/// Asserts that the manager's row of S3 connections is what the semaphores hold when it is read:
/// the places taken of both endpoints, all in use, rising and falling with the places and never
/// charged by a take; and that reporting the same pools again, or through a clone, does not count
/// them twice. Catches pools read once at report time, a source per call of `report_to` (the
/// pools of two stores that share them shown twice), or held counted as unused.
#[tokio::test]
async fn s3_held_and_in_use_are_read_from_the_semaphores_at_render() {
    let (pools, manager) = reported(2, 0);
    pools.clone().report_to(&manager);
    pools.report_to(&manager);
    let row = manager.row(Resource::S3Connections);
    assert_eq!((row.budget, row.held, row.in_use), (4, 0, 0));
    let a = pools
        .take(0, RequestClass::Demand, only(0), Duration::ZERO)
        .await
        .unwrap();
    let b = pools
        .take(1, RequestClass::Demand, only(1), Duration::ZERO)
        .await
        .unwrap();
    let c = pools
        .take(1, RequestClass::Demand, only(1), Duration::ZERO)
        .await
        .unwrap();
    let row = manager.row(Resource::S3Connections);
    assert_eq!((row.held, row.in_use, row.unused), (3, 3, 0));
    let text = manager.render();
    for line in [
        "tierstore_resource_held{resource=\"s3_connections\"} 3\n",
        "tierstore_resource_in_use{resource=\"s3_connections\"} 3\n",
        "tierstore_resource_budget{resource=\"s3_connections\"} 4\n",
    ] {
        assert!(text.contains(line), "{line}\n{text}");
    }
    drop((a, b));
    let row = manager.row(Resource::S3Connections);
    assert_eq!((row.held, row.in_use, row.in_use_peak), (1, 1, 3));
    drop(c);
    assert_eq!(manager.row(Resource::S3Connections).held, 0);
}

/// Asserts that the manager counts each request that waited for a place (one that got it and one
/// that waited its limit) in `waits_total`, and each refusal (the queue full, the wait run out) in
/// `refusals_total`, beside the pools' own counts; a request that takes a place at once is in
/// neither. Catches a wait or a refusal not reported, a refused request counted as a wait, and a
/// count kept only in the pools.
#[tokio::test(start_paused = true)]
async fn waits_and_refusals_are_counted_in_the_manager() {
    let (pools, manager) = reported(1, 1);
    let held = pools
        .take(0, RequestClass::Demand, only(0), Duration::ZERO)
        .await
        .unwrap();
    let waiter = {
        let pools = pools.clone();
        tokio::spawn(async move {
            pools
                .take(0, RequestClass::Demand, only(0), Duration::from_secs(3600))
                .await
        })
    };
    while pools.counts().waiting == 0 {
        tokio::task::yield_now().await;
    }
    let full = pools
        .take(0, RequestClass::Demand, only(0), Duration::ZERO)
        .await
        .unwrap_err();
    assert!(matches!(cause(&full), Some(NoConnection::QueueFull { .. })));
    drop(held);
    let place = waiter.await.unwrap().unwrap();
    let out = pools
        .take(0, RequestClass::Demand, only(0), Duration::from_secs(1))
        .await
        .unwrap_err();
    assert!(matches!(cause(&out), Some(NoConnection::WaitedOut { .. })));
    drop(place);
    let row = manager.row(Resource::S3Connections);
    assert_eq!((row.waits, row.refusals), (2, 2));
    let counts = pools.counts();
    assert_eq!((counts.queue_full, counts.waited_out), (1, 1));
}

/// Asserts that a take never takes the manager's lock: with the lock held by another thread for
/// the whole of it, a take of a free place gets it at its first poll, and a take refused at the
/// full queue is refused at its first poll and counted; neither blocks. Catches a take that calls
/// the manager under its lock (a lease per request, a census), which would block every request of
/// the store while a sweep or a scrape holds it. A regression shows as this test hanging until the
/// test runner's own time limit ends it, as no wall-clock bound here races the take.
#[tokio::test]
async fn take_stays_lock_free_on_the_fast_path() {
    let (pools, manager) = reported(1, 0);
    let (inside, entered) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let holder = {
        let manager = manager.clone();
        std::thread::spawn(move || {
            manager.hold_lock_while(|| {
                inside.send(()).unwrap();
                released.recv().unwrap();
            });
        })
    };
    entered.recv().unwrap();
    let taken = pools
        .take(0, RequestClass::Demand, only(0), Duration::ZERO)
        .now_or_never();
    let (at, place) = taken.expect("a free place at the first poll").unwrap();
    assert_eq!(at, 0);
    let refused = pools
        .take(0, RequestClass::Demand, only(0), Duration::ZERO)
        .now_or_never();
    let error = refused.expect("refused at the first poll").unwrap_err();
    assert!(matches!(
        cause(&error),
        Some(NoConnection::QueueFull { .. })
    ));
    release.send(()).unwrap();
    holder.join().unwrap();
    assert_eq!(manager.row(Resource::S3Connections).refusals, 1);
    drop(place);
}
