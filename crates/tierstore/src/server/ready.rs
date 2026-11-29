//! What the probes and the tests read of a [`Server`]: whether it is ready, its counts (moved here
//! unchanged from `server/mod.rs`), and its ready check: what else `/readyz` asks before it says
//! 200, and its answer before the drain, 200 with `ready` (and a build node's cache mode,
//! `Server::ready_text` in `server/mod.rs`) or 503 with the reason the check gives.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use hyper::StatusCode;

use super::{Server, ServerConfig};
use crate::Backend;

/// Why a node that has not begun its drain is not ready all the same (`not mounted: <mount
/// point>`), or none when it is: what `/readyz` asks of a part of the process beside the server,
/// the watch of a Mac's mount (`treefs/nfs/watch.rs`).
pub(crate) type ReadyCheck = Arc<dyn Fn() -> Option<String> + Send + Sync>;

impl Server {
    /// A server over `backend` whose `/readyz` also asks `ready_check`: a 503 with its reason
    /// while it gives one; its `/metricz` shows the figures `process` reads (`process.rs`).
    pub(crate) fn with_ready_check(
        backend: Arc<dyn Backend>,
        config: ServerConfig,
        ready_check: Option<ReadyCheck>,
        process: super::process::Source,
    ) -> Arc<Self> {
        Arc::new(Self::made(backend, config, ready_check, process))
    }

    /// Whether the server is serving: the drain has not begun. `/readyz` says 200 then, unless
    /// the server's ready check gives a reason not to (`Server::with_ready_check`).
    #[must_use]
    pub fn is_ready(&self) -> bool {
        self.drain.is_ready()
    }

    /// The requests being answered now.
    #[must_use]
    pub fn in_flight(&self) -> usize {
        self.inflight.load(Ordering::SeqCst)
    }

    /// The streamed bodies that may still be taken at once. For tests and probes; not a stable API.
    #[doc(hidden)]
    #[must_use]
    pub fn put_permits_free(&self) -> usize {
        self.puts.available_permits()
    }

    /// The connections that are open now, those that wait for a request included.
    #[must_use]
    pub fn open_connections(&self) -> usize {
        self.open.load(Ordering::SeqCst)
    }

    /// The connections the drain closed that still wait for their peer to close its end: the
    /// server has shut its end for writing and is reading what the peer still sends.
    #[must_use]
    pub fn lingering_connections(&self) -> usize {
        self.drain.lingering()
    }

    /// The answer of `/readyz` before the drain: 503 with the reason the ready check gives, or 200
    /// with the server's ready text.
    pub(super) fn ready_answer(&self) -> (StatusCode, String) {
        match self.ready_check.as_ref().and_then(|check| check()) {
            Some(why) => (StatusCode::SERVICE_UNAVAILABLE, why),
            None => (StatusCode::OK, self.ready_text()),
        }
    }
}

#[cfg(test)]
#[path = "ready_check_tests.rs"]
mod tests;
