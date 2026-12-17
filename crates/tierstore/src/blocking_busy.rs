//! Test builds only: whether blocking work of the process is in flight, so that a test that waits
//! for a condition by giving up its thread (`server::local_cache::testing::until`) counts the
//! turns of the scheduler only while none is. A count of turns waits for work that runs as tokio
//! tasks; while a thread works, turns pass as fast as the scheduler can take them, and a count
//! of them would be a limit of time.
//!
//! What is counted as in flight, each from its start until it ended and the task that waits for
//! it has its answer: a call of a lane ([`Slots::run`](super::Slots::run),
//! [`Slots::spawn`](super::Slots::spawn)), a call on a thread of its own
//! ([`own_thread`](super::own_thread)), the calls of `tokio::fs` the local cache makes on its
//! files and those its entry store makes for the fetch engine and the mount protocol server, the
//! thread that announces a mount, and a thread or a blocking call a test starts with [`thread`]
//! or [`spawn_blocking`]. A call that waits at a gate of a test, which only the test opens, is not
//! counted while it waits ([`parked`]): a test that waits for something that never comes then
//! fails with its message.

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The pieces of blocking work in flight on one count, less those parked at a gate of a test.
#[derive(Debug, Default)]
pub(crate) struct Flight(AtomicUsize);

/// The count of the process ([`process`]).
static PROCESS: Flight = Flight(AtomicUsize::new(0));

impl Flight {
    /// Whether work is in flight that is not parked.
    pub(crate) fn any(&self) -> bool {
        self.0.load(Ordering::SeqCst) > 0
    }

    fn add(&self, n: usize) {
        let _ = self.0.fetch_add(n, Ordering::SeqCst);
    }

    fn take(&self, n: usize) {
        let _ = self.0.fetch_sub(n, Ordering::SeqCst);
    }
}

thread_local! {
    /// The counts of the work the calling thread runs now (see [`Busy::enter`]), one for each.
    static RUNS: RefCell<Vec<&'static Flight>> = const { RefCell::new(Vec::new()) };
}

/// The count of the blocking work of the process.
pub(crate) fn process() -> &'static Flight {
    &PROCESS
}

/// One piece of blocking work, counted as in flight while any clone of it lives: the clone the
/// thread runs it with and the one of the task that waits for its answer.
#[derive(Clone, Debug)]
pub(crate) struct Busy {
    counted: Arc<Counted>,
}

/// The count of one piece of work, given back when it drops.
#[derive(Debug)]
struct Counted(&'static Flight);

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.take(1);
    }
}

impl Busy {
    /// Counts a piece of work of the process as in flight from now on.
    pub(crate) fn start() -> Self {
        Self::on(&PROCESS)
    }

    /// Counts a piece of work as in flight on `flight` from now on.
    pub(crate) fn on(flight: &'static Flight) -> Self {
        flight.add(1);
        Self {
            counted: Arc::new(Counted(flight)),
        }
    }

    /// Says that the calling thread runs this work until the guard drops, so that a gate it
    /// waits at meanwhile parks it ([`parked`]).
    pub(crate) fn enter(self) -> Running {
        let flight = self.counted.0;
        RUNS.with(|runs| runs.borrow_mut().push(flight));
        Running { _work: self }
    }
}

/// The work the calling thread runs, counted until this drops.
#[derive(Debug)]
pub(crate) struct Running {
    _work: Busy,
}

impl Drop for Running {
    fn drop(&mut self) {
        RUNS.with(|runs| runs.borrow_mut().pop());
    }
}

/// Runs `wait`, a wait of the calling thread at a gate that a test opens, with the work the
/// thread runs (if it runs counted work) not counted as in flight meanwhile.
pub(crate) fn parked<T>(wait: impl FnOnce() -> T) -> T {
    let runs = RUNS.with(|runs| runs.borrow().clone());
    for flight in &runs {
        flight.take(1);
    }
    let _unparked = Unparked(runs);
    wait()
}

/// Counts again, when it drops, the work [`parked`] stopped counting.
struct Unparked(Vec<&'static Flight>);

impl Drop for Unparked {
    fn drop(&mut self) {
        for flight in &self.0 {
            flight.add(1);
        }
    }
}

/// Awaits `work`, a call that runs on a blocking thread such as one of `tokio::fs`, counted as in
/// flight until it is answered or dropped.
pub(crate) async fn counted<F: std::future::Future>(work: F) -> F::Output {
    let _busy = Busy::start();
    work.await
}

/// `tokio::task::spawn_blocking` of `work`, counted as in flight until its answer is had or the
/// call dropped.
pub(crate) async fn spawn_blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, tokio::task::JoinError> {
    let busy = Busy::start();
    let on_thread = busy.clone();
    let answer = tokio::task::spawn_blocking(move || {
        let _running = on_thread.enter();
        work()
    })
    .await;
    drop(busy);
    answer
}

/// Starts a thread that runs `work`, counted as in flight until `work` ends: a thread a test
/// starts for a call that blocks.
pub(crate) fn thread<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> std::thread::JoinHandle<T> {
    let busy = Busy::start();
    std::thread::spawn(move || {
        let _running = busy.enter();
        work()
    })
}

#[path = "blocking_busy_tests.rs"]
mod tests;
