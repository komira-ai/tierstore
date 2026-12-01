//! The slots of the bodies through `Server::handle_on`, with the requests of two clients: a
//! burst of one client's puts does not get another client's put refused, and a put that waits
//! while slots are being freed is taken, however long past `put_permit_wait` its turn comes.
//!
//! The waits are not real: the runtime's clock is paused, and moves only to the next timer once
//! every task waits, so each body's stall ends in the order the steps say. What a test asserts
//! is the answer to each put and what was stored, not how long anything took.

use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::Duration;

use hyper::{Request, StatusCode};
use tokio::task::JoinHandle;

use super::admission::Client;
use super::auth::sign;
use super::testing::{BUCKET, Rig, Scripted, Step};
use crate::Backend as _;

/// The stall of every body that holds a slot in these tests, between its two pieces.
const STALL: Duration = Duration::from_secs(10);

/// The client of a burst.
const BURST: Client = client(1);

/// Another client.
const OTHER: Client = client(2);

/// The client at the documentation address 192.0.2.`n`.
const fn client(n: u8) -> Client {
    Client::at(IpAddr::V4(Ipv4Addr::new(192, 0, 2, n)))
}

/// A rig whose server takes `slots` bodies at once and lets a body wait 15 s with no slot freed.
async fn rig(slots: usize) -> Rig {
    Rig::with(1 << 20, |config| {
        config.max_concurrent_puts = slots;
        config.put_permit_wait = Duration::from_secs(15);
    })
    .await
}

/// Starts a put of `key` from `client` whose body is `ab`, then nothing for `stall` if there is
/// one, then `cd`; gives the status of its answer.
fn put_from(
    rig: &Rig,
    client: Client,
    key: &str,
    stall: Option<Duration>,
) -> JoinHandle<StatusCode> {
    let uri = format!("/{BUCKET}/{key}");
    let mut steps = vec![Step::Data(b"ab")];
    steps.extend(stall.map(Step::Wait));
    steps.push(Step::Data(b"cd"));
    let (parts, _) = sign(&rig.config, "PUT", &uri, &[], b"abcd").into_parts();
    let request = Request::from_parts(parts, Scripted::new(steps));
    let server = Arc::clone(&rig.server);
    tokio::spawn(async move { server.handle_on(request, None, client).await.status() })
}

/// Lets the other tasks run until no slot is free and `waiting` bodies wait for one. It waits
/// on that progress, not on a clock.
async fn until_waiting(rig: &Rig, waiting: usize) {
    while rig.server.put_permits_free() > 0 || rig.server.puts.waiting() < waiting {
        tokio::task::yield_now().await;
    }
}

/// The answers of `puts`, in their order.
async fn answers(puts: Vec<JoinHandle<StatusCode>>) -> Vec<StatusCode> {
    let mut statuses = Vec::new();
    for put in puts {
        statuses.push(put.await.expect("the put's task"));
    }
    statuses
}

/// Asserts that a put of another client, queued behind a burst of one client's puts that hold
/// both slots and wait for more, gets the first slot freed and is stored, and that no put of
/// the burst is refused either: two bodies stall 10 s each, four more of the same client wait,
/// then the other client's put comes. Catches the queue that serves the bodies in the order
/// they came whatever their client: the other client's put waited behind the burst's four and
/// was answered 503 `SlowDown` at the 15 s wait, with two of the burst's.
#[tokio::test(start_paused = true)]
async fn a_burst_of_one_client_does_not_get_another_clients_put_refused() {
    let rig = rig(2).await;
    let mut puts = Vec::new();
    for n in 0..2 {
        puts.push(put_from(&rig, BURST, &format!("burst/{n}"), Some(STALL)));
    }
    until_waiting(&rig, 0).await;
    for n in 2..6 {
        puts.push(put_from(&rig, BURST, &format!("burst/{n}"), Some(STALL)));
        until_waiting(&rig, n - 1).await;
    }
    let other = put_from(&rig, OTHER, "other", None);
    until_waiting(&rig, 5).await;

    assert_eq!(other.await.expect("the put's task"), StatusCode::OK);
    assert_eq!(answers(puts).await, [StatusCode::OK; 6]);
    assert_eq!(rig.hot_mem.get("other", None).await.unwrap(), "abcd");
    for n in 0..6 {
        let stored = rig.hot_mem.get(&format!("burst/{n}"), None).await.unwrap();
        assert_eq!(stored, "abcd");
    }
    assert_eq!(rig.server.put_permits_free(), 2);
    assert_eq!(rig.server.puts.waiting(), 0);
}

/// Asserts that puts of one client that wait while the only slot is freed every 10 s are all
/// taken, the last after 30 s in the queue, twice `put_permit_wait`: none is refused while the
/// server finishes bodies. Catches a wait counted from when the body came, which answered the
/// third and fourth puts 503 `SlowDown` at 15 s although the slot was freed within every 15 s.
#[tokio::test(start_paused = true)]
async fn a_put_is_not_refused_while_slots_are_being_freed() {
    let rig = rig(1).await;
    let mut puts = vec![put_from(&rig, BURST, "k/0", Some(STALL))];
    until_waiting(&rig, 0).await;
    for n in 1..4 {
        puts.push(put_from(&rig, BURST, &format!("k/{n}"), Some(STALL)));
        until_waiting(&rig, n).await;
    }

    assert_eq!(answers(puts).await, [StatusCode::OK; 4]);
    for n in 0..4 {
        let stored = rig.hot_mem.get(&format!("k/{n}"), None).await.unwrap();
        assert_eq!(stored, "abcd");
    }
    assert_eq!(rig.server.put_permits_free(), 1);
}

/// Asserts that a put still waits after `put_permit_wait` when a slot was freed (to another
/// waiter) within it, and is refused 503 once that long has passed since the last slot freed:
/// the only slot is held by a body that stalls 10 s, then by one that stalls 20 s (to 30 s); the
/// put that waits behind both is still waiting at 20 s, is refused (at 25 s), and is not stored,
/// and both stalled bodies are stored. Catches a wait counted from when the body came (refused
/// at 15 s although a slot was freed at 10 s), and a server whose bodies are stuck taking new
/// ones into a queue that never moves.
#[tokio::test(start_paused = true)]
async fn a_put_is_refused_once_no_slot_was_freed_for_the_wait() {
    let rig = rig(1).await;
    let first = put_from(&rig, BURST, "first", Some(STALL));
    until_waiting(&rig, 0).await;
    // Past the 15 s wait, and within the 30 s a body may go without a byte.
    let second = put_from(&rig, BURST, "second", Some(Duration::from_secs(20)));
    until_waiting(&rig, 1).await;
    let third = put_from(&rig, OTHER, "third", None);
    until_waiting(&rig, 2).await;

    // To 20 s: past the wait from when the third came, but not from when the first was freed.
    tokio::time::sleep(Duration::from_secs(20)).await;
    assert!(!third.is_finished());
    assert_eq!(rig.server.puts.waiting(), 1);
    let refused = third.await.expect("the put's task");
    assert_eq!(refused, StatusCode::SERVICE_UNAVAILABLE);
    assert!(rig.hot_mem.get("third", None).await.is_err());
    assert_eq!(first.await.expect("the put's task"), StatusCode::OK);
    assert_eq!(second.await.expect("the put's task"), StatusCode::OK);
    assert_eq!(rig.hot_mem.get("first", None).await.unwrap(), "abcd");
    assert_eq!(rig.hot_mem.get("second", None).await.unwrap(), "abcd");
    assert_eq!(rig.server.puts.waiting(), 0);
    assert_eq!(rig.server.put_permits_free(), 1);
}
