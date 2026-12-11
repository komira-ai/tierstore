//! The order of the queue by class (`class.rs`): a place let go goes to the waiting request of
//! the best class, the oldest of that class first, and each class waits in a queue of its own
//! bound, so requests of one class never fill the queue of another. Every test holds every place
//! of the endpoint, queues its requests one at a time (each counted in the queue, or refused,
//! before the next is sent), and lets places go one at a time: the order of events decides,
//! never a clock. Tokio's clock is paused, and no wait but the one a test waits out on purpose
//! reaches its limit (an hour).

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
}

impl Line {
    fn new(pools: &Connections) -> Self {
        let (sent, got) = unbounded_channel();
        Self {
            pools: pools.clone(),
            sent,
            got,
        }
    }

    /// Sends a request of `class` labelled `label` to endpoint 0 with every other endpoint set
    /// aside, and waits until it is in the queue (or was refused: then it is in what was got).
    async fn queue(&mut self, label: &'static str, class: RequestClass) -> JoinHandle<()> {
        self.queue_to(label, class, 0).await
    }

    /// As [`Line::queue`], to endpoint `index` with every other endpoint set aside.
    async fn queue_to(
        &mut self,
        label: &'static str,
        class: RequestClass,
        index: usize,
    ) -> JoinHandle<()> {
        let (pools, sent) = (self.pools.clone(), self.sent.clone());
        let before = self.pools.counts();
        let task = tokio::spawn(async move {
            let got = pools.take(index, class, only(index), HOUR).await;
            let _ = sent.send((label, got));
        });
        // In the queue (one more waits), or refused (one more refusal).
        while self.pools.counts() == before {
            tokio::task::yield_now().await;
        }
        task
    }

    /// The next request that got a place or an error.
    async fn next(&mut self) -> Got {
        self.got.recv().await.expect("a request got something")
    }

    /// Lets `held` go, and gives the label and the place of the request that took it.
    async fn pass(&mut self, held: Place) -> (&'static str, Place) {
        drop(held);
        let (label, got) = self.next().await;
        let (_, place) = got.unwrap_or_else(|e| panic!("{label}: {e}"));
        (label, place)
    }

    /// The labels of the next `n` requests to get a place, each place let go once the next is
    /// asked for: so each place let go is taken by the next waiting request. The last place is
    /// given back, still held.
    async fn order(&mut self, first: Place, n: usize) -> (Vec<&'static str>, Place) {
        let mut held = first;
        let mut order = Vec::new();
        for _ in 0..n {
            let (label, place) = self.pass(held).await;
            order.push(label);
            held = place;
        }
        (order, held)
    }
}

/// A place of endpoint `index` of `pools`, taken as `class`.
async fn hold(pools: &Connections, index: usize, class: RequestClass) -> Place {
    pools.take(index, class, only(index), HOUR).await.unwrap().1
}

/// Asserts that with every place of the endpoint held by pack reads and the queues of the
/// prepare and the background requests full, a tree's metadata read is not refused and takes
/// the next place let go, ahead of every prepare and background request queued before it; that
/// a job's demand read, queued after it, takes the place after; and that the pack reads then
/// take theirs, prepare before background, each in the order it was queued. One prepare request
/// over its class's bound is refused `QueueFull`, by its exact text, and counted; nothing else
/// is refused.
#[tokio::test(start_paused = true)]
async fn a_metadata_read_takes_the_next_place_ahead_of_full_queues_of_pack_reads() {
    let pools = pools(2, 4);
    let first = hold(&pools, 0, Prepare).await;
    let _second = hold(&pools, 0, Background).await;
    let mut line = Line::new(&pools);
    for (label, class) in [
        ("p1", Prepare),
        ("b1", Background),
        ("p2", Prepare),
        ("b2", Background),
        ("p3", Prepare),
        ("b3", Background),
        ("p4", Prepare),
        ("b4", Background),
    ] {
        line.queue(label, class).await;
    }
    line.queue("p5", Prepare).await;
    let (label, refused) = line.next().await;
    assert_eq!(label, "p5", "the prepare request over its class's bound");
    let refused = refused.unwrap_err();
    assert_eq!(
        text(&refused),
        "request to the store failed: not sent: s3_connections of its endpoint: budget 2, held \
         2, needed 1: 4 prepare requests already wait for a connection to the store"
    );
    assert_eq!(
        cause(&refused),
        Some(&NoConnection::QueueFull {
            class: Prepare,
            waiting: 4,
            budget: 2,
            held: 2,
            needed: 1,
        })
    );
    line.queue("metadata", Metadata).await;
    line.queue("demand", Demand).await;
    let counts = pools.counts();
    assert_eq!((counts.waiting, counts.queue_full), (10, 1));
    let (order, _last) = line.order(first, 10).await;
    assert_eq!(
        order,
        [
            "metadata", "demand", "p1", "p2", "p3", "p4", "b1", "b2", "b3", "b4"
        ]
    );
    let counts = pools.counts();
    assert_eq!(
        (counts.waiting, counts.queue_full, counts.waited_out),
        (0, 1, 0)
    );
}

/// Asserts that each place let go goes to the waiting request of the best class, metadata, then
/// demand, then prepare, then background, the oldest of a class first, whatever order they were
/// queued in.
#[tokio::test(start_paused = true)]
async fn a_place_let_go_goes_to_the_best_class_waiting_then_the_oldest_of_it() {
    let pools = pools(1, 8);
    let held = hold(&pools, 0, Background).await;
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
    assert_eq!(pools.counts().waiting, 7);
    let (order, _last) = line.order(held, 7).await;
    assert_eq!(order, ["m1", "d1", "d2", "p1", "p2", "b1", "b2"]);
    assert_eq!(pools.counts().waiting, 0);
}

/// Asserts that prepare and background requests are not starved while metadata and demand reads
/// keep coming at a bounded rate, one for every two places let go: each place a new one does not
/// take goes to the oldest pack read of the best class waiting, so every prepare and every
/// background request takes a place, prepare first, while the reads keep coming, none refused.
#[tokio::test(start_paused = true)]
async fn pack_reads_all_take_a_place_while_metadata_and_demand_reads_keep_coming() {
    let pools = pools(1, 8);
    let mut held = hold(&pools, 0, Prepare).await;
    let mut line = Line::new(&pools);
    for (label, class) in [
        ("p1", Prepare),
        ("p2", Prepare),
        ("p3", Prepare),
        ("b1", Background),
        ("b2", Background),
        ("b3", Background),
    ] {
        line.queue(label, class).await;
    }
    let coming: [(&'static str, RequestClass); 6] = [
        ("m0", Metadata),
        ("d2", Demand),
        ("m4", Metadata),
        ("d6", Demand),
        ("m8", Metadata),
        ("d10", Demand),
    ];
    let mut order = Vec::new();
    for round in 0..12 {
        // One new read every second place let go.
        if round % 2 == 0 {
            let (label, class) = coming[round / 2];
            line.queue(label, class).await;
        }
        let (label, place) = line.pass(held).await;
        order.push(label);
        held = place;
    }
    assert_eq!(
        order,
        [
            "m0", "p1", "d2", "p2", "m4", "p3", "d6", "b1", "m8", "b2", "d10", "b3"
        ]
    );
    let counts = pools.counts();
    assert_eq!(
        (counts.waiting, counts.queue_full, counts.waited_out),
        (0, 0, 0)
    );
    drop(held);
}

/// Asserts that each class has a queue of its own bound: with one metadata read waiting and the
/// bound one, a second metadata read is refused `QueueFull` naming the class, by its exact text,
/// while a demand read still waits; and that a background request that waits its limit with no
/// place let go is refused `WaitedOut` naming its class, by its exact text.
#[tokio::test(start_paused = true)]
async fn each_class_waits_in_a_queue_of_its_own_bound_and_a_refusal_names_the_class() {
    let pools = pools(1, 1);
    let _held = hold(&pools, 0, Metadata).await;
    let mut line = Line::new(&pools);
    line.queue("m1", Metadata).await;
    let refused = pools.take(0, Metadata, only(0), HOUR).await.unwrap_err();
    assert_eq!(
        text(&refused),
        "request to the store failed: not sent: s3_connections of its endpoint: budget 1, held \
         1, needed 1: 1 metadata requests already wait for a connection to the store"
    );
    assert_eq!(
        cause(&refused),
        Some(&NoConnection::QueueFull {
            class: Metadata,
            waiting: 1,
            budget: 1,
            held: 1,
            needed: 1,
        })
    );
    line.queue("d1", Demand).await;
    let counts = pools.counts();
    assert_eq!((counts.waiting, counts.queue_full), (2, 1));
    let out = pools
        .take(0, Background, only(0), Duration::from_millis(1500))
        .await
        .unwrap_err();
    assert_eq!(
        text(&out),
        "request to the store failed: not sent: s3_connections of its endpoint: budget 1, held \
         1, needed 1: no connection to the store came free for this background request in 1.5s"
    );
    assert_eq!(
        cause(&out),
        Some(&NoConnection::WaitedOut {
            class: Background,
            waited: Duration::from_millis(1500),
            budget: 1,
            held: 1,
            needed: 1,
        })
    );
    let counts = pools.counts();
    assert_eq!((counts.waiting, counts.waited_out), (2, 1));
}

/// Asserts that a place let go goes only to a request waiting for its own endpoint: a prepare
/// request waiting for endpoint 1 takes endpoint 1's place before a metadata read waiting for
/// endpoint 0, which then takes endpoint 0's.
#[tokio::test(start_paused = true)]
async fn a_place_let_go_goes_to_a_request_waiting_for_its_own_endpoint() {
    let pools = pools(1, 4);
    let own = hold(&pools, 0, Prepare).await;
    let other = hold(&pools, 1, Prepare).await;
    let mut line = Line::new(&pools);
    line.queue_to("metadata", Metadata, 0).await;
    line.queue_to("p1", Prepare, 1).await;
    drop(other);
    let (label, got) = line.next().await;
    assert_eq!(label, "p1");
    assert_eq!(got.unwrap().0, 1, "the place of its own endpoint");
    assert_eq!(pools.counts().waiting, 1, "the metadata read still waits");
    drop(own);
    let (label, got) = line.next().await;
    assert_eq!(label, "metadata");
    assert_eq!(got.unwrap().0, 0);
    assert_eq!(pools.counts().waiting, 0);
}

/// Asserts that a waiting request whose task is dropped leaves the queue, and that one dropped
/// after a place was handed to it, before it took it, hands the place on to the next waiting
/// request; nothing is lost either way, and once the last place is let go it is free again.
#[tokio::test(start_paused = true)]
async fn a_request_dropped_while_waiting_or_once_handed_a_place_passes_nothing_by() {
    let pools = pools(1, 4);
    let held = hold(&pools, 0, Prepare).await;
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
    let _at_once = pools
        .take(0, Background, only(0), Duration::ZERO)
        .await
        .unwrap();
}

/// Asserts that a place of its endpoint let go while a request looked for one at the other
/// endpoints (here, by the call that asks which are set aside) is taken by it at once, rather
/// than left free while the request waits for one.
#[tokio::test(start_paused = true)]
async fn a_place_let_go_while_a_request_looks_elsewhere_is_taken_by_it() {
    let pools = pools(1, 4);
    let held = hold(&pools, 0, Prepare).await;
    let let_go = move || {
        drop(held);
        vec![false, true]
    };
    let (at, _place) = pools
        .take(0, Metadata, let_go, Duration::ZERO)
        .await
        .unwrap();
    assert_eq!(at, 0);
    let counts = pools.counts();
    assert_eq!(
        (counts.waiting, counts.in_use[0].1, counts.waited_out),
        (0, 1, 0)
    );
}
