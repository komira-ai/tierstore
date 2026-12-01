//! The slots on their own: who gets a freed slot, when a waiter is refused, and what a waiter
//! that is dropped leaves behind. The clock is the paused runtime's; a test moves it with
//! `advance` or lets it run to the next timer, and asserts who holds what, not how long it took.

use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::Duration;

use tokio::task::JoinHandle;

use super::{Client, Slot, Slots};

/// The wait of these tests.
const WAIT: Duration = Duration::from_secs(15);

/// The client at the documentation address 192.0.2.`n`.
fn client(n: u8) -> Client {
    Client::at(IpAddr::V4(Ipv4Addr::new(192, 0, 2, n)))
}

/// Starts a wait of `client` for a slot of `slots`, and returns once it is in the queue.
async fn queued(slots: &Arc<Slots>, client: Client) -> JoinHandle<Option<Slot>> {
    let before = slots.waiting();
    let waiter = Arc::clone(slots);
    let taking = tokio::spawn(async move { waiter.take(client, WAIT).await });
    while slots.waiting() == before {
        tokio::task::yield_now().await;
    }
    taking
}

/// The slot `taking` was given.
async fn given(taking: JoinHandle<Option<Slot>>) -> Slot {
    let slot = taking.await.expect("the waiter's task");
    slot.expect("a slot")
}

/// Asserts that a free slot is taken at once, by `take` and by `try_take`, that none is to be
/// had once all are taken, and that a dropped slot is free again.
#[tokio::test(start_paused = true)]
async fn a_free_slot_is_taken_at_once_and_freed_when_dropped() {
    let slots = Slots::new(2);
    let first = slots.take(client(1), WAIT).await.expect("a free slot");
    let second = slots.try_take(client(2)).expect("a free slot");
    assert_eq!(slots.free_count(), 0);
    assert!(slots.try_take(client(1)).is_none());
    drop(first);
    assert_eq!(slots.free_count(), 1);
    drop(second);
    assert_eq!(slots.free_count(), 2);
    assert_eq!(slots.waiting(), 0);
}

/// Asserts that with a wait of zero a body that finds no slot free is refused at once and is
/// never queued.
#[tokio::test(start_paused = true)]
async fn a_wait_of_zero_refuses_at_once() {
    let slots = Slots::new(1);
    let _held = slots.try_take(client(1)).expect("the only slot");
    assert!(slots.take(client(2), Duration::ZERO).await.is_none());
    assert_eq!(slots.waiting(), 0);
}

/// Asserts that a freed slot goes to the waiting client that holds the fewest, before the
/// waiters of a client that came earlier but holds more, and that the waiters of one client are
/// served in the order they came. Client 1 holds both slots and has two waiters; client 2's one
/// waiter comes after them and gets the first slot freed; client 1's waiters get the next two,
/// first come first.
#[tokio::test(start_paused = true)]
async fn a_freed_slot_goes_to_the_client_that_holds_the_fewest() {
    let slots = Slots::new(2);
    let held = [client(1), client(1)].map(|c| slots.try_take(c).expect("a free slot"));
    let early = queued(&slots, client(1)).await;
    let late = queued(&slots, client(1)).await;
    let other = queued(&slots, client(2)).await;

    let [one, two] = held;
    drop(one);
    let other = given(other).await;
    assert!(!early.is_finished() && !late.is_finished());
    drop(two);
    let early = given(early).await;
    assert!(!late.is_finished());
    drop(other);
    let late = given(late).await;
    assert_eq!(slots.waiting(), 0);
    drop((early, late));
    assert_eq!(slots.free_count(), 2);
}

/// Asserts that of two waiting clients that hold as many slots, the one whose first waiter came
/// earlier gets the slot freed.
#[tokio::test(start_paused = true)]
async fn of_clients_that_hold_as_many_the_earlier_waiter_goes_first() {
    let slots = Slots::new(1);
    let held = slots.try_take(client(1)).expect("the only slot");
    let first = queued(&slots, client(3)).await;
    let second = queued(&slots, client(2)).await;
    drop(held);
    let slot = given(first).await;
    assert!(!second.is_finished());
    drop(slot);
    drop(given(second).await);
    assert_eq!(slots.free_count(), 1);
}

/// Asserts that a waiter is refused once the wait has passed with no slot freed, counted from
/// the last slot freed when that came after it began to wait: a slot freed at 10 s to another
/// waiter keeps it waiting at 20 s, and it is refused by 25 s and leaves the queue.
#[tokio::test(start_paused = true)]
async fn the_wait_counts_from_the_last_slot_freed() {
    let slots = Slots::new(1);
    let held = slots.try_take(client(1)).expect("the only slot");
    let ahead = queued(&slots, client(2)).await;
    let behind = queued(&slots, client(3)).await;

    tokio::time::advance(Duration::from_secs(10)).await;
    drop(held);
    let _taken = given(ahead).await;
    tokio::time::advance(Duration::from_secs(10)).await;
    tokio::task::yield_now().await;
    assert!(!behind.is_finished());
    assert_eq!(slots.waiting(), 1);

    tokio::time::advance(Duration::from_secs(5)).await;
    assert!(behind.await.expect("the waiter's task").is_none());
    assert_eq!(slots.waiting(), 0);
    assert_eq!(slots.free_count(), 0);
}

/// Asserts that a waiter dropped before it is given a slot leaves the queue: the slot freed
/// after is free, not given to it.
#[tokio::test(start_paused = true)]
async fn a_waiter_dropped_while_it_waits_leaves_the_queue() {
    let slots = Slots::new(1);
    let held = slots.try_take(client(1)).expect("the only slot");
    let gone = queued(&slots, client(2)).await;
    gone.abort();
    assert!(gone.await.is_err());
    assert_eq!(slots.waiting(), 0);
    drop(held);
    assert_eq!(slots.free_count(), 1);
}

/// Asserts that a waiter dropped after it was given a slot, before it woke to take it, frees
/// that slot to the next waiter.
#[tokio::test(start_paused = true)]
async fn a_slot_given_to_a_dropped_waiter_goes_to_the_next() {
    let slots = Slots::new(1);
    let held = slots.try_take(client(1)).expect("the only slot");
    let waiter = Arc::clone(&slots);
    let mut gone = Box::pin(waiter.take(client(2), WAIT));
    // Polled once, so that it is in the queue, and not again.
    assert!(futures::poll!(gone.as_mut()).is_pending());
    let next = queued(&slots, client(3)).await;
    drop(held);
    assert_eq!(slots.free_count(), 0);
    assert!(!next.is_finished());
    drop(gone);
    drop(given(next).await);
    assert_eq!(slots.free_count(), 1);
    assert_eq!(slots.waiting(), 0);
}

/// Asserts that the current client is the one of the scope the call runs in, and the client of
/// none outside every scope.
#[tokio::test]
async fn the_current_client_is_the_scopes() {
    assert_eq!(Client::current(), Client::default());
    let inside = client(7).scope(async { Client::current() }).await;
    assert_eq!(inside, client(7));
}
