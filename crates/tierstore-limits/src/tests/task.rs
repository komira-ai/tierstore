//! Futures driven by hand: a task polled only when a test says, which counts its wake-ups; a
//! give-up future a test fires; and runners of blocking jobs that hold a job until the test runs
//! it, or drop it. No clock, no thread, no executor.

use std::future::{Future, poll_fn};
use std::mem;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};

use crate::{Blocking, BoxFuture};

/// Counts the wake-ups of a task.
struct Count(AtomicUsize);

impl Wake for Count {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

/// A future polled by hand.
pub(super) struct Task<'a, T> {
    future: Pin<Box<dyn Future<Output = T> + 'a>>,
    count: Arc<Count>,
    waker: Waker,
}

impl<'a, T> Task<'a, T> {
    pub(super) fn new(future: impl Future<Output = T> + 'a) -> Task<'a, T> {
        let count = Arc::new(Count(AtomicUsize::new(0)));
        Task {
            future: Box::pin(future),
            waker: Waker::from(Arc::clone(&count)),
            count,
        }
    }

    /// Polls the future once.
    pub(super) fn poll(&mut self) -> Poll<T> {
        self.future
            .as_mut()
            .poll(&mut Context::from_waker(&self.waker))
    }

    /// Polls the future once, and says what it gave: it must be ready.
    pub(super) fn ready(&mut self) -> T {
        match self.poll() {
            Poll::Ready(out) => out,
            Poll::Pending => panic!("the future is pending"),
        }
    }

    /// Polls the future once: it must be pending.
    pub(super) fn pending(&mut self) {
        assert!(self.poll().is_pending(), "the future is ready");
    }

    /// How many times the task was woken.
    pub(super) fn wakes(&self) -> usize {
        self.count.0.load(Ordering::SeqCst)
    }
}

/// A give-up future that is ready once the test fires it.
pub(super) struct GiveUp(Arc<AtomicBool>);

impl GiveUp {
    pub(super) fn new() -> GiveUp {
        GiveUp(Arc::new(AtomicBool::new(false)))
    }

    /// A future that is ready once [`GiveUp::fire`] was called.
    pub(super) fn future(&self) -> impl Future<Output = ()> + use<> {
        let fired = Arc::clone(&self.0);
        poll_fn(move |_| {
            if fired.load(Ordering::SeqCst) {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
    }

    pub(super) fn fire(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// A give-up future that never fires. It is of the type of [`GiveUp::future`], so that every
/// test drives the one instantiation of [`Manager::admit`](crate::Manager::admit).
pub(super) fn never() -> impl Future<Output = ()> + use<> {
    GiveUp::new().future()
}

/// A job and the flag that says it ran.
type Job = (Box<dyn FnOnce() + Send>, Arc<AtomicBool>);

/// A runner that holds each job until the test runs it; its future is ready once the job ran.
#[derive(Default)]
pub(super) struct Held {
    jobs: Mutex<Vec<Job>>,
}

impl Held {
    /// Runs the jobs held, in the order they came.
    pub(super) fn run_all(&self) {
        let jobs = mem::take(&mut *self.jobs.lock().unwrap());
        for (job, ran) in jobs {
            job();
            ran.store(true, Ordering::SeqCst);
        }
    }

    /// How many jobs wait to be run.
    pub(super) fn held(&self) -> usize {
        self.jobs.lock().unwrap().len()
    }
}

impl Blocking for Held {
    fn run(&self, job: Box<dyn FnOnce() + Send>) -> BoxFuture {
        let ran = Arc::new(AtomicBool::new(false));
        self.jobs.lock().unwrap().push((job, Arc::clone(&ran)));
        Box::pin(poll_fn(move |_| {
            if ran.load(Ordering::SeqCst) {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        }))
    }
}

/// A runner that drops every job without running it.
pub(super) struct Lost;

impl Blocking for Lost {
    fn run(&self, job: Box<dyn FnOnce() + Send>) -> BoxFuture {
        drop(job);
        Box::pin(std::future::ready(()))
    }
}
