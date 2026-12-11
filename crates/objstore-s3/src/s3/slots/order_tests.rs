//! The order of the queue by class (`class.rs`): a place let go goes to the waiting request of
//! the best class, the oldest of that class first, and a full queue gives the place of its newest
//! request of the worst class to a request of a better one. Every test holds every place of the
//! endpoint, queues its requests one at a time (each counted in the queue before the next is
//! sent), and lets places go one at a time: the order of events decides, never a clock.
//! Tokio's clock is paused, and no wait reaches its limit (an hour).

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::task::JoinHandle;

use super::*;
use crate::s3::RequestClass::{Background, Demand, Metadata, Prepare};

/// A wait no test reaches.
const HOUR: Duration = Duration::from_secs(3600);

/// What a queued request got: its label, and the endpoint and place it took or its error.
type Got = (&'static str, Result<(usize, Place), ObjectStoreError>);

/// The requests of a test, each sent on a task of its own, and what they got, in the order they
/// got it.
struct Line {
    pools: Connections,
    sent: UnboundedSender<Got>,
    got: UnboundedReceiver<Got>,
    queued: usize,
}

impl Line {
    fn new(pools: &Connections) -> Self {
        let (sent, got) = unbounded_channel();
        Self {
            pools: pools.clone(),
            sent,
            got,
            queued: pools.counts().waiting,
        }
    }

    /// Sends a request of `class` labelled `label` to endpoint 0 with every other endpoint set
    /// aside, and waits until it is in the queue (or was refused: then it is in what was got).
    async fn queue(&mut self, label: &'static str, class: RequestClass) -> JoinHandle<()> {
        self.queue_to(label, class, 0, only(0)).await
    }

    /// As [`Line::queue`], to endpoint `index` with the endpoints `aside` gives set aside.
    async fn queue_to(
        &mut self,
        label: &'static str,
        class: RequestClass,
        index: usize,
        aside: impl FnOnce() -> Vec<bool> + Send + 'static,
    ) -> JoinHandle<()> {
        let (pools, sent) = (self.pools.clone(), self.sent.clone());
        let before = self.pools.counts();
        let task = tokio::spawn(async move {
            let got = pools.take(index, class, aside, HOUR).await;
            let _ = sent.send((label, got));
        });
        // In the queue, or refused, or (it outranked another) the other one refused.
        while self.pools.counts() == before {
            tokio::task::yield_now().await;
        }
        self.queued = self.pools.counts().waiting;
        task
    }

    /// The next request that got a place or an error.
    async fn next(&mut self) -> Got {
        self.got.recv().await.expect("a request got something")
    }

    /// The labels of the next `n` requests to get a place, each place let go once the next is
    /// asked for: so each place let go is taken by the next waiting request. The last place is
    /// given back, still held.
    async fn order(&mut self, first: Place, n: usize) -> (Vec<&'static str>, Place) {
        let mut held = first;
        let mut order = Vec::new();
        for _ in 0..n {
            drop(held);
            let (label, got) = self.next().await;
            order.push(label);
            held = got.unwrap_or_else(|e| panic!("{label}: {e}")).1;
        }
        (order, held)
    }
}

/// A place of endpoint 0 of `pools`, taken as `class`.
async fn hold(pools: &Connections, class: RequestClass) -> Place {
    pools.take(0, class, only(0), HOUR).await.unwrap().1
}

/// Asserts that a tree's metadata read sent after enough prepare requests to hold every place of
/// the endpoint and fill the queue is not refused: the newest prepare request gives its place in
/// the queue to it, refused `Outranked` by its exact text and counted as a queue-full refusal;
/// and the metadata read takes the next place let go, before any prepare request queued before
/// it.
#[tokio::test(start_paused = true)]
async fn a_metadata_read_after_a_full_queue_of_prepare_requests_is_not_refused_and_goes_first() {
    let pools = pools(2, 4);
    let first = hold(&pools, Prepare).await;
    let _second = hold(&pools, Prepare).await;
    let mut line = Line::new(&pools);
    for label in ["p1", "p2", "p3", "p4"] {
        line.queue(label, Prepare).await;
    }
    assert_eq!(pools.counts().waiting, 4, "the queue is full");
    line.queue("metadata", Metadata).await;
    let (label, refused) = line.next().await;
    assert_eq!(label, "p4", "the newest prepare request gave its place");
    let refused = refused.unwrap_err();
    assert_eq!(
        text(&refused),
        "request to the store failed: not sent: s3_connections of its endpoint: budget 2, held \
         2, needed 1: 4 requests already wait for a connection to the store, and this prepare \
         request gave its place in the queue to a metadata request"
    );
    assert_eq!(
        cause(&refused),
        Some(&NoConnection::Outranked {
            class: Prepare,
            by: Metadata,
            waiting: 4,
            budget: 2,
            held: 2,
            needed: 1,
        })
    );
    let counts = pools.counts();
    assert_eq!((counts.waiting, counts.queue_full), (4, 1));
    drop(first);
    let (label, got) = line.next().await;
    assert_eq!(
        label, "metadata",
        "the place let go went to the metadata read"
    );
    let (at, _place) = got.unwrap();
    assert_eq!((at, pools.counts().waiting), (0, 3));
}

/// Asserts that each place let go goes to the waiting request of the best class, metadata, then
/// demand, then prepare, then background, the oldest of a class first, whatever order they were
/// queued in.
#[tokio::test(start_paused = true)]
async fn a_place_let_go_goes_to_the_best_class_waiting_then_the_oldest_of_it() {
    let pools = pools(1, 8);
    let held = hold(&pools, Background).await;
    let mut line = Line::new(&pools);
    for (label, class) in [
        ("b1", Background),
        ("p1", Prepare),
        ("b2", Background),
        ("d1", Demand),
        ("p2", Prepare),
        ("d2", Demand),
        ("m1", Metadata),
    ] {
        line.queue(label, class).await;
    }
    assert_eq!(line.queued, 7);
    let (order, _last) = line.order(held, 7).await;
    assert_eq!(order, ["m1", "d1", "d2", "p1", "p2", "b1", "b2"]);
    assert_eq!(pools.counts().waiting, 0);
}

/// Asserts that the prepare requests queued before a metadata read all get a place once it has
/// had its own, in the order they were queued, none refused; and that the endpoint and the queue
/// are empty after, so a prepare request then takes a place at once.
#[tokio::test(start_paused = true)]
async fn the_prepare_requests_behind_a_metadata_read_all_get_a_place_after_it() {
    let pools = pools(1, 8);
    let held = hold(&pools, Prepare).await;
    let mut line = Line::new(&pools);
    for label in ["p1", "p2", "p3", "p4"] {
        line.queue(label, Prepare).await;
    }
    line.queue("metadata", Metadata).await;
    let (order, last) = line.order(held, 5).await;
    assert_eq!(order, ["metadata", "p1", "p2", "p3", "p4"]);
    let counts = pools.counts();
    assert_eq!(
        (counts.waiting, counts.in_use[0].1, counts.queue_full),
        (0, 1, 0),
        "the last place is still held, nothing waits, nothing was refused"
    );
    drop(last);
    assert_eq!(pools.counts().in_use[0].1, 0);
    let _at_once = pools
        .take(0, Prepare, only(0), Duration::ZERO)
        .await
        .unwrap();
}

/// Asserts that a full queue refuses at once, `QueueFull`, a request of a class no better than
/// every class waiting: a metadata read when only metadata reads wait, and a background request
/// when prepare requests wait; no waiting request is refused for it.
#[tokio::test(start_paused = true)]
async fn a_full_queue_refuses_a_request_no_better_than_every_class_waiting() {
    let pools = pools(1, 2);
    let _held = hold(&pools, Metadata).await;
    let mut line = Line::new(&pools);
    line.queue("m1", Metadata).await;
    line.queue("m2", Metadata).await;
    let refused = pools.take(0, Metadata, only(0), HOUR).await.unwrap_err();
    assert_eq!(
        cause(&refused),
        Some(&NoConnection::QueueFull {
            waiting: 2,
            budget: 1,
            held: 1,
            needed: 1
        })
    );
    let counts = pools.counts();
    assert_eq!((counts.waiting, counts.queue_full), (2, 1));

    let pools = super::pools(1, 1);
    let _held = hold(&pools, Prepare).await;
    let mut line = Line::new(&pools);
    line.queue("p1", Prepare).await;
    let refused = pools.take(0, Background, only(0), HOUR).await.unwrap_err();
    assert!(
        matches!(cause(&refused), Some(NoConnection::QueueFull { .. })),
        "{refused}"
    );
    assert_eq!(pools.counts().waiting, 1, "the prepare request still waits");
}

/// Asserts that a place let go on another endpoint goes to a metadata read that may take it (that
/// endpoint was not set aside when it queued), before a prepare request waiting for that
/// endpoint's own places, and that the metadata read is told which endpoint it took.
#[tokio::test(start_paused = true)]
async fn a_place_of_another_endpoint_goes_to_a_better_class_that_may_take_it() {
    let pools = pools(1, 4);
    let in_turn = || vec![false, false];
    let (_, own) = pools.take(0, Prepare, in_turn, HOUR).await.unwrap();
    let (at, other) = pools.take(0, Prepare, in_turn, HOUR).await.unwrap();
    assert_eq!(at, 1);
    let mut line = Line::new(&pools);
    line.queue_to("p1", Prepare, 1, only(1)).await;
    line.queue_to("metadata", Metadata, 0, in_turn).await;
    drop(other);
    let (label, got) = line.next().await;
    assert_eq!(label, "metadata");
    let (at, _place) = got.unwrap();
    assert_eq!(at, 1, "the place of the other endpoint");
    drop(own);
    // Endpoint 0's place is not one the prepare request of endpoint 1 may take (endpoint 0 was set
    // aside for it): it stays free.
    tokio::task::yield_now().await;
    let counts = pools.counts();
    assert_eq!(
        (counts.waiting, counts.in_use[0].1, counts.in_use[1].1),
        (1, 0, 1)
    );
}

/// Asserts that a waiting request whose task is dropped leaves the queue, and that one dropped
/// after a place was handed to it, before it took it, hands the place on to the next waiting
/// request; nothing is lost either way.
#[tokio::test(start_paused = true)]
async fn a_request_dropped_while_waiting_or_once_handed_a_place_passes_nothing_by() {
    let pools = pools(1, 4);
    let held = hold(&pools, Prepare).await;
    let mut line = Line::new(&pools);
    let gone = line.queue("gone", Metadata).await;
    let handed = line.queue("handed", Demand).await;
    line.queue("p1", Prepare).await;
    gone.abort();
    while pools.counts().waiting != 2 {
        tokio::task::yield_now().await;
    }
    // The place goes to "handed", which is dropped before it runs again.
    drop(held);
    handed.abort();
    let (label, got) = line.next().await;
    assert_eq!(label, "p1");
    let (_, place) = got.unwrap();
    let counts = pools.counts();
    assert_eq!((counts.waiting, counts.in_use[0].1), (0, 1));
    drop(place);
    assert_eq!(pools.counts().in_use[0].1, 0);
}
