//! The size of the put ingest's queue, which the cache shows on `/metricz` (`metrics.rs`) beside
//! the other bounds of the node. The put ingest (`put_ingest`) bounds the files that wait for a
//! put; the cache is what it reaches and what `/metricz` renders, so the size is kept here.
//!
//! Families:
//!
//! - `tierstore_put_ingest_queued` (a gauge): the files waiting for one of the puts to end.
//! - `tierstore_put_ingest_queue_full_total` (a counter): the files not queued for want of room,
//!   left on disk for the next scan.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::LocalCache;

/// The gauge of the files waiting for a put.
const QUEUED: &str = "tierstore_put_ingest_queued";

/// The counter of the files not queued.
const QUEUE_FULL: &str = "tierstore_put_ingest_queue_full_total";

/// The size of the node's put ingest queue.
#[derive(Debug, Default)]
pub(in crate::server) struct IngestGauges {
    queued: AtomicU64,
    queue_full: AtomicU64,
}

impl IngestGauges {
    /// Says that `queued` files wait for a put.
    pub(in crate::server) fn set_queued(&self, queued: usize) {
        self.queued.store(queued as u64, Ordering::Release);
    }

    /// Counts a file not queued for want of room.
    pub(in crate::server) fn count_queue_full(&self) {
        self.queue_full.fetch_add(1, Ordering::Relaxed);
    }

    /// The files queued now, and the files not queued so far.
    #[cfg(test)]
    pub(in crate::server) fn queue(&self) -> (u64, u64) {
        (
            self.queued.load(Ordering::Acquire),
            self.queue_full.load(Ordering::Relaxed),
        )
    }

    /// The families on `/metricz` (module docs).
    pub(in crate::server) fn render(&self) -> String {
        let queued = self.queued.load(Ordering::Acquire);
        let queue_full = self.queue_full.load(Ordering::Acquire);
        format!(
            "# TYPE {QUEUED} gauge\n{QUEUED} {queued}\n\
             # TYPE {QUEUE_FULL} counter\n{QUEUE_FULL} {queue_full}\n"
        )
    }
}

impl LocalCache {
    /// The size of the node's put ingest queue (module docs).
    pub(in crate::server) fn ingest_gauges(&self) -> Arc<IngestGauges> {
        Arc::clone(&self.inner.ingest_gauges)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Asserts that the gauge and the counter follow what they are told and that the families
    /// render in full, by exact equality.
    #[test]
    fn the_sizes_follow_what_they_are_told_and_render_in_full() {
        let gauges = IngestGauges::default();
        gauges.set_queued(5);
        gauges.count_queue_full();
        gauges.count_queue_full();
        assert_eq!(gauges.queue(), (5, 2));
        assert_eq!(
            gauges.render(),
            "# TYPE tierstore_put_ingest_queued gauge\n\
             tierstore_put_ingest_queued 5\n\
             # TYPE tierstore_put_ingest_queue_full_total counter\n\
             tierstore_put_ingest_queue_full_total 2\n"
        );
    }
}
