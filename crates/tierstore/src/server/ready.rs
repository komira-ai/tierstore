//! The making of a [`Server`], and the answer of `/readyz` before the drain: 200 with `ready` (and
//! a build node's cache mode), or 503 with the reason the server's [`ReadyCheck`] gives. Moved here
//! from `server/mod.rs`, which keeps the probe that calls it.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize};

use hyper::StatusCode;
use tokio::sync::{Notify, Semaphore};

use super::drain::Drain;
use super::{Server, ServerConfig, front_counts};
use crate::Backend;

/// Why a node that has not begun its drain is not ready all the same (`not mounted: <mount
/// point>`), or none when it is: what `/readyz` asks of a part of the process beside the server,
/// the watch of a Mac's mount (`treefs/nfs/watch.rs`).
pub(crate) type ReadyCheck = Arc<dyn Fn() -> Option<String> + Send + Sync>;

impl Server {
    /// A server over `backend`.
    #[must_use]
    pub fn new(backend: Arc<dyn Backend>, config: ServerConfig) -> Arc<Self> {
        Self::with_ready_check(backend, config, None)
    }

    /// A server over `backend` whose `/readyz` also asks `ready_check`: a 503 with its reason
    /// while it gives one.
    pub(crate) fn with_ready_check(
        backend: Arc<dyn Backend>,
        config: ServerConfig,
        ready_check: Option<ReadyCheck>,
    ) -> Arc<Self> {
        Arc::new(Self {
            puts: Arc::new(Semaphore::new(config.max_concurrent_puts)),
            reads: Arc::new(Semaphore::new(config.max_concurrent_reads)),
            drain: Arc::new(Drain::new(config.header_timeout, Arc::default())),
            backend,
            started: config.clock.now(),
            config,
            drain_requested: Notify::new(),
            inflight: AtomicUsize::new(0),
            open: AtomicUsize::new(0),
            next_request: AtomicU64::new(1),
            counts: front_counts::FrontCounts::default(),
            ready_check,
        })
    }

    /// The answer of `/readyz` before the drain: 503 with the reason the ready check gives, or 200
    /// with [`Server::ready_text`].
    pub(super) fn ready_answer(&self) -> (StatusCode, String) {
        match self.ready_check.as_ref().and_then(|check| check()) {
            Some(why) => (StatusCode::SERVICE_UNAVAILABLE, why),
            None => (StatusCode::OK, self.ready_text()),
        }
    }

    /// The body of a 200 from `/readyz`: `ready`, and for a build node the mode of its cache,
    /// `ready read-only` or `ready read-write` (see [`local_cache::Mode`]). The status does not
    /// depend on the mode: a read-only node serves.
    ///
    /// [`local_cache::Mode`]: super::local_cache::Mode
    fn ready_text(&self) -> String {
        match &self.config.cache {
            Some(cache) => format!("ready {}", cache.mode().as_str()),
            None => "ready".to_owned(),
        }
    }
}

#[cfg(test)]
#[path = "ready_check_tests.rs"]
mod tests;
