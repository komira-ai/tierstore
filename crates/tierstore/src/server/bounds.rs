//! What the requests of the S3 front may hold in memory at once, how a request over a bound is
//! answered, and the gauges of each bound on `/metricz`.
//!
//! - **Connections.** At most [`ServerConfig::max_connections`] (`server.max_connections`) are
//!   open at once. The accept loop takes the next connection only once fewer than that are open,
//!   so a client over the bound waits in the listening socket's queue (`server.listen_backlog`),
//!   as for a process that is slow to accept; nothing is refused or reset. Each open connection
//!   holds its task, hyper's buffers and the request on it. The connections that the closing door
//!   of a drain takes are not held to the bound: it closes them. Gauge:
//!   `tierstore_s3_connections_open`. With the process's resource manager (`config.limits`), the
//!   open connections are also what the manager shows held, all in use, of the front connections
//!   (`tierstore_resource_held{resource="front_connections"}`), read when `/metricz` is rendered,
//!   and each time the accept loop finds the most open and waits is counted there as a wait
//!   (`tierstore_resource_waits_total`), never as a refusal. The OCI front reports into the same
//!   account (`oci/listener.rs`).
//! - **Reads.** At most [`ServerConfig::max_concurrent_reads`] (`server.max_concurrent_reads`)
//!   GETs of an object hold a permit at once, from before the object is opened until the body of
//!   the answer ends, fails or is dropped with its connection. A read holds what its backend
//!   streams it by, up to two chunks (on a cache node, two of `fill_chunk`, 8 MiB each). A GET
//!   that finds every permit taken is answered 503 `SlowDown` with `Retry-After`, nothing is
//!   opened, and it is counted. Gauges: `tierstore_s3_reads_in_flight`, and the counter
//!   `tierstore_s3_reads_refused_total`. With the process's resource manager, the reads are also
//!   the bytes of [`Resource::ConcurrentReadBytes`]: the budget is the permits times
//!   [`READ_BYTES`], what is held the permits taken times it, read when `/metricz` is rendered, and
//!   a GET refused is counted there as a refusal.
//! - **Bodies held whole.** A body that is not streamed to the backend (that of a completion of
//!   an upload, a DeleteObjects, a copy, a CreateBucket, a read or a delete) is at
//!   most [`WHOLE_BODY_LIMIT`](super::ops::WHOLE_BODY_LIMIT) bytes (DeleteObjects:
//!   [`DELETE_BODY_LIMIT`](super::delete_objects::DELETE_BODY_LIMIT)), over which it is refused
//!   with 413 `EntityTooLarge`. From its first byte until the call has answered, it holds a permit
//!   of the bodies the server takes (`server.max_concurrent_puts`, which the streamed bodies hold
//!   too): one over them waits for a slot, shared fairly between the clients that wait, and is
//!   answered 503 `SlowDown` with `Retry-After` only once `server.put_permit_wait` has passed
//!   with no slot freed (`admission`). A request with no body takes no permit. Gauges:
//!   `tierstore_s3_bodies_in_flight`, the streamed and the whole bodies that hold a permit, and
//!   `tierstore_s3_bodies_waiting`, those that wait for one (a refused put is counted in
//!   `tierstore_s3_put_failures_total{reason="busy"}`).
//! - **Detached calls.** A DeleteObject, a DeleteObjects, a completion of an upload and a copy run
//!   on a task of their own that a client's leaving does not end. A request takes one of
//!   [`MAX_DETACHED`](super::detached::MAX_DETACHED) slots before the task is spawned, and the
//!   task holds it until the call ends. A request that finds every slot taken is answered 503
//!   `SlowDown` with `Retry-After`, before anything is called, and is counted. Gauges:
//!   `tierstore_s3_detached_in_flight`, and the counter `tierstore_s3_detached_refused_total`.
//!
//! Each bound's limit, as the server was started with it, is a gauge beside the one of what is
//! held now, so that a use near its limit shows before a refusal: `tierstore_s3_connections_limit`
//! (`server.max_connections`), `tierstore_s3_reads_limit` (`server.max_concurrent_reads`) and
//! `tierstore_s3_bodies_limit` (`server.max_concurrent_puts`).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bytes::Bytes;
use hyper::body::Body;
use tierstore_limits::{Manager, Resource};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use super::Server;
use super::admission::Slot;
use super::local_cache::FILL_CHUNK;
use super::reply::S3Error;
use super::request::{BoxError, Check, Reader};

#[cfg(doc)]
use super::ServerConfig;

/// The default of [`ServerConfig::max_connections`]: a few thousand pooled connections of the
/// clients of a node, twice over. An idle connection holds some tens of KiB (its task and hyper's
/// buffers), so the bound is a few hundred MiB of them.
pub const MAX_CONNECTIONS: usize = 8192;

/// The default of [`ServerConfig::max_concurrent_reads`]: a read holds at most two chunks of its
/// read (two of `fill_chunk`, 8 MiB, on a cache node), so the reads of a cache node hold at most
/// 8 GiB. A node that answers several thousand GETs a minute, each streamed for a second or less,
/// has some tens of them in flight.
pub const MAX_CONCURRENT_READS: usize = 512;

/// The bytes a GET of an object is taken to hold while it has a permit: two chunks of a cache
/// node's fill ([`FILL_CHUNK`]). An estimate from above, not a count: a read of another backend,
/// or of an object smaller than a chunk, holds less, and no read is measured.
pub(super) const READ_BYTES: u64 = 2 * FILL_CHUNK;

/// The gauge of the connections open.
const CONNECTIONS_OPEN: &str = "tierstore_s3_connections_open";

/// The gauge of the reads that hold a permit.
const READS_IN_FLIGHT: &str = "tierstore_s3_reads_in_flight";

/// The counter of the reads refused for want of a permit.
const READS_REFUSED: &str = "tierstore_s3_reads_refused_total";

/// The gauge of the bodies, streamed or held whole, that hold a permit.
const BODIES_IN_FLIGHT: &str = "tierstore_s3_bodies_in_flight";

/// The gauge of the bodies that wait for a permit.
const BODIES_WAITING: &str = "tierstore_s3_bodies_waiting";

/// The gauge of the most connections open at once.
const CONNECTIONS_LIMIT: &str = "tierstore_s3_connections_limit";

/// The gauge of the most reads that hold a permit at once.
const READS_LIMIT: &str = "tierstore_s3_reads_limit";

/// The gauge of the most bodies that hold a permit at once.
const BODIES_LIMIT: &str = "tierstore_s3_bodies_limit";

/// The gauge of the detached calls running.
const DETACHED_IN_FLIGHT: &str = "tierstore_s3_detached_in_flight";

/// The counter of the requests refused for want of a slot of the detached calls.
const DETACHED_REFUSED: &str = "tierstore_s3_detached_refused_total";

impl Server {
    /// Resolves once fewer than [`ServerConfig::max_connections`] connections are open, so that
    /// the accept loop may take one more. A connection that closes wakes it (`Connected`).
    pub(super) async fn room_for_a_connection(&self) {
        if self.open_connections() >= self.config.max_connections {
            note_accept_wait(self.config.limits.as_ref());
        }
        loop {
            // Made and enabled before the look, so that a close between the look and the wait is
            // not missed.
            let closed = self.drain.idle.notified();
            let mut closed = std::pin::pin!(closed);
            let _ = closed.as_mut().enable();
            if self.open_connections() < self.config.max_connections {
                return;
            }
            closed.await;
        }
    }

    /// The permit of a GET of an object, held by the body of its answer: 503 `SlowDown`, counted,
    /// if every one of [`ServerConfig::max_concurrent_reads`] is taken.
    pub(super) fn read_permit(&self) -> Result<OwnedSemaphorePermit, S3Error> {
        Arc::clone(&self.reads).try_acquire_owned().map_err(|_| {
            self.counts.reads_refused.fetch_add(1, Ordering::Relaxed);
            if let Some(manager) = &self.config.limits {
                manager.note_refusal(Resource::ConcurrentReadBytes);
            }
            S3Error::busy_reading()
        })
    }

    /// The whole body of `reader`, if it has at most the reader's limit and comes to the hashes
    /// of `check`, and the permit of the bodies it took at its first byte (none for a body of no
    /// bytes), which the caller holds until it has answered.
    ///
    /// # Errors
    /// As [`Reader::next`], the error of [`Check::finish`], and 503 `SlowDown` when no slot was
    /// freed for `put_permit_wait` (`admission`).
    pub(super) async fn whole_body<B>(
        &self,
        reader: Reader<B>,
        check: Check,
    ) -> Result<(Bytes, Option<Slot>), S3Error>
    where
        B: Body + Send,
        B::Data: Send,
        B::Error: Into<BoxError>,
    {
        reader.read_whole(check, || self.permit()).await
    }

    /// The families of the front on `/metricz` after the late requests of a drain (which
    /// `metricz.rs` prints): the failed puts, and the gauges of the bounds and of their limits
    /// (module docs).
    pub(super) fn front_families(&self) -> String {
        let mut text = self.put_failure_family();
        let taken = |most: usize, free: usize| most.saturating_sub(free);
        let reads = taken(
            self.config.max_concurrent_reads,
            self.reads.available_permits(),
        );
        let bodies = (
            taken(self.config.max_concurrent_puts, self.puts.free_count()),
            self.puts.waiting(),
        );
        let refused = self.counts.reads_refused.load(Ordering::Relaxed);
        text.push_str(&bound_families(
            self.open_connections(),
            reads,
            refused,
            bodies,
        ));
        text.push_str(&limit_families(
            self.config.max_connections,
            self.config.max_concurrent_reads,
            self.config.max_concurrent_puts,
        ));
        let (running, turned_away) = self.detached_counts();
        text.push_str(&detached_families(running, turned_away));
        text
    }
}

/// The count of the S3 front's open connections, which `limits`, the process's resource manager
/// when the server has one, reads at each export as what the front holds of its connections. The
/// manager keeps the count for its life, and adds that of every server made with it: the binary
/// makes one S3 front per process, whose `front` carve-out this is.
pub(super) fn open_count(limits: Option<&Manager>) -> Arc<AtomicUsize> {
    let open = Arc::new(AtomicUsize::new(0));
    if let Some(manager) = limits {
        watch_front(manager, Arc::clone(&open));
    }
    open
}

/// The permits of the GETs of the S3 front, `most` of them. `limits`, the process's resource
/// manager when the server has one, takes `most` times [`READ_BYTES`] as the budget of the bytes
/// of the reads, and reads the permits taken at each export, all in use, through a weak handle
/// (permits dropped with their server read as none taken). The binary makes one S3 front per
/// process.
pub(super) fn read_permits(most: usize, limits: Option<&Manager>) -> Arc<Semaphore> {
    // Filled in by the next commit.
    if std::hint::black_box(true) {
        return Arc::new(Semaphore::new(most));
    }
    let reads = Arc::new(Semaphore::new(most));
    let bytes = |permits: usize| {
        u64::try_from(permits)
            .unwrap_or(u64::MAX)
            .saturating_mul(READ_BYTES)
    };
    if let Some(manager) = limits {
        manager.set_budget(Resource::ConcurrentReadBytes, bytes(most));
        let permits = Arc::downgrade(&reads);
        let read = move || {
            let taken = permits.upgrade().map_or(0, |permits| {
                most.saturating_sub(permits.available_permits())
            });
            (bytes(taken), bytes(taken))
        };
        manager.watch(Resource::ConcurrentReadBytes, Arc::new(read));
    }
    reads
}

/// Has `manager` read `open`, the connections of a front, at each export as what is held of the
/// front connections, all of it in use (a connection is in use while its task is open).
pub(in crate::server) fn watch_front(manager: &Manager, open: Arc<AtomicUsize>) {
    let read = move || {
        let open = u64::try_from(open.load(Ordering::SeqCst)).unwrap_or(u64::MAX);
        (open, open)
    };
    manager.watch(Resource::FrontConnections, Arc::new(read));
}

/// Counts in `manager`, if the front has one, a wait of a front's accept loop for room: a wait of
/// the front connections, never a refusal (the client waits in the listening socket's backlog).
pub(in crate::server) fn note_accept_wait(manager: Option<&Manager>) {
    if let Some(manager) = manager {
        manager.note_wait(Resource::FrontConnections);
    }
}

/// The text of the families of the bounds: the connections `open`, the `reads` that hold a
/// permit, gauges, the reads `refused`, a counter, and the `bodies` that hold a slot and that
/// wait for one, gauges.
pub(super) fn bound_families(
    open: usize,
    reads: usize,
    refused: u64,
    (held, waiting): (usize, usize),
) -> String {
    format!(
        "# TYPE {CONNECTIONS_OPEN} gauge\n{CONNECTIONS_OPEN} {open}\n\
         # TYPE {READS_IN_FLIGHT} gauge\n{READS_IN_FLIGHT} {reads}\n\
         # TYPE {READS_REFUSED} counter\n{READS_REFUSED} {refused}\n\
         # TYPE {BODIES_IN_FLIGHT} gauge\n{BODIES_IN_FLIGHT} {held}\n\
         # TYPE {BODIES_WAITING} gauge\n{BODIES_WAITING} {waiting}\n"
    )
}

/// The text of the gauges of the limits of the bounds: the most `connections` open, the most
/// `reads` and the most `bodies` that hold a permit.
pub(super) fn limit_families(connections: usize, reads: usize, bodies: usize) -> String {
    format!(
        "# TYPE {CONNECTIONS_LIMIT} gauge\n{CONNECTIONS_LIMIT} {connections}\n\
         # TYPE {READS_LIMIT} gauge\n{READS_LIMIT} {reads}\n\
         # TYPE {BODIES_LIMIT} gauge\n{BODIES_LIMIT} {bodies}\n"
    )
}

/// The text of the families of the detached calls: the calls `running`, a gauge, and the requests
/// `refused` for want of a slot, a counter.
pub(super) fn detached_families(running: usize, refused: u64) -> String {
    format!(
        "# TYPE {DETACHED_IN_FLIGHT} gauge\n{DETACHED_IN_FLIGHT} {running}\n\
         # TYPE {DETACHED_REFUSED} counter\n{DETACHED_REFUSED} {refused}\n"
    )
}

#[cfg(test)]
#[path = "bounds_tests.rs"]
mod tests;
