//! What the requests of the S3 front may hold in memory at once, how a request over a bound is
//! answered, and where each bound shows on `/metricz`: the connections, the reads and the detached
//! calls as rows of the process's resource manager (`tierstore_resource_*`, `limits.rs`), the
//! bodies as gauges of their own.
//!
//! - **Connections.** At most [`ServerConfig::max_connections`] (`server.max_connections`) are
//!   open at once. The accept loop takes the next connection only once fewer than that are open,
//!   so a client over the bound waits in the listening socket's queue (`server.listen_backlog`),
//!   as for a process that is slow to accept; nothing is refused or reset. Each open connection
//!   holds its task, hyper's buffers and the request on it. The connections that the closing door
//!   of a drain takes are not held to the bound: it closes them. With the process's resource
//!   manager (`config.limits`), the open connections are what the manager shows held, all in use,
//!   of the front connections (`tierstore_resource_held{resource="front_connections"}`), read when
//!   `/metricz` is rendered, and each time the accept loop finds the most open and waits is
//!   counted there as a wait (`tierstore_resource_waits_total`), never as a refusal. The OCI front
//!   reports into the same account (`oci/listener.rs`).
//! - **Reads.** At most [`ServerConfig::max_concurrent_reads`] (`server.max_concurrent_reads`)
//!   GETs of an object hold a permit at once, from before the object is opened until the body of
//!   the answer ends, fails or is dropped with its connection. A read holds what its backend
//!   streams it by, up to two chunks (on a cache node, two of `fill_chunk`, 8 MiB each). A GET
//!   that finds every permit taken is answered 503 `SlowDown` with `Retry-After`, nothing is
//!   opened. With the process's resource manager, the reads are the bytes of
//!   [`Resource::ConcurrentReadBytes`]: the budget is the permits times [`READ_BYTES`], what is
//!   held the permits taken times it, read when `/metricz` is rendered, and a GET refused is
//!   counted there as a refusal.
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
//!   `SlowDown` with `Retry-After`, before anything is called. With the process's resource
//!   manager, the slots taken are what it shows held of [`Resource::DetachedSlots`] and a request
//!   refused is counted there as a refusal (`detached.rs`).
//!
//! The limit of the bodies, as the server was started with it, is a gauge beside the one of what is
//! held now, so that a use near its limit shows before a refusal: `tierstore_s3_bodies_limit`
//! (`server.max_concurrent_puts`).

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

/// The gauge of the bodies, streamed or held whole, that hold a permit.
const BODIES_IN_FLIGHT: &str = "tierstore_s3_bodies_in_flight";

/// The gauge of the bodies that wait for a permit.
const BODIES_WAITING: &str = "tierstore_s3_bodies_waiting";

/// The gauge of the most bodies that hold a permit at once.
const BODIES_LIMIT: &str = "tierstore_s3_bodies_limit";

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

    /// The permit of a GET of an object, held by the body of its answer: 503 `SlowDown`, counted
    /// as a refusal of the manager when the server has one, if every one of
    /// [`ServerConfig::max_concurrent_reads`] is taken.
    pub(super) fn read_permit(&self) -> Result<OwnedSemaphorePermit, S3Error> {
        Arc::clone(&self.reads).try_acquire_owned().map_err(|_| {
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
    /// `metricz.rs` prints): the failed puts, and the gauges of the bodies and of their limit
    /// (module docs).
    pub(super) fn front_families(&self) -> String {
        let mut text = self.put_failure_family();
        let held = self
            .config
            .max_concurrent_puts
            .saturating_sub(self.puts.free_count());
        text.push_str(&bound_families(held, self.puts.waiting()));
        text.push_str(&limit_families(self.config.max_concurrent_puts));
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

/// The text of the gauges of the bodies: those that hold a slot (`held`) and those that wait for
/// one (`waiting`).
pub(super) fn bound_families(held: usize, waiting: usize) -> String {
    format!(
        "# TYPE {BODIES_IN_FLIGHT} gauge\n{BODIES_IN_FLIGHT} {held}\n\
         # TYPE {BODIES_WAITING} gauge\n{BODIES_WAITING} {waiting}\n"
    )
}

/// The text of the gauge of the limit of the bodies: the most `bodies` that hold a permit.
pub(super) fn limit_families(bodies: usize) -> String {
    format!("# TYPE {BODIES_LIMIT} gauge\n{BODIES_LIMIT} {bodies}\n")
}

#[cfg(test)]
#[path = "bounds_tests.rs"]
mod tests;
