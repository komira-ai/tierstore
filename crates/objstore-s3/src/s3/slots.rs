//! The connections of a store to each of its endpoints, bounded by construction: a fixed pool of
//! [`S3Tuning::connections_per_endpoint`] for each endpoint, and a bounded queue of the requests
//! that wait for one ([`S3Tuning::requests_waiting`]).
//!
//! The client speaks HTTP/1.1, one request on a connection at a time, and its pool (hyper's) has no
//! bound of its own on the connections it opens to an address: it opens one for each request
//! that finds none idle. So every request of the store takes a place of its endpoint before it is
//! sent ([`Conn::failing_over_as`](super::Conn)), and holds it in its answer until the answer is
//! dropped, body and all: the connection is in use exactly that long. So at most
//! `connections_per_endpoint` connections to an endpoint carry a request at once, and the pool
//! keeps at most as many idle (`pool_max_idle_per_host`), each closed after
//! [`S3Tuning::pool_idle_timeout`] unused. A connection opened for a request that was then given
//! one of those idle joins them only if there is room, and is closed if not. Sending again to the
//! next endpoint takes a place of that endpoint, after the place of the failed send was let go.
//!
//! A request that finds every place of its endpoint taken takes a free place of the next endpoint
//! in turn that has one (not one set aside, `health.rs`), and is sent there: the endpoints serve
//! the same objects, so the places of one whose requests stall (each holds its place until it
//! fails) send the others' requests elsewhere rather than holding them in the queue. Only a
//! request that finds no endpoint in turn with a free place waits for one of its own endpoint, in
//! a queue shared by the
//! endpoints of the store (and of the stores that share its connections,
//! [`S3Store::new_sharing`](super::S3Store::new_sharing)), of at most `requests_waiting`, and for
//! at most the store's `request_timeout`. A request that finds the queue full, or that waited that
//! long and got no place, is not sent: it fails with [`ObjectStoreError::Transport`] whose cause
//! is a [`NoConnection`], and is counted ([`ConnectionCounts::queue_full`],
//! [`ConnectionCounts::waited_out`]); the first of each, and each after it whose count is a power
//! of two, is logged. A waiting request holds no descriptor, only its task. The wait's limit also
//! ends the wait of a caller that holds the answers of an endpoint's every place and asks it for
//! one more: it fails, as a request to a stalled store does, rather than waiting for ever.
//!
//! A refusal names the places of its endpoint (the budget), those taken when it was refused (held)
//! and the one it needed ([`NoConnection`]).
//!
//! The pools time the requests that take a place, on tokio's clock, in buckets of
//! [`REQUEST_BOUNDS`](super::REQUEST_BOUNDS): each one's wait from asking for a place to taking
//! it, nothing for one that found a place free ([`Connections::wait_times`]); its time from just
//! before it is signed until its answer's headers arrived or it failed, by operation and outcome
//! ([`Connections::answer_times`]); and how long it held its place, by operation, counted when the
//! place is let go ([`Connections::held_times`]). A request that holds its place for the time its
//! answer's body is read, or for as long as its caller keeps the answer, holds it that long. Every
//! store that shares the pools adds to the same times.
//!
//! With the feature `limits`, the pools may report to a process's resource manager
//! (`Connections::report_to`): the manager reads each endpoint's semaphore when it exports its
//! accounts, as what is held and in use of `Resource::S3Connections` (`tierstore-limits`), and
//! counts each request that waited in the queue and each one refused. A take makes no call to the
//! manager while a place is free, and holds no lease of it: the semaphore stays the only thing a
//! request touches, and the waits and refusals are counted with atomics alone, under no lock of
//! the manager.
//!
//! The health probes of endpoints set aside (`health.rs`) take no place: at most one runs for each
//! endpoint aside, on a connection of its own.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;

use super::RequestClass;
use super::timed::{OpTimes, Outcome, RequestOp, Series, Times};
use crate::ObjectStoreError;

/// How many connections to one endpoint a store carries requests on at once, and keeps idle at
/// most besides: a node sends 64 requests at once to each endpoint, and a Mac whose upstream has
/// five endpoints holds at most 320 connections in use and 320 idle for each client. A process
/// that bounds its descriptors (`tierstore`) takes two for each place (one in use, one idle) out
/// of its budget of descriptors at start, from the limit of open files it reads then; this bound
/// is not derived from a count of descriptors. This is the default of
/// [`S3Tuning::connections_per_endpoint`].
///
/// [`S3Tuning::connections_per_endpoint`]: super::S3Tuning::connections_per_endpoint
pub const CONNECTIONS_PER_ENDPOINT: usize = 64;

/// How many requests of a store wait for a connection at most, all endpoints together; one more
/// is refused at once, as is one that waited the store's `request_timeout`. A waiting request
/// holds a task and its request's headers, some KiB, so the queue holds some MiB at most. This is
/// the default of [`S3Tuning::requests_waiting`].
///
/// [`S3Tuning::requests_waiting`]: super::S3Tuning::requests_waiting
pub const REQUESTS_WAITING: usize = 4096;

/// The cause of the [`ObjectStoreError::Transport`] of a request that got no connection, so was
/// not sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum NoConnection {
    /// Every connection of its endpoint was in use, and the queue of the requests waiting for one
    /// already held its bound,
    /// [`S3Tuning::requests_waiting`](super::S3Tuning::requests_waiting).
    QueueFull {
        /// The bound of the queue.
        waiting: usize,
        /// The places of its endpoint: [`S3Tuning::connections_per_endpoint`](super::S3Tuning::connections_per_endpoint).
        budget: usize,
        /// The places of its endpoint taken when it was refused.
        held: usize,
        /// The places it needed: one.
        needed: usize,
    },
    /// It waited the store's `request_timeout` for a connection of its endpoint, and none came
    /// free.
    WaitedOut {
        /// How long it waited.
        waited: Duration,
        /// The places of its endpoint, as for [`NoConnection::QueueFull`].
        budget: usize,
        /// The places of its endpoint taken when it gave up.
        held: usize,
        /// The places it needed: one.
        needed: usize,
    },
    /// It waited in the queue, the queue held its bound, and a request of a better class came:
    /// the newest waiting request of the worst class gave its place in the queue to it.
    Outranked {
        /// Its class.
        class: RequestClass,
        /// The class of the request it gave its place to.
        by: RequestClass,
        /// The bound of the queue.
        waiting: usize,
        /// The places of its endpoint, as for [`NoConnection::QueueFull`].
        budget: usize,
        /// The places of its endpoint taken when it gave its place.
        held: usize,
        /// The places it needed: one.
        needed: usize,
    },
}

impl fmt::Display for NoConnection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::QueueFull {
                waiting,
                budget,
                held,
                needed,
            } => write!(
                f,
                "not sent: s3_connections of its endpoint: budget {budget}, held {held}, needed \
                 {needed}: {waiting} requests already wait for a connection to the store"
            ),
            Self::WaitedOut {
                waited,
                budget,
                held,
                needed,
            } => write!(
                f,
                "not sent: s3_connections of its endpoint: budget {budget}, held {held}, needed \
                 {needed}: no connection to the store came free in {waited:?}"
            ),
            Self::Outranked {
                class,
                by,
                waiting,
                budget,
                held,
                needed,
            } => write!(
                f,
                "not sent: s3_connections of its endpoint: budget {budget}, held {held}, needed \
                 {needed}: {waiting} requests already wait for a connection to the store, and \
                 this {class} request gave its place in the queue to a {by} request"
            ),
        }
    }
}

impl std::error::Error for NoConnection {}

/// The places of the connections of a store, one pool for each endpoint, and the queue of the
/// requests waiting for one. Cloned, it is the same pools: [`S3Store::connections`] and
/// [`S3Store::new_sharing`] share them between stores of the same endpoints.
///
/// [`S3Store::connections`]: super::S3Store::connections
/// [`S3Store::new_sharing`]: super::S3Store::new_sharing
#[derive(Clone)]
pub struct Connections {
    shared: Arc<Shared>,
}

struct Shared {
    /// One pool of places for each endpoint, in the order of the store's endpoints.
    endpoints: Vec<(String, Arc<Semaphore>)>,
    per_endpoint: usize,
    waiting: AtomicUsize,
    most_waiting: usize,
    queue_full: AtomicU64,
    waited_out: AtomicU64,
    /// The times of the requests that took a place (module docs).
    recorded: Arc<Recorded>,
    /// The manager the pools report to, once one is given ([`Connections::report_to`]).
    #[cfg(feature = "limits")]
    report: std::sync::OnceLock<tierstore_limits::Manager>,
}

impl fmt::Debug for Connections {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Connections")
            .field("counts", &self.counts())
            .finish()
    }
}

/// The times of the requests of the pools: each one's wait for its place, the time from its
/// signing to its answer's headers by operation and outcome, and how long it held its place by
/// operation.
#[derive(Debug, Default)]
struct Recorded {
    waits: Series,
    answers: [Times; Outcome::ALL.len()],
    held: Times,
}

/// A place of an endpoint's pool, held in the answer of the request that took it
/// ([`reqwest::Response::extensions_mut`]) until the answer is dropped.
#[derive(Clone, Debug)]
pub(super) struct Place {
    /// Let go when the last clone of the place is dropped.
    taken: Arc<Taken>,
}

/// What a place holds: the permit of its pool, when it was taken, and the operation of the
/// request that took it, once told ([`Place::serves`]).
#[derive(Debug)]
struct Taken {
    _permit: OwnedSemaphorePermit,
    since: Instant,
    op: std::sync::OnceLock<RequestOp>,
    recorded: Arc<Recorded>,
}

impl Drop for Taken {
    /// The place is let go: the time it was held is counted under its operation, if it was told
    /// one.
    fn drop(&mut self) {
        if let Some(op) = self.op.get() {
            self.recorded.held.record(*op, self.since.elapsed());
        }
    }
}

impl Place {
    /// The place carries a request of `op`: the time it is held is counted under `op` when it is
    /// let go. The first operation told is kept.
    pub(super) fn serves(&self, op: RequestOp) {
        let _ = self.taken.op.set(op);
    }
}

/// A request counted in the queue while it waits.
struct Waiting<'a>(&'a AtomicUsize);

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// What the connections of a store are doing now ([`S3Store::connection_counts`]).
///
/// [`S3Store::connection_counts`]: super::S3Store::connection_counts
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ConnectionCounts {
    /// The connections of an endpoint that carry a request at once at most (and the idle ones
    /// kept at most besides): [`S3Tuning::connections_per_endpoint`](super::S3Tuning::connections_per_endpoint).
    pub per_endpoint: usize,
    /// Each endpoint as the store was given it, with the requests that hold one of its
    /// connections now.
    pub in_use: Vec<(String, usize)>,
    /// The requests waiting for a connection now, all endpoints together.
    pub waiting: usize,
    /// The most requests that may wait: [`S3Tuning::requests_waiting`](super::S3Tuning::requests_waiting).
    pub waiting_limit: usize,
    /// The requests refused so far because the queue was full ([`NoConnection::QueueFull`]).
    pub queue_full: u64,
    /// The requests that waited the store's `request_timeout` so far and got no connection
    /// ([`NoConnection::WaitedOut`]).
    pub waited_out: u64,
}

impl Connections {
    /// Pools of `per_endpoint` places (at least one) for each of `endpoints`, and a queue of
    /// `most_waiting` requests.
    pub(super) fn new(endpoints: Vec<String>, per_endpoint: usize, most_waiting: usize) -> Self {
        let per_endpoint = per_endpoint.max(1);
        let endpoints = endpoints
            .into_iter()
            .map(|endpoint| (endpoint, Arc::new(Semaphore::new(per_endpoint))))
            .collect();
        Self {
            shared: Arc::new(Shared {
                endpoints,
                per_endpoint,
                waiting: AtomicUsize::new(0),
                most_waiting,
                queue_full: AtomicU64::new(0),
                waited_out: AtomicU64::new(0),
                recorded: Arc::default(),
                #[cfg(feature = "limits")]
                report: std::sync::OnceLock::new(),
            }),
        }
    }

    /// The endpoints the pools are for, in order.
    pub(super) fn endpoints(&self) -> impl Iterator<Item = &str> {
        self.shared.endpoints.iter().map(|(e, _)| e.as_str())
    }

    /// The connections of an endpoint that carry a request at once at most.
    pub(super) fn per_endpoint(&self) -> usize {
        self.shared.per_endpoint
    }

    /// A place of endpoint `index`, or of another, with the endpoint it is of: at once if one of
    /// `index` is free; else at once one of the first endpoint after it, in their order, that
    /// `aside` (asked only then: for each endpoint, whether it is set aside) does not set aside
    /// and has one free; else one of `index` after a wait in the queue, if it has room, of at most
    /// `wait` ([`NoConnection`] if it has none, or none came free).
    pub(super) async fn take(
        &self,
        index: usize,
        class: RequestClass,
        aside: impl FnOnce() -> Vec<bool>,
        wait: Duration,
    ) -> Result<(usize, Place), ObjectStoreError> {
        let _ = class.rank();
        let shared = &*self.shared;
        let asked = Instant::now();
        let free = |at: usize| {
            let pool = Arc::clone(&shared.endpoints[at].1);
            let permit = pool.try_acquire_owned().ok()?;
            Some((at, self.place(permit, asked)))
        };
        if let Some(taken) = free(index) {
            return Ok(taken);
        }
        let count = shared.endpoints.len();
        let aside = aside();
        let others = (1..count).map(|step| (index + step) % count);
        let elsewhere = others
            .filter(|&at| !aside.get(at).copied().unwrap_or(true))
            .find_map(free);
        if let Some(taken) = elsewhere {
            return Ok(taken);
        }
        let pool = Arc::clone(&shared.endpoints[index].1);
        let before = shared.waiting.fetch_add(1, Ordering::AcqRel);
        let waiting = Waiting(&shared.waiting);
        if before >= shared.most_waiting {
            drop(waiting);
            let full = NoConnection::QueueFull {
                waiting: shared.most_waiting,
                budget: shared.per_endpoint,
                held: self.held(index),
                needed: 1,
            };
            return Err(self.refuse(&shared.queue_full, full));
        }
        self.tell(false);
        let waited = tokio::time::timeout(wait, pool.acquire_owned()).await;
        drop(waiting);
        match waited {
            // The pools are never closed, so a wait that ends in time ends with a place.
            Ok(permit) => {
                let permit =
                    permit.map_err(|closed| ObjectStoreError::Transport(Arc::new(closed)))?;
                Ok((index, self.place(permit, asked)))
            }
            Err(_) => {
                let out = NoConnection::WaitedOut {
                    waited: wait,
                    budget: shared.per_endpoint,
                    held: self.held(index),
                    needed: 1,
                };
                Err(self.refuse(&shared.waited_out, out))
            }
        }
    }

    /// Counts a request that got no connection in `count`, logs it if its count is 1 or a power
    /// of two, and gives its error.
    /// The place of `permit`, taken now by a request that asked for one at `asked`: its wait is
    /// counted.
    fn place(&self, permit: OwnedSemaphorePermit, asked: Instant) -> Place {
        let since = Instant::now();
        let recorded = Arc::clone(&self.shared.recorded);
        recorded.waits.record(since - asked);
        let taken = Taken {
            _permit: permit,
            since,
            op: std::sync::OnceLock::new(),
            recorded,
        };
        Place {
            taken: Arc::new(taken),
        }
    }

    /// A request of `op` that took a place got its answer's headers, or failed with none
    /// (`outcome`), `took` after it was signed.
    pub(super) fn answered(&self, op: RequestOp, outcome: Outcome, took: Duration) {
        self.shared.recorded.answers[outcome as usize].record(op, took);
    }

    /// The waits for a place of every request of the pools that took one, from the moment it asked
    /// to the moment it took it: a request that took a free place at once waited (about) nothing.
    /// A request refused, at once or after its wait, took no place and is not counted here
    /// ([`ConnectionCounts::queue_full`], [`ConnectionCounts::waited_out`]).
    #[must_use]
    pub fn wait_times(&self) -> OpTimes {
        self.shared.recorded.waits.times()
    }

    /// The times of the requests of `op` that ended with `outcome`, from just before each was
    /// signed until its answer's headers arrived or it failed (the time of
    /// [`S3Store::request_times`](super::S3Store::request_times), for every store of the pools, by
    /// outcome).
    #[must_use]
    pub fn answer_times(&self, op: RequestOp, outcome: Outcome) -> OpTimes {
        self.shared.recorded.answers[outcome as usize].of(op)
    }

    /// How long the requests of `op` held their place: from taking it until it was let go, when
    /// the request failed or its answer was dropped, body and all. Counted when the place is let
    /// go, so a place still held is not.
    #[must_use]
    pub fn held_times(&self, op: RequestOp) -> OpTimes {
        self.shared.recorded.held.of(op)
    }

    fn refuse(&self, count: &AtomicU64, why: NoConnection) -> ObjectStoreError {
        let shared = &*self.shared;
        let refused = count.fetch_add(1, Ordering::Relaxed) + 1;
        self.tell(true);
        if refused.is_power_of_two() {
            tracing::warn!(
                refused,
                waiting = shared.most_waiting,
                per_endpoint = shared.per_endpoint,
                "a request got no connection to the store: {why}"
            );
        }
        ObjectStoreError::Transport(Arc::new(why))
    }

    /// Has `manager` read these pools at each export, as what is held of
    /// [`Resource::S3Connections`](tierstore_limits::Resource::S3Connections), and count each
    /// request that waits for a place or is refused one.
    ///
    /// The pools report to the first manager they are given: a second call, for this handle or
    /// another of the same pools (a store that shares them), changes nothing, so that the pools
    /// are never counted twice. The manager keeps a handle of each endpoint's semaphore.
    #[cfg(feature = "limits")]
    pub fn report_to(&self, manager: &tierstore_limits::Manager) {
        let shared = &*self.shared;
        if shared.report.set(manager.clone()).is_err() {
            return;
        }
        for (_, pool) in &shared.endpoints {
            let pool = Arc::clone(pool);
            let per_endpoint = shared.per_endpoint;
            let taken = move || {
                let taken = per_endpoint.saturating_sub(pool.available_permits());
                let taken = u64::try_from(taken).unwrap_or(u64::MAX);
                // A place taken is a request in flight: all of what is held is in use.
                (taken, taken)
            };
            manager.watch(tierstore_limits::Resource::S3Connections, Arc::new(taken));
        }
    }

    /// The places of endpoint `index` taken now.
    fn held(&self, index: usize) -> usize {
        let shared = &*self.shared;
        let free = shared.endpoints[index].1.available_permits();
        shared.per_endpoint.saturating_sub(free)
    }

    /// Tells the manager the pools report to, if any, of a request that waited for a place
    /// (`refused` false) or was refused one. Atomics alone: no lock of the manager.
    #[cfg(feature = "limits")]
    fn tell(&self, refused: bool) {
        let Some(manager) = self.shared.report.get() else {
            return;
        };
        let resource = tierstore_limits::Resource::S3Connections;
        if refused {
            manager.note_refusal(resource);
        } else {
            manager.note_wait(resource);
        }
    }

    /// Without the feature `limits` the pools report to no manager.
    #[cfg(not(feature = "limits"))]
    fn tell(&self, _refused: bool) {}

    /// What the connections are doing now: those of every store that shares them.
    #[must_use]
    pub fn counts(&self) -> ConnectionCounts {
        let shared = &*self.shared;
        ConnectionCounts {
            per_endpoint: shared.per_endpoint,
            in_use: shared
                .endpoints
                .iter()
                .map(|(endpoint, pool)| {
                    let free = pool.available_permits();
                    (endpoint.clone(), shared.per_endpoint.saturating_sub(free))
                })
                .collect(),
            waiting: shared.waiting.load(Ordering::Acquire),
            waiting_limit: shared.most_waiting,
            queue_full: shared.queue_full.load(Ordering::Relaxed),
            waited_out: shared.waited_out.load(Ordering::Relaxed),
        }
    }
}

#[cfg(test)]
mod tests;
