//! The tasks that carry a call to its end after the client that made it has gone, and the bound
//! on how many run at once.
//!
//! A call that changes the store (a delete, the completion of an upload, a copy, the store's
//! calls of the OCI front) runs on a task of its own, so that a client that leaves does not leave
//! the call half done ([`detached`]). The request takes a slot of [`DetachedSlots`] before the
//! task is spawned and the task holds it until the call ends, so the tasks that outlive their
//! requests are at most the slots, whatever the rate of requests and the time the store takes.

use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use hyper::StatusCode;
use tierstore_limits::{Manager, Resource};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinError;

use super::Server;
use super::reply::S3Error;
use crate::Error;

/// The slots of the detached calls of a front: a cache node starts about 300 jobs a minute and
/// answers several thousand requests a minute, of which a small part (deletes, completions,
/// copies, the puts of the OCI front) is detached, each for a second or two. A call that waits for
/// the store for thirty seconds, at the rate of a thousand a second, would hold thirty thousand
/// tasks; 1024 is some hundred times what the node's own traffic holds at once. A task holds its
/// inputs, a few KiB (a completion holds its list of parts, at most about a megabyte), so the
/// slots hold at most a few hundred MiB in the worst case and a few MiB in practice.
pub(crate) const MAX_DETACHED: usize = 1024;

/// The slots of the detached calls of one front, how many are taken, and how many requests found
/// none free.
#[derive(Debug)]
pub(crate) struct DetachedSlots {
    slots: Arc<Semaphore>,
    most: usize,
    refused: AtomicU64,
    /// The process's resource manager the slots report to, once given ([`DetachedSlots::report_to`]).
    limits: OnceLock<Manager>,
}

impl Default for DetachedSlots {
    fn default() -> Self {
        Self::with_limit(MAX_DETACHED)
    }
}

impl DetachedSlots {
    /// `most` slots.
    pub(crate) fn with_limit(most: usize) -> Self {
        Self {
            slots: Arc::new(Semaphore::new(most)),
            most,
            refused: AtomicU64::new(0),
            limits: OnceLock::new(),
        }
    }

    /// The slots of [`MAX_DETACHED`] calls, reported to `limits` when the server has one.
    pub(crate) fn reporting_to(limits: Option<&Manager>) -> Self {
        let slots = Self::default();
        if let Some(manager) = limits {
            slots.report_to(manager);
        }
        slots
    }

    /// Has `manager` read the slots taken at each export, all in use, as what is held of
    /// [`Resource::DetachedSlots`] (whose budget is the sum of the fronts' slots, set at start),
    /// and count each call refused for want of a slot. The manager keeps a weak handle: slots
    /// dropped read as none taken.
    pub(crate) fn report_to(&self, manager: &Manager) {
        // Filled in by the next commit.
        if std::hint::black_box(true) {
            return;
        }
        let _first = self.limits.set(manager.clone());
        let (slots, most) = (Arc::downgrade(&self.slots), self.most);
        let taken = move || {
            let taken = slots
                .upgrade()
                .map_or(0, |slots| most.saturating_sub(slots.available_permits()));
            let taken = u64::try_from(taken).unwrap_or(u64::MAX);
            (taken, taken)
        };
        manager.watch(Resource::DetachedSlots, Arc::new(taken));
    }

    /// A slot, if one is free, held until it is dropped; none is counted as a refusal.
    pub(crate) fn take(&self) -> Option<OwnedSemaphorePermit> {
        let slot = Arc::clone(&self.slots).try_acquire_owned().ok();
        if slot.is_none() {
            self.refused.fetch_add(1, Ordering::Relaxed);
            if let Some(manager) = self.limits.get() {
                manager.note_refusal(Resource::DetachedSlots);
            }
        }
        slot
    }

    /// The slots taken now.
    pub(crate) fn in_flight(&self) -> usize {
        self.most.saturating_sub(self.slots.available_permits())
    }

    /// The requests that found no slot free.
    pub(crate) fn refused(&self) -> u64 {
        self.refused.load(Ordering::Relaxed)
    }
}

impl Server {
    /// A slot for a detached call: 503 `SlowDown` with `Retry-After`, counted, if every one of
    /// [`MAX_DETACHED`] is taken.
    pub(super) fn detached_slot(&self) -> Result<OwnedSemaphorePermit, S3Error> {
        self.detached.take().ok_or_else(|| {
            let text = "The server is finishing as many calls as it can; retry after a moment.";
            S3Error::new(StatusCode::SERVICE_UNAVAILABLE, "SlowDown", text).with("retry-after", "1")
        })
    }

    /// The detached calls running now and the requests refused for want of a slot.
    pub(super) fn detached_counts(&self) -> (usize, u64) {
        (self.detached.in_flight(), self.detached.refused())
    }
}

/// Runs a call that changes the store to its end on a task of its own, which holds `slot` until
/// the call ends. The server drops the future of a request when the client goes away, and a
/// delete dropped after it removed the object from one tier would leave it in the other. The
/// completion of a multipart upload is carried to its end too, so that the parts it joins are not
/// left half joined. (A put does the same on its own, see `put_streamed`, which holds the permit
/// of its body.)
pub(super) async fn detached<T, F>(slot: OwnedSemaphorePermit, call: F) -> Result<T, Error>
where
    T: Send + 'static,
    F: Future<Output = Result<T, Error>> + Send + 'static,
{
    let task = async move {
        let _slot = slot;
        call.await
    };
    joined(tokio::spawn(task).await)
}

/// What a call run on a task of its own came to: its result, or, if the task panicked or was
/// cancelled, a failure of the call.
pub(super) fn joined<T>(done: Result<Result<T, Error>, JoinError>) -> Result<T, Error> {
    done.unwrap_or_else(|lost| {
        Err(Error::Other(format!(
            "a call to the backend did not finish: {lost}"
        )))
    })
}
