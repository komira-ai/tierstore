//! The waits of the tests ([`until`]): a wait goes on while a blocking call it waits for runs,
//! however many turns of the scheduler that call outlasts.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

use super::{SPINS, until};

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
