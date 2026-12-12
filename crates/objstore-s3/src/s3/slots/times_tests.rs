//! The times the pools count: each request's wait for a place, by its class and in all, its
//! answer's time by operation and outcome, and how long it held its place by operation. Tokio's
//! clock is paused and moved by the tests (`tokio::time::advance`), so every time asserted is the
//! clock's, never a machine's.

use std::time::Duration;

use super::*;
use crate::s3::{OpTimes, Outcome, REQUEST_BOUNDS, RequestOp};

/// The index in [`OpTimes::at_most`] of the bucket whose bound is `bound`.
fn bucket(bound: Duration) -> usize {
    REQUEST_BOUNDS.iter().position(|b| *b == bound).unwrap()
}

/// Asserts that a request that finds a place free counts a wait of nothing, and one that waits in
/// the queue counts the time from asking to taking the place let go (2 s on the paused clock: in
/// the bucket of 2.5 s, not in that of 1 s). Catches a wait timed from another moment than the
/// ask, and a free place that is not counted.
#[tokio::test(start_paused = true)]
async fn a_free_place_waits_nothing_and_a_queued_request_counts_its_wait() {
    let pools = pools(1, 4);
    let held = pools
        .take(0, RequestClass::Demand, only(0), Duration::ZERO)
        .await
        .unwrap();
    let free = pools.wait_times();
    assert_eq!(
        (free.count, free.sum, free.at_most[0]),
        (1, Duration::ZERO, 1)
    );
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
    tokio::time::advance(Duration::from_secs(2)).await;
    drop(held);
    let _place = waiter.await.unwrap().unwrap();
    let times = pools.wait_times();
    assert_eq!((times.count, times.sum), (2, Duration::from_secs(2)));
    let one = bucket(Duration::from_secs(1));
    let two_and_a_half = bucket(Duration::from_millis(2_500));
    assert_eq!((times.at_most[one], times.at_most[two_and_a_half]), (1, 2));
}

/// A request of `class` to endpoint 0 of `pools`, every other endpoint set aside, sent on a task
/// of its own; it is given back once it waits in the queue of its class.
async fn queued(
    pools: &Connections,
    class: RequestClass,
) -> tokio::task::JoinHandle<Result<(usize, Place), ObjectStoreError>> {
    let before = pools.counts().waiting_by_class[class.rank()];
    let task = {
        let pools = pools.clone();
        tokio::spawn(async move {
            pools
                .take(0, class, only(0), Duration::from_secs(3600))
                .await
        })
    };
    while pools.counts().waiting_by_class[class.rank()] == before {
        tokio::task::yield_now().await;
    }
    task
}

/// Asserts that requests of two classes queued behind a full pool each count their wait under
/// their own class, and are counted waiting under it while they wait: a background read queued
/// at 0 s and a metadata read queued at 1 s, the place let go at 3 s (to the metadata read, which
/// waited 2 s) and again at 7 s (to the background read, which waited 7 s: in the bucket of 10 s,
/// not in that of 5 s). The request that found the place free counts a wait of nothing under
/// demand, the class no request waited in counts nothing, and the waits of every class add up to
/// the total. Catches a wait counted under another class than its request's, or under none, and
/// a request waiting counted under another class.
#[tokio::test(start_paused = true)]
async fn each_class_counts_its_wait_and_its_waiting_under_its_own_class() {
    use RequestClass::{Background, Demand, Metadata, Prepare};
    let pools = pools(1, 4);
    let (_, held) = pools
        .take(0, Demand, only(0), Duration::ZERO)
        .await
        .unwrap();
    let background = queued(&pools, Background).await;
    tokio::time::advance(Duration::from_secs(1)).await;
    let metadata = queued(&pools, Metadata).await;
    let counts = pools.counts();
    assert_eq!((counts.waiting, counts.waiting_by_class), (2, [1, 0, 0, 1]));
    tokio::time::advance(Duration::from_secs(2)).await;
    drop(held);
    let (_, metadata_place) = metadata.await.unwrap().unwrap();
    let counts = pools.counts();
    assert_eq!((counts.waiting, counts.waiting_by_class), (1, [0, 0, 0, 1]));
    let metadata_times = pools.class_wait_times(Metadata);
    assert_eq!(
        (metadata_times.count, metadata_times.sum),
        (1, Duration::from_secs(2))
    );
    assert_eq!(pools.class_wait_times(Background), OpTimes::default());
    tokio::time::advance(Duration::from_secs(4)).await;
    drop(metadata_place);
    let _background_place = background.await.unwrap().unwrap();
    assert_eq!(pools.counts().waiting_by_class, [0; 4]);
    let background_times = pools.class_wait_times(Background);
    assert_eq!(
        (background_times.count, background_times.sum),
        (1, Duration::from_secs(7))
    );
    let (five, ten) = (
        bucket(Duration::from_secs(5)),
        bucket(Duration::from_secs(10)),
    );
    assert_eq!(
        (
            background_times.at_most[five],
            background_times.at_most[ten]
        ),
        (0, 1)
    );
    let demand = pools.class_wait_times(Demand);
    assert_eq!(
        (demand.count, demand.sum, demand.at_most[0]),
        (1, Duration::ZERO, 1)
    );
    assert_eq!(pools.class_wait_times(Prepare), OpTimes::default());
    let total = pools.wait_times();
    assert_eq!((total.count, total.sum), (3, Duration::from_secs(9)));
    assert_eq!(
        (
            total.at_most[0],
            total.at_most[bucket(Duration::from_millis(2_500))]
        ),
        (1, 2)
    );
    assert_eq!(total.at_most[ten], 3);
}

/// Asserts that a request that finds every place of its endpoint taken and takes a free place of
/// another endpoint counts its wait of nothing under its own class.
#[tokio::test(start_paused = true)]
async fn a_request_sent_to_another_endpoint_counts_its_wait_under_its_class() {
    let pools = pools(1, 4);
    let _held = pools
        .take(0, RequestClass::Demand, only(0), Duration::ZERO)
        .await
        .unwrap();
    let (at, _place) = pools
        .take(
            0,
            RequestClass::Prepare,
            || vec![false, false],
            Duration::ZERO,
        )
        .await
        .unwrap();
    assert_eq!(at, 1);
    let prepare = pools.class_wait_times(RequestClass::Prepare);
    assert_eq!((prepare.count, prepare.sum), (1, Duration::ZERO));
    assert_eq!(pools.class_wait_times(RequestClass::Demand).count, 1);
    assert_eq!(pools.wait_times().count, 2);
}

/// Asserts that a request refused for a full queue, and one that waited its limit, take no place
/// and count no wait: only the request that holds the place is counted.
#[tokio::test(start_paused = true)]
async fn a_refused_request_counts_no_wait() {
    let full = pools(1, 0);
    let _held = full
        .take(0, RequestClass::Demand, only(0), Duration::ZERO)
        .await
        .unwrap();
    let refused = full
        .take(0, RequestClass::Demand, only(0), Duration::from_secs(3600))
        .await;
    assert!(refused.is_err());
    assert_eq!(full.wait_times().count, 1);
    assert_eq!(full.class_wait_times(RequestClass::Demand).count, 1);
    assert_eq!(full.counts().waiting_by_class, [0; 4]);
    let short = pools(1, 4);
    let _held = short
        .take(0, RequestClass::Demand, only(0), Duration::ZERO)
        .await
        .unwrap();
    let waited_out = short
        .take(
            0,
            RequestClass::Demand,
            only(0),
            Duration::from_millis(1500),
        )
        .await;
    assert!(waited_out.is_err());
    assert_eq!(short.wait_times().count, 1);
    assert_eq!(short.class_wait_times(RequestClass::Demand).count, 1);
    assert_eq!(short.counts().waiting_by_class, [0; 4]);
}

/// Asserts that a place counts the time it was held under the operation it was first told, once
/// its last clone is let go (30 s on the paused clock), and not while a clone still holds it; and
/// that a place never told an operation counts nothing. Catches a held time counted at every
/// clone's drop, or before the place is let go.
#[tokio::test(start_paused = true)]
async fn a_place_counts_its_held_time_under_its_operation_once_let_go() {
    let pools = pools(2, 0);
    let (_, place) = pools
        .take(0, RequestClass::Demand, only(0), Duration::ZERO)
        .await
        .unwrap();
    place.serves(RequestOp::Get);
    place.serves(RequestOp::Head);
    let clone = place.clone();
    tokio::time::advance(Duration::from_secs(30)).await;
    drop(place);
    assert_eq!(pools.held_times(RequestOp::Get), OpTimes::default());
    drop(clone);
    let get = pools.held_times(RequestOp::Get);
    assert_eq!((get.count, get.sum), (1, Duration::from_secs(30)));
    let (_, untold) = pools
        .take(1, RequestClass::Demand, only(1), Duration::ZERO)
        .await
        .unwrap();
    drop(untold);
    for op in RequestOp::ALL
        .into_iter()
        .filter(|op| *op != RequestOp::Get)
    {
        assert_eq!(pools.held_times(op), OpTimes::default(), "{op:?}");
    }
}

/// Asserts that each answer is counted under its operation and its outcome alone: a HEAD's 4xx, a
/// GET's 2xx and a GET that failed past every bound (counted in the total, in no bucket).
#[test]
fn each_answer_is_counted_under_its_operation_and_outcome() {
    let pools = pools(1, 0);
    let past = REQUEST_BOUNDS[REQUEST_BOUNDS.len() - 1] + Duration::from_nanos(1);
    pools.answered(
        RequestOp::Head,
        Outcome::ClientError,
        Duration::from_millis(5),
    );
    pools.answered(RequestOp::Get, Outcome::Success, Duration::from_secs(3));
    pools.answered(RequestOp::Get, Outcome::Failed, past);
    let head = pools.answer_times(RequestOp::Head, Outcome::ClientError);
    assert_eq!(
        (head.count, head.at_most[bucket(Duration::from_millis(5))]),
        (1, 1)
    );
    let get = pools.answer_times(RequestOp::Get, Outcome::Success);
    assert_eq!((get.count, get.sum), (1, Duration::from_secs(3)));
    let failed = pools.answer_times(RequestOp::Get, Outcome::Failed);
    assert_eq!(
        (failed.count, failed.at_most),
        (1, [0; REQUEST_BOUNDS.len()])
    );
    for op in RequestOp::ALL {
        for outcome in Outcome::ALL {
            let counted = matches!(
                (op, outcome),
                (RequestOp::Head, Outcome::ClientError)
                    | (RequestOp::Get, Outcome::Success | Outcome::Failed)
            );
            if !counted {
                assert_eq!(pools.answer_times(op, outcome), OpTimes::default());
            }
        }
    }
}
