//! The waits of the tests ([`until`], and [`Turns`] under every wait that counts turns): a wait
//! goes on while a blocking call it waits for runs, however many turns of the scheduler that call
//! outlasts, and fails with its message once its turns were counted with no blocking work in
//! flight, a call parked at a gate of the test included.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

use super::{BlockingGate, SPINS, Turns, until};
use crate::blocking::busy::{Busy, Flight};
use crate::blocking::{BlockingThreads, Lane, Slots};

/// A task that gives up the thread twice as many turns as [`until`] counts, then lets `release`
/// go: on the single thread of the test's runtime it and the wait take turns, so the call it
/// lets go of outlasts more turns of the wait than the wait counts.
fn outlast(release: mpsc::Sender<()>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        for _ in 0..2 * SPINS {
            tokio::task::yield_now().await;
        }
        release.send(()).expect("the call waits");
    })
}

/// Asserts that a wait for the end of a call of the work lane, which runs on a blocking thread for
/// more turns of the scheduler than the wait counts, sees it end instead of failing the test.
/// Catches a wait that counts the turns it takes while a lane's call runs (a limit of time).
#[tokio::test]
async fn until_waits_for_a_lane_call_that_outlasts_its_turns() {
    let (release, released) = mpsc::channel::<()>();
    let ended = Arc::new(AtomicBool::new(false));
    let marks = Arc::clone(&ended);
    let call = crate::blocking::spawn_work(move || {
        let _ = released.recv();
        marks.store(true, Ordering::SeqCst);
    });
    let releasing = outlast(release);
    until("the lane's call ended", || ended.load(Ordering::SeqCst)).await;
    releasing.await.expect("the task ends");
    call.await.expect("the call ends");
}

/// Asserts the same of a call on a thread of its own (`crate::blocking::own_thread`).
#[tokio::test]
async fn until_waits_for_a_call_on_a_thread_of_its_own_that_outlasts_its_turns() {
    let (release, released) = mpsc::channel::<()>();
    let ended = Arc::new(AtomicBool::new(false));
    let marks = Arc::clone(&ended);
    let call = crate::blocking::own_thread("ts-until-test", move || {
        let _ = released.recv();
        marks.store(true, Ordering::SeqCst);
    });
    let releasing = outlast(release);
    until("the thread's call ended", || ended.load(Ordering::SeqCst)).await;
    releasing.await.expect("the task ends");
    call.await.expect("the call ends");
}

/// Opens the gate when dropped, also when the test fails.
struct OpenOnDrop(Arc<BlockingGate>);

impl Drop for OpenOnDrop {
    fn drop(&mut self) {
        self.0.open();
    }
}

/// Asserts that a wait for something that never comes, while a call of the work lane waits at a
/// gate of the test, fails the test with its message: the parked call is not counted as in
/// flight. Catches a wait that never ends while a gate holds a call.
#[tokio::test]
#[should_panic(expected = "with no blocking work in flight, this never happened: the gate opened")]
async fn until_fails_with_its_message_while_a_lane_call_waits_at_a_gate() {
    let gate = Arc::new(BlockingGate::new());
    let _open = OpenOnDrop(Arc::clone(&gate));
    let _call = crate::blocking::spawn_work(move || gate.wait());
    until("the gate opened", || false).await;
}

/// Asserts that a call waiting for a slot of a lane whose slots are held by calls parked at a gate
/// of the test is not counted as in flight either: a wait for something that never comes still
/// fails the test with its message. Catches a wait that never ends while a spawned call queues
/// behind a gate.
#[tokio::test]
#[should_panic(expected = "with no blocking work in flight, this never happened: a slot freed")]
async fn until_fails_with_its_message_while_a_spawned_call_waits_for_a_slot_held_at_a_gate() {
    let slots = Slots::new(BlockingThreads::new(16).expect("16 threads are allowed"));
    let gate = Arc::new(BlockingGate::new());
    let _open = OpenOnDrop(Arc::clone(&gate));
    // The four slots of the wait lane of 16 threads, and one call past them.
    let parked: Vec<_> = (0..5)
        .map(|_| {
            let gate = Arc::clone(&gate);
            slots.spawn(Lane::Wait, move || gate.wait())
        })
        .collect();
    until("the calls past the slots wait", || {
        slots.waiting(Lane::Wait) > 0
    })
    .await;
    until("a slot freed", || false).await;
    drop(parked);
}

/// Asserts that a wait for something that never comes, with no blocking work in flight, fails
/// the test with its message.
#[tokio::test]
#[should_panic(
    expected = "after 1000000 turns of the scheduler with no blocking work in flight, \
                           this never happened: nothing"
)]
async fn until_fails_with_its_message_when_nothing_comes() {
    until("nothing", || false).await;
}

/// Asserts that a count of turns skips the turns taken while work is in flight on its count, and
/// counts the others up to its limit, then fails the test with exactly its message.
#[test]
fn a_count_of_turns_skips_those_taken_while_work_is_in_flight() {
    let flight: &'static Flight = Box::leak(Box::default());
    let mut turns = Turns::on(flight, 3, "the event");
    let busy = Busy::on(flight);
    for _ in 0..10 {
        turns.count();
    }
    drop(busy);
    for _ in 0..3 {
        turns.count();
    }
    let failed = catch_unwind(AssertUnwindSafe(|| turns.count())).expect_err("past the limit");
    let message = failed
        .downcast_ref::<String>()
        .expect("a formatted message");
    assert_eq!(
        message,
        "after 3 turns of the scheduler with no blocking work in flight, this never happened: \
         the event"
    );
}
