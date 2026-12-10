//! The fetch engine's cell buffers as [`Resource::FetchBufferBytes`] of the process's resource
//! manager: the budget is the engine's pool (`EngineConfig::buffer_bytes`, in whole cells of
//! [`CELL_BYTES`], one at least), what is held the buffers in use now, all in use (a cell holds its
//! buffer from its first byte to the end of its publish, so the dirty bytes are part of it), and
//! the peak the engine records itself between two exports is the account's `in_use_peak`. The
//! pool's own gate admits and queues the cells as before: the manager reads, it does not admit.

use std::sync::Arc;

use tierstore_fetch::plan::CELL_BYTES;
use tierstore_fetch::{FetchEngine, Stats};
use tierstore_limits::{Manager, Resource};

use super::stack::engine_config;

/// The engine's counts now, or `None` once the engine is gone.
type Read = Arc<dyn Fn() -> Option<Stats> + Send + Sync>;

/// The bytes of `cells` buffers.
fn bytes(cells: u64) -> u64 {
    cells.saturating_mul(CELL_BYTES)
}

/// Reports `engine`, built with [`engine_config`], to `limits`, through a weak handle: an engine
/// dropped reads as holding nothing.
pub(super) fn report_engine(limits: &Manager, engine: &Arc<FetchEngine>) {
    let engine = Arc::downgrade(engine);
    let read: Read = Arc::new(move || engine.upgrade().map(|engine| engine.stats()));
    report(limits, engine_config().buffer_bytes, read);
}

/// Reports the buffers of a pool of `buffer_bytes`, whose counts `read` gives, to `limits`
/// (module docs).
fn report(limits: &Manager, buffer_bytes: u64, read: Read) {
    // Filled in by the next commit.
    if std::hint::black_box(true) {
        return;
    }
    let budget = bytes((buffer_bytes / CELL_BYTES).max(1));
    limits.set_budget(Resource::FetchBufferBytes, budget);
    let now = Arc::clone(&read);
    let held = move || {
        let held = now().map_or(0, |stats| bytes(stats.buffers));
        (held, held)
    };
    limits.watch(Resource::FetchBufferBytes, Arc::new(held));
    let peak = move || read().map_or(0, |stats| bytes(stats.buffers_peak));
    limits.watch_peak(Resource::FetchBufferBytes, Arc::new(peak));
}

#[cfg(test)]
#[path = "fetch_limits_tests.rs"]
mod tests;
