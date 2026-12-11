//! The times the pools count: each request's wait for a place, its answer's time by operation and
//! outcome, and how long it held its place by operation. Tokio's clock is paused and moved by the
//! tests (`tokio::time::advance`), so every time asserted is the clock's, never a machine's.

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
