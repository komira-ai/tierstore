//! The connections of a store to each of its endpoints (`s3/slots.rs`), against S3 services on
//! loopback that count the connections and requests they hold: a burst of reads far past the pool
//! of an endpoint opens no more connections to it than the pool, the rest wait in the store's
//! queue and are served as places come free, and the connections close once idle; a request past
//! the queue is refused at once, and one that waits its limit fails, neither sent; an answer whose
//! body is held holds its connection, and lets it go when dropped; the pools count each read's
//! wait, under the class of its scope and in all, its answer by outcome and the time it held its
//! place; a request whose endpoint has no place free is sent to another endpoint that has one; a
//! metadata read queued behind reads of a worse class is sent before them.
//!
//! No test reads a clock to pass or fail: each waits for the services' counts and the store's
//! own, which change at events (a request read, a place taken, a connection closed).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use objstore_s3::s3::fake::{FakeS3, Serving};
use objstore_s3::s3::{NoConnection, Outcome, RequestClass, RequestOp, S3Store, S3Tuning};
use objstore_s3::{ByteRange, Capabilities, ObjectKey, ObjectStore, ObjectStoreError};

/// How many reads a burst sends at once.
const BURST: usize = 40;

/// The places of an endpoint in these tests.
const PLACES: usize = 3;

fn caps() -> Capabilities {
    Capabilities {
        conditional_put: true,
        object_lock: false,
    }
}

fn key(n: usize) -> ObjectKey {
    ObjectKey::new(format!("held/k{n}")).unwrap()
}

fn range() -> ByteRange {
    ByteRange::new(0, 4).unwrap()
}

/// Yields until `ready` holds: for a count of the store's, which wakes no one when it changes.
async fn until(mut ready: impl FnMut() -> bool) {
    while !ready() {
        tokio::task::yield_now().await;
    }
}

/// The cause of a request that got no connection.
fn no_connection(error: &ObjectStoreError) -> Option<NoConnection> {
    match error {
        ObjectStoreError::Transport(cause) => cause.downcast_ref::<NoConnection>().copied(),
        _ => None,
    }
}

/// `count` reads of the keys `held/k0`.. of `store`, each in a task of its own.
fn reads(
    store: &Arc<S3Store>,
    count: usize,
) -> Vec<tokio::task::JoinHandle<Result<Bytes, ObjectStoreError>>> {
    (0..count)
        .map(|n| {
            let store = Arc::clone(store);
            tokio::spawn(async move { store.get_range(&key(n), range()).await })
        })
        .collect()
}

/// Asserts that 40 reads at once over two endpoints of 3 places each, while both services hold
/// every request unanswered, send 3 requests to each endpoint on 3 connections and keep the
/// other 34 waiting in the store; that once let go every read gets its answer (no such key) with
/// never more than 3 requests on an endpoint at once; and that the connections close once idle.
/// While the services hold the 6 requests, each has had 3 connections open at most.
/// Catches a client that opens a connection for each request it sends at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_burst_of_reads_opens_no_more_connections_to_an_endpoint_than_its_places_and_they_close_once_idle()
 {
    let first = FakeS3::start().await;
    let second = first.start_front().await;
    let tuning = S3Tuning {
        connections_per_endpoint: PLACES,
        requests_waiting: 1000,
        pool_idle_timeout: Duration::from_millis(1),
        ..S3Tuning::default()
    };
    let also = [second.endpoint().to_owned()];
    let store = Arc::new(S3Store::new_rotating(first.config(caps()), tuning, &also).unwrap());
    first.serve_as(Serving::Stalled {
        prefix: "held/".to_owned(),
    });
    let reads = reads(&store, BURST);
    let sent = 2 * PLACES;
    until(|| {
        let stalled = first.stalled_requests() as usize;
        stalled > sent || (stalled == sent && store.connection_counts().waiting == BURST - sent)
    })
    .await;
    assert_eq!(
        first.stalled_requests() as usize,
        sent,
        "requests that reached the services"
    );
    let counts = store.connection_counts();
    assert_eq!(
        counts.in_use,
        vec![
            (first.endpoint().to_owned(), PLACES),
            (second.endpoint().to_owned(), PLACES)
        ]
    );
    assert_eq!(
        (counts.per_endpoint, counts.waiting),
        (PLACES, BURST - sent)
    );
    assert_eq!(first.connections_open(), PLACES);
    assert_eq!(second.connections_open(), PLACES);
    assert_eq!(first.most_connections_open(), PLACES);
    assert_eq!(second.most_connections_open(), PLACES);

    first.serve_as(Serving::All);
    for read in reads {
        let answer = read.await.unwrap();
        assert!(
            matches!(answer, Err(ObjectStoreError::NotFound(_))),
            "{answer:?}"
        );
    }
    assert_eq!(first.most_requests_at_once(), PLACES);
    assert_eq!(second.most_requests_at_once(), PLACES);
    let counts = store.connection_counts();
    assert_eq!(counts.waiting, 0);
    assert!(
        counts.in_use.iter().all(|(_, used)| *used == 0),
        "{counts:?}"
    );
    assert_eq!((counts.queue_full, counts.waited_out), (0, 0));
    // Idle, each connection is closed by the store's pool, and each service sees it close.
    first
        .wait_for(|_| first.connections_open() == 0 && second.connections_open() == 0)
        .await;
    // The most open at once is still told once all are closed. It is not asserted equal to the
    // places here: a connection the pool lets go of idle, and one it opens in its stead, can both
    // be open at the service for the moment before it reads the first one's close.
    assert!(first.most_connections_open() >= PLACES);
    assert!(second.most_connections_open() >= PLACES);
}

/// Asserts that with one place and a queue of 2, eight reads at once send one request, keep two
/// waiting and refuse the other five at once, unsent, each with the exact text of a full queue,
/// and count them; the waiting two are sent once the service answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_read_past_the_queue_is_refused_at_once_unsent_and_counted() {
    let fake = FakeS3::start().await;
    let tuning = S3Tuning {
        connections_per_endpoint: 1,
        requests_waiting: 2,
        ..S3Tuning::default()
    };
    let store = Arc::new(S3Store::new_tuned(fake.config(caps()), tuning).unwrap());
    fake.serve_as(Serving::Stalled {
        prefix: "held/".to_owned(),
    });
    let reads = reads(&store, 8);
    until(|| {
        let stalled = fake.stalled_requests();
        let counts = store.connection_counts();
        stalled > 1 || (stalled == 1 && counts.waiting == 2 && counts.queue_full == 5)
    })
    .await;
    assert_eq!(fake.stalled_requests(), 1);
    fake.serve_as(Serving::All);
    let (mut refused, mut answered) = (0, 0);
    for read in reads {
        match read.await.unwrap() {
            Err(error) if no_connection(&error).is_some() => {
                assert_eq!(
                    error.to_string(),
                    "request to the store failed: not sent: s3_connections of its endpoint: budget 1, held 1, needed 1: 2 demand requests already wait for a connection to the store"
                );
                assert_eq!(
                    no_connection(&error),
                    Some(NoConnection::QueueFull {
                        class: RequestClass::Demand,
                        waiting: 2,
                        budget: 1,
                        held: 1,
                        needed: 1
                    })
                );
                refused += 1;
            }
            Err(ObjectStoreError::NotFound(_)) => answered += 1,
            other => panic!("{other:?}"),
        }
    }
    assert_eq!((refused, answered), (5, 3));
    assert_eq!(fake.requests_begun(), 3, "a refused read is never sent");
    assert_eq!(fake.most_requests_at_once(), 1);
    assert_eq!(store.connection_counts().queue_full, 5);
}

/// Asserts that an answer whose body is held unread holds its connection: with one place, a read
/// sent meanwhile (by a store sharing the place, whose `request_timeout` is short) waits that
/// limit and fails unsent with the exact text of a wait that ran out, counted; once the held
/// answer is dropped, the next read takes the place. The held body never moves, so nothing races
/// the limit, and the store that puts and holds has the default limit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_answer_holds_its_connection_until_it_is_dropped() {
    let fake = FakeS3::start().await;
    let tuning = S3Tuning {
        connections_per_endpoint: 1,
        ..S3Tuning::default()
    };
    let holder = S3Store::new_tuned(fake.config(caps()), tuning).unwrap();
    let mut short = fake.config(caps());
    short.request_timeout = Duration::from_millis(300);
    let store = S3Store::new_sharing(short, tuning, &[], &holder.connections()).unwrap();
    let object = key(0);
    holder
        .put_new(&object, Bytes::from_static(b"bytes"), None)
        .await
        .unwrap();
    let held = holder.get_stream(&object, None).await.unwrap();
    assert_eq!(store.connection_counts().in_use[0].1, 1);

    let error = store.get_range(&object, range()).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "request to the store failed: not sent: s3_connections of its endpoint: budget 1, held 1, needed 1: no connection to the store came free for this demand request in 300ms"
    );
    assert_eq!(
        no_connection(&error),
        Some(NoConnection::WaitedOut {
            class: RequestClass::Demand,
            waited: Duration::from_millis(300),
            budget: 1,
            held: 1,
            needed: 1
        })
    );
    assert_eq!(store.connection_counts().waited_out, 1);

    drop(held);
    assert_eq!(store.connection_counts().in_use[0].1, 0);
    let read = holder.get_range(&object, range()).await.unwrap();
    assert_eq!(&read[..], b"byte");
}

/// Asserts that the pools count each read a store sends in their times: the GET of an object it
/// holds took a place (one more wait) and is counted under `get` and `2xx` as its headers arrive;
/// the time it held its place is counted only once its answer, body and all, is dropped; and the
/// GET of a key the store does not have is counted under `get` and `4xx`. Counts only, never a
/// time. Catches a store whose requests take places but leave the pools' times empty, and a held
/// time counted while the answer still holds the place.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_counts_its_wait_its_answer_and_the_time_it_held_its_place() {
    let fake = FakeS3::start().await;
    let store = S3Store::new_tuned(fake.config(caps()), S3Tuning::default()).unwrap();
    let pools = store.connections();
    let object = key(0);
    store
        .put_new(&object, Bytes::from_static(b"bytes"), None)
        .await
        .unwrap();
    let waits = pools.wait_times().count;
    let held = store.get_stream(&object, None).await.unwrap();
    assert_eq!(pools.wait_times().count, waits + 1);
    let answered = pools.answer_times(RequestOp::Get, Outcome::Success);
    assert_eq!(answered.count, 1);
    assert_eq!(
        pools.held_times(RequestOp::Get).count,
        0,
        "the answer still holds its place"
    );
    drop(held);
    assert_eq!(pools.held_times(RequestOp::Get).count, 1);
    let missing = store.get_range(&key(1), range()).await;
    assert!(missing.is_err());
    let not_found = pools.answer_times(RequestOp::Get, Outcome::ClientError);
    assert_eq!(not_found.count, 1);
}

/// Asserts that the pools count each read's wait under the class of the scope it was sent in: a
/// put and a read sent outside any scope under demand, a read sent in a metadata scope under
/// metadata, and nothing under prepare or background; and that the waits of the classes add up to
/// the wait of every request. Counts only, never a time. Catches a wait counted under demand
/// whatever the request's class.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_counts_its_wait_under_the_class_of_its_scope() {
    let fake = FakeS3::start().await;
    let store = S3Store::new_tuned(fake.config(caps()), S3Tuning::default()).unwrap();
    let pools = store.connections();
    let object = key(0);
    store
        .put_new(&object, Bytes::from_static(b"bytes"), None)
        .await
        .unwrap();
    let demand = pools.class_wait_times(RequestClass::Demand).count;
    assert!(demand >= 1, "the put took a place as demand");
    let read = RequestClass::Metadata
        .scope(store.get_range(&object, range()))
        .await
        .unwrap();
    assert_eq!(&read[..], b"byte");
    assert_eq!(pools.class_wait_times(RequestClass::Metadata).count, 1);
    assert_eq!(pools.class_wait_times(RequestClass::Demand).count, demand);
    store.get_range(&object, range()).await.unwrap();
    assert_eq!(
        pools.class_wait_times(RequestClass::Demand).count,
        demand + 1
    );
    for class in [RequestClass::Prepare, RequestClass::Background] {
        assert_eq!(pools.class_wait_times(class).count, 0, "{class}");
    }
    let classes: u64 = RequestClass::ALL
        .iter()
        .map(|class| pools.class_wait_times(*class).count)
        .sum();
    assert_eq!(pools.wait_times().count, classes);
}

/// Asserts that two stores sharing their connections take them from one pool: with one place, an
/// answer one store holds makes a read of the other wait and fail unsent, and the counts of both
/// are the same; and that a store whose endpoints are not those of the connections is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stores_that_share_their_connections_take_them_from_one_pool() {
    let fake = FakeS3::start().await;
    let other = fake.start_front().await;
    let config = fake.config(caps());
    let mut short = config.clone();
    short.request_timeout = Duration::from_millis(300);
    let tuning = S3Tuning {
        connections_per_endpoint: 1,
        ..S3Tuning::default()
    };
    // The store that puts and holds has the default limit; the one refused waits a short one.
    let first = S3Store::new_tuned(config.clone(), tuning).unwrap();
    let second = S3Store::new_sharing(short, tuning, &[], &first.connections()).unwrap();
    let object = key(0);
    first
        .put_new(&object, Bytes::from_static(b"bytes"), None)
        .await
        .unwrap();
    let held = first.get_stream(&object, None).await.unwrap();
    assert_eq!(second.connection_counts().in_use[0].1, 1);

    let error = second.get_range(&object, range()).await.unwrap_err();
    assert_eq!(
        no_connection(&error),
        Some(NoConnection::WaitedOut {
            class: RequestClass::Demand,
            waited: Duration::from_millis(300),
            budget: 1,
            held: 1,
            needed: 1
        })
    );
    assert_eq!(first.connection_counts(), second.connection_counts());
    drop(held);
    assert_eq!(
        &first.get_range(&object, range()).await.unwrap()[..],
        b"byte"
    );

    let refused = S3Store::new_sharing(
        config,
        tuning,
        &[other.endpoint().to_owned()],
        &first.connections(),
    )
    .unwrap_err();
    assert_eq!(
        refused.to_string(),
        "the endpoints are not those of the connections shared"
    );
}

/// Asserts that a read picked for an endpoint whose every place is held (an answer held unread)
/// is sent to the other endpoint, which has a place free, and answered, rather than waiting the
/// store's `request_timeout` and failing: with one place on each of two endpoints, a store holds
/// an answer of one of them, and a store sharing the places reads twice, its picks going to each
/// endpoint in turn, so one of them to the endpoint held. Nothing waits, and nothing is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_whose_endpoint_is_full_is_sent_to_an_endpoint_with_a_place_free() {
    let first = FakeS3::start().await;
    let second = first.start_front().await;
    let also = [second.endpoint().to_owned()];
    let tuning = S3Tuning {
        connections_per_endpoint: 1,
        ..S3Tuning::default()
    };
    let holder = S3Store::new_rotating(first.config(caps()), tuning, &also).unwrap();
    let object = key(0);
    holder
        .put_new(&object, Bytes::from_static(b"bytes"), None)
        .await
        .unwrap();
    let held = holder.get_stream(&object, None).await.unwrap();
    let in_use = |store: &S3Store| -> Vec<usize> {
        let counts = store.connection_counts();
        let mut used: Vec<usize> = counts.in_use.iter().map(|(_, used)| *used).collect();
        used.sort_unstable();
        used
    };
    assert_eq!(in_use(&holder), [0, 1], "one endpoint is held");

    let mut short = first.config(caps());
    short.request_timeout = Duration::from_secs(5);
    let reader = S3Store::new_sharing(short, tuning, &also, &holder.connections()).unwrap();
    for _ in 0..2 {
        let read = reader.get_range(&object, range()).await.unwrap();
        assert_eq!(&read[..], b"byte");
    }
    let counts = reader.connection_counts();
    assert_eq!((counts.waited_out, counts.queue_full), (0, 0));
    assert_eq!(in_use(&reader), [0, 1], "the held answer only");
    assert_eq!(first.most_requests_at_once(), 1);
    assert_eq!(second.most_requests_at_once(), 1);
    drop(held);
}

/// A read of `key` of `store` on a task of its own, its requests of `class`.
fn read_as(
    store: &Arc<S3Store>,
    key: &str,
    class: RequestClass,
) -> tokio::task::JoinHandle<Result<Bytes, ObjectStoreError>> {
    let (store, key) = (Arc::clone(store), ObjectKey::new(key).unwrap());
    tokio::spawn(class.scope(async move { store.get_range(&key, range()).await }))
}

/// Asserts that the class of the scope a read runs in reaches the store's queue: with the one
/// place of the endpoint held by a prepare read the service holds, two prepare reads queued and
/// then a metadata read, the service sees the metadata read first once the place is let go, then
/// the prepare reads in the order they were queued, each answered. Catches a store that sends
/// the requests of a scope as of another class, or a queue that is not ordered by class.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_metadata_read_queued_behind_prepare_reads_is_sent_first() {
    let fake = FakeS3::start().await;
    let tuning = S3Tuning {
        connections_per_endpoint: 1,
        requests_waiting: 8,
        ..S3Tuning::default()
    };
    let store = Arc::new(S3Store::new_tuned(fake.config(caps()), tuning).unwrap());
    fake.serve_as(Serving::Stalled {
        prefix: "held/".to_owned(),
    });
    let mut reads = vec![read_as(&store, "held/k0", RequestClass::Prepare)];
    until(|| fake.stalled_requests() == 1).await;
    for (n, (key, class)) in [
        ("wait/p1", RequestClass::Prepare),
        ("wait/p2", RequestClass::Prepare),
        ("wait/metadata", RequestClass::Metadata),
    ]
    .into_iter()
    .enumerate()
    {
        reads.push(read_as(&store, key, class));
        until(|| store.connection_counts().waiting == n + 1).await;
    }
    fake.serve_as(Serving::All);
    for read in reads {
        let answer = read.await.unwrap();
        assert!(
            matches!(answer, Err(ObjectStoreError::NotFound(_))),
            "{answer:?}"
        );
    }
    let sent: Vec<String> = fake
        .requests()
        .into_iter()
        .filter(|line| line.contains("/wait/"))
        .collect();
    // `GET /<bucket>/wait/<name>?<query>`: the name.
    let order: Vec<&str> = sent
        .iter()
        .filter_map(|line| line.rsplit('/').next()?.split('?').next())
        .collect();
    assert_eq!(order, ["metadata", "p1", "p2"], "{sent:?}");
    assert_eq!(store.connection_counts().queue_full, 0);
}
