//! The runtime a start serves on: tokio's multi-threaded runtime, its workers one to a CPU as
//! tokio's default has them, and at most `server.max_blocking_threads` blocking threads (64 if
//! not given; tokio's default is 512), each counted while it runs for
//! `tierstore_blocking_threads` (`crate::blocking`).

use std::sync::Arc;

use tokio::runtime::{Builder, Runtime};

use super::config::Settings;
use crate::blocking::{BlockingThreads, Slots};

/// The runtime whose blocking threads are at most `slots`' cap, each counted in `slots`.
///
/// # Errors
/// Why the runtime could not be built (a thread that could not start).
pub(super) fn serving(slots: &Arc<Slots>) -> std::io::Result<Runtime> {
    let (started, stopped) = (Arc::clone(slots), Arc::clone(slots));
    let runtime = Builder::new_multi_thread()
        .enable_all()
        .max_blocking_threads(slots.threads().get())
        .on_thread_start(move || started.count_thread(true))
        .on_thread_stop(move || stopped.count_thread(false))
        .build()?;
    slots.set_workers(runtime.metrics().num_workers());
    Ok(runtime)
}

impl Settings {
    /// `server.max_blocking_threads` of the file, whichever kind of node it makes.
    pub(super) fn blocking_threads(&self) -> BlockingThreads {
        match self {
            Self::Storage(cli) => cli.io_tuning.blocking_threads,
            Self::Cache(cache) => cache.front.io.blocking_threads,
            Self::Combined(combined) => combined.node.io_tuning.blocking_threads,
            Self::Cold(cold) => cold.front.io.blocking_threads,
        }
    }
}

/// The budgets of the process's resources, read at start beside the lanes of the blocking calls.
/// Declared here, not in `server/mod.rs`, which is at the line limit of a file.
#[path = "limits.rs"]
pub(super) mod limits;

#[cfg(test)]
#[path = "runtime_tests.rs"]
mod tests;
