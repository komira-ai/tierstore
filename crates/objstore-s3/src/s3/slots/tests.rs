use std::time::Duration;

use super::*;

fn pools(per_endpoint: usize, most_waiting: usize) -> Connections {
    let endpoints = vec!["http://a:1".to_owned(), "http://b:2".to_owned()];
    Connections::new(endpoints, per_endpoint, most_waiting)
}

/// For a request to endpoint `index` of [`pools`]: every other endpoint set aside, so the request
/// takes a place of its own endpoint or waits for one.
fn only(index: usize) -> impl FnOnce() -> Vec<bool> {
    move || (0..2).map(|at| at != index).collect()
}

/// The text of a request's error, its cause the `NoConnection` of `error`.
fn text(error: &ObjectStoreError) -> String {
    error.to_string()
}

/// The `NoConnection` a request's `error` carries, if it has one.
fn cause(error: &ObjectStoreError) -> Option<&NoConnection> {
    let ObjectStoreError::Transport(cause) = error else {
        panic!("{error:?}");
    };
    cause.downcast_ref::<NoConnection>()
}

/// Asserts that an endpoint's places are taken at once while one is free, that each is let go
/// when the last clone of its place is dropped, and that the counts say so, per endpoint.
#[tokio::test]
async fn places_are_taken_at_once_while_free_and_let_go_with_their_last_clone() {
    let pools = pools(2, 0);
    let first = pools
        .take(0, RequestClass::Demand, only(0), Duration::ZERO)
        .await
        .unwrap();
    let second = pools
        .take(0, RequestClass::Demand, only(0), Duration::ZERO)
        .await
        .unwrap();
    let other = pools
        .take(1, RequestClass::Demand, only(1), Duration::ZERO)
        .await
        .unwrap();
    let held = pools.counts();
    assert_eq!(
        held,
        ConnectionCounts {
            per_endpoint: 2,
            in_use: vec![("http://a:1".to_owned(), 2), ("http://b:2".to_owned(), 1)],
            waiting: 0,
            waiting_by_class: [0; 4],
            waiting_limit: 0,
            queue_full: 0,
            waited_out: 0,
        }
    );
    let clone = first.clone();
    drop(first);
    assert_eq!(
        pools.counts().in_use[0].1,
        2,
        "a clone still holds the place"
    );
    drop((clone, second, other));
    assert_eq!(
        pools.counts().in_use,
        vec![("http://a:1".to_owned(), 0), ("http://b:2".to_owned(), 0)]
    );
}

/// Asserts that a pool of 0 places is taken as one of 1.
#[tokio::test]
async fn a_pool_of_no_places_has_one() {
    let pools = pools(0, 0);
    assert_eq!(pools.per_endpoint(), 1);
    let _held = pools
        .take(0, RequestClass::Demand, only(0), Duration::ZERO)
        .await
        .unwrap();
    assert_eq!(pools.counts().in_use[0].1, 1);
}

/// Asserts that a request finding every place taken and the queue full is refused at once with
/// `QueueFull`, by its exact text, and counted each time (three refusals: the log's power-of-two
/// test is taken both ways); the queue is left empty.
#[tokio::test]
async fn a_request_over_the_queue_is_refused_at_once_and_counted() {
    let pools = pools(1, 0);
    let _held = pools
        .take(0, RequestClass::Demand, only(0), Duration::from_secs(3600))
        .await
        .unwrap();
    for refused in 1..=3 {
        let error = pools
            .take(0, RequestClass::Demand, only(0), Duration::from_secs(3600))
            .await
            .unwrap_err();
        assert_eq!(
            text(&error),
            "request to the store failed: not sent: s3_connections of its endpoint: budget 1, held 1, needed 1: 0 demand requests already wait for a connection to the store"
        );
        assert_eq!(
            cause(&error),
            Some(&NoConnection::QueueFull {
                class: RequestClass::Demand,
                waiting: 0,
                budget: 1,
                held: 1,
                needed: 1
            })
        );
        let counts = pools.counts();
        assert_eq!((counts.queue_full, counts.waiting), (refused, 0));
    }
}

/// Asserts that a request waits in the queue while there is room, is counted there, and takes the
/// place let go; the queue then is empty again. Tokio's clock is paused and never reaches the wait's
/// limit before the place is let go: the order of events decides, not time.
#[tokio::test(start_paused = true)]
async fn a_waiting_request_takes_the_place_let_go() {
    let pools = pools(1, 1);
    let held = pools
        .take(1, RequestClass::Demand, only(1), Duration::ZERO)
        .await
        .unwrap();
    let waiter = {
        let pools = pools.clone();
        tokio::spawn(async move {
            pools
                .take(1, RequestClass::Demand, only(1), Duration::from_secs(3600))
                .await
        })
    };
    while pools.counts().waiting == 0 {
        tokio::task::yield_now().await;
    }
    // The queue of one is full: a request to the same endpoint is refused, and one to an endpoint
    // with a free place takes it without queueing.
    let refused = pools
        .take(1, RequestClass::Demand, only(1), Duration::from_secs(3600))
        .await
        .unwrap_err();
    assert!(
        text(&refused).contains("1 demand requests already wait"),
        "{refused}"
    );
    let free = pools
        .take(0, RequestClass::Demand, only(0), Duration::ZERO)
        .await
        .unwrap();
    drop((free, held));
    let place = waiter.await.unwrap().unwrap();
    let counts = pools.counts();
    assert_eq!((counts.waiting, counts.in_use[1].1), (0, 1));
    drop(place);
}

/// Asserts that a request that waits its limit with no place let go fails with `WaitedOut`, by
/// its exact text, is counted, and leaves the queue; the clock is tokio's paused one, advanced
/// past the limit by the runtime once nothing else can run.
#[tokio::test(start_paused = true)]
async fn a_request_that_waits_its_limit_fails_and_is_counted() {
    let pools = pools(1, 4);
    let _held = pools
        .take(0, RequestClass::Demand, only(0), Duration::ZERO)
        .await
        .unwrap();
    let error = pools
        .take(
            0,
            RequestClass::Demand,
            only(0),
            Duration::from_millis(1500),
        )
        .await
        .unwrap_err();
    assert_eq!(
        text(&error),
        "request to the store failed: not sent: s3_connections of its endpoint: budget 1, held 1, needed 1: no connection to the store came free for this demand request in 1.5s"
    );
    let counts = pools.counts();
    assert_eq!(
        (counts.waited_out, counts.queue_full, counts.waiting),
        (1, 0, 0)
    );
}

/// Asserts the `Debug` of the pools: their counts.
#[test]
fn the_debug_of_the_pools_is_their_counts() {
    let shown = format!("{:?}", pools(3, 7));
    assert!(
        shown.starts_with("Connections { counts: ConnectionCounts { per_endpoint: 3"),
        "{shown}"
    );
}

/// Asserts that a request whose endpoint has no free place takes one of the next endpoint in turn
/// that has one, and is told which, at once and without queueing; that an endpoint set aside is
/// never taken so, the request then waiting for its own.
#[tokio::test(start_paused = true)]
async fn a_request_whose_endpoint_is_full_takes_a_free_place_of_the_next_in_turn() {
    let pools = pools(1, 4);
    let in_turn = || vec![false, false];
    let (at, own) = pools
        .take(0, RequestClass::Demand, in_turn, Duration::ZERO)
        .await
        .unwrap();
    assert_eq!(at, 0);
    let (at, other) = pools
        .take(0, RequestClass::Demand, in_turn, Duration::ZERO)
        .await
        .unwrap();
    assert_eq!(at, 1, "the next endpoint in turn, which had a place free");
    let counts = pools.counts();
    assert_eq!(
        (counts.in_use[0].1, counts.in_use[1].1, counts.waiting),
        (1, 1, 0)
    );
    drop(other);
    // The other endpoint has a place free, but is set aside: the request waits for its own.
    let waiter = {
        let pools = pools.clone();
        tokio::spawn(async move {
            pools
                .take(
                    0,
                    RequestClass::Demand,
                    || vec![false, true],
                    Duration::from_secs(3600),
                )
                .await
        })
    };
    while pools.counts().waiting == 0 {
        tokio::task::yield_now().await;
    }
    assert_eq!(pools.counts().in_use[1].1, 0);
    drop(own);
    let (at, _place) = waiter.await.unwrap().unwrap();
    assert_eq!(at, 0);
}

#[path = "order_tests.rs"]
mod order;

#[path = "limits_tests.rs"]
mod limits;

#[path = "times_tests.rs"]
mod times;
