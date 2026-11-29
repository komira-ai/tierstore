//! The ready check of a [`Server`]: what else `/readyz` asks before it says 200, and its answer
//! before the drain, 200 with `ready` (and a build node's cache mode, `Server::ready_text` in
//! `server/mod.rs`) or 503 with the reason the check gives.

use std::sync::Arc;

use hyper::StatusCode;

use super::{Server, ServerConfig};
use crate::Backend;

/// Why a node that has not begun its drain is not ready all the same (`not mounted: <mount
/// point>`), or none when it is: what `/readyz` asks of a part of the process beside the server,
/// the watch of a Mac's mount (`treefs/nfs/watch.rs`).
pub(crate) type ReadyCheck = Arc<dyn Fn() -> Option<String> + Send + Sync>;

impl Server {
    /// A server over `backend` whose `/readyz` also asks `ready_check`: a 503 with its reason
    /// while it gives one.
    pub(crate) fn with_ready_check(
        backend: Arc<dyn Backend>,
        config: ServerConfig,
        ready_check: Option<ReadyCheck>,
    ) -> Arc<Self> {
        Arc::new(Self::made(backend, config, ready_check))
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
