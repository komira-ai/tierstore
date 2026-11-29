//! The sizes of what the put ingest and the hand-off's control socket hold in memory, which the
//! cache shows on `/metricz` (`metrics.rs`) beside the other bounds of the node. The put ingest
//! (`put_ingest`) and the offer of the hand-off (`handoff/offer.rs`) each have a bound on what
//! they hold; the cache is what both reach and what `/metricz` renders, so their sizes are kept
//! here.
//!
//! Families:
//!
//! - `tierstore_put_ingest_ledger_entries{kind}` (a gauge): the declarations (`declared`) and the
//!   committed files with no declaration yet (`undeclared`) the ledger holds.
//! - `tierstore_put_ingest_ledger_full_total` (a counter): the declarations and first findings of
//!   a name that the ledger did not record because a directory or the ledger was at its bound.
//! - `tierstore_put_ingest_queued` (a gauge): the files waiting for one of the puts to end.
//! - `tierstore_put_ingest_queue_full_total` (a counter): the files not queued for want of room,
//!   left on disk for the next scan.
//! - `tierstore_put_ingest_scan_dirs` (a gauge): the build and job directories the last whole
//!   scan held.
//! - `tierstore_put_ingest_scan_truncated_total` (a counter): the whole scans that stopped at
//!   their bound.
//! - `tierstore_handoff_sessions` (a gauge): the conversations of takers the control socket
//!   holds.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::LocalCache;

/// The gauge of the ledger's entries, by `kind`.
const LEDGER_ENTRIES: &str = "tierstore_put_ingest_ledger_entries";

/// The counter of the names the ledger did not record.
const LEDGER_FULL: &str = "tierstore_put_ingest_ledger_full_total";

/// The gauge of the files waiting for a put.
const QUEUED: &str = "tierstore_put_ingest_queued";

/// The counter of the files not queued.
const QUEUE_FULL: &str = "tierstore_put_ingest_queue_full_total";

/// The gauge of the directories the last whole scan held.
const SCAN_DIRS: &str = "tierstore_put_ingest_scan_dirs";

/// The counter of the whole scans that stopped at their bound.
const SCAN_TRUNCATED: &str = "tierstore_put_ingest_scan_truncated_total";

/// The gauge of the conversations the hand-off's control socket holds.
const HANDOFF_SESSIONS: &str = "tierstore_handoff_sessions";

/// The sizes of the node's put ingest and hand-off.
#[derive(Debug, Default)]
pub(in crate::server) struct IngestGauges {
    declared: AtomicU64,
    undeclared: AtomicU64,
    ledger_full: AtomicU64,
    queued: AtomicU64,
    queue_full: AtomicU64,
    scan_dirs: AtomicU64,
    scan_truncated: AtomicU64,
    handoff_sessions: AtomicU64,
}

impl IngestGauges {
    /// Says that the ledger holds `declared` declarations and `undeclared` files waiting for one,
    /// and has not recorded `full` names so far.
    pub(in crate::server) fn set_ledger(&self, declared: usize, undeclared: usize, full: u64) {
        self.declared.store(declared as u64, Ordering::Release);
        self.undeclared.store(undeclared as u64, Ordering::Release);
        self.ledger_full.store(full, Ordering::Release);
    }

    /// Says that `queued` files wait for a put.
    pub(in crate::server) fn set_queued(&self, queued: usize) {
        self.queued.store(queued as u64, Ordering::Release);
    }

    /// Counts a file not queued for want of room.
    pub(in crate::server) fn count_queue_full(&self) {
        self.queue_full.fetch_add(1, Ordering::Relaxed);
    }

    /// Says that the last whole scan held `dirs` directories.
    pub(in crate::server) fn set_scan_dirs(&self, dirs: usize) {
        self.scan_dirs.store(dirs as u64, Ordering::Release);
    }

    /// Counts a whole scan that stopped at its bound.
    pub(in crate::server) fn count_scan_truncated(&self) {
        self.scan_truncated.fetch_add(1, Ordering::Relaxed);
    }

    /// Says that the control socket holds `sessions` conversations.
    pub(in crate::server) fn set_handoff_sessions(&self, sessions: usize) {
        self.handoff_sessions
            .store(sessions as u64, Ordering::Release);
    }

    /// The conversations of the control socket held now.
    #[cfg(test)]
    pub(in crate::server) fn handoff_sessions(&self) -> u64 {
        self.handoff_sessions.load(Ordering::Acquire)
    }

    /// The files queued now, and the files not queued so far.
    #[cfg(test)]
    pub(in crate::server) fn queue(&self) -> (u64, u64) {
        (
            self.queued.load(Ordering::Acquire),
            self.queue_full.load(Ordering::Relaxed),
        )
    }

    /// The ledger's declarations and undeclared files now, and the names it did not record.
    #[cfg(test)]
    pub(in crate::server) fn ledger(&self) -> (u64, u64, u64) {
        (
            self.declared.load(Ordering::Acquire),
            self.undeclared.load(Ordering::Acquire),
            self.ledger_full.load(Ordering::Acquire),
        )
    }

    /// The directories of the last scan, and the scans that stopped at their bound.
    #[cfg(test)]
    pub(in crate::server) fn scan(&self) -> (u64, u64) {
        (
            self.scan_dirs.load(Ordering::Acquire),
            self.scan_truncated.load(Ordering::Relaxed),
        )
    }

    /// The families on `/metricz` (module docs).
    pub(in crate::server) fn render(&self) -> String {
        let load = |count: &AtomicU64| count.load(Ordering::Acquire);
        let (declared, undeclared) = (load(&self.declared), load(&self.undeclared));
        let (ledger_full, queued) = (load(&self.ledger_full), load(&self.queued));
        let (queue_full, dirs) = (load(&self.queue_full), load(&self.scan_dirs));
        let (truncated, sessions) = (load(&self.scan_truncated), load(&self.handoff_sessions));
        format!(
            "# TYPE {LEDGER_ENTRIES} gauge\n\
             {LEDGER_ENTRIES}{{kind=\"declared\"}} {declared}\n\
             {LEDGER_ENTRIES}{{kind=\"undeclared\"}} {undeclared}\n\
             # TYPE {LEDGER_FULL} counter\n{LEDGER_FULL} {ledger_full}\n\
             # TYPE {QUEUED} gauge\n{QUEUED} {queued}\n\
             # TYPE {QUEUE_FULL} counter\n{QUEUE_FULL} {queue_full}\n\
             # TYPE {SCAN_DIRS} gauge\n{SCAN_DIRS} {dirs}\n\
             # TYPE {SCAN_TRUNCATED} counter\n{SCAN_TRUNCATED} {truncated}\n\
             # TYPE {HANDOFF_SESSIONS} gauge\n{HANDOFF_SESSIONS} {sessions}\n"
        )
    }
}

impl LocalCache {
    /// The sizes of the node's put ingest and hand-off (module docs).
    pub(in crate::server) fn ingest_gauges(&self) -> Arc<IngestGauges> {
        Arc::clone(&self.inner.ingest_gauges)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Asserts that the gauges and counters follow what they are told and that the families
    /// render in full, by exact equality.
    #[test]
    fn the_sizes_follow_what_they_are_told_and_render_in_full() {
        let gauges = IngestGauges::default();
        gauges.set_ledger(3, 2, 7);
        gauges.set_queued(5);
        gauges.count_queue_full();
        gauges.count_queue_full();
        gauges.set_scan_dirs(11);
        gauges.count_scan_truncated();
        gauges.set_handoff_sessions(4);
        assert_eq!(gauges.ledger(), (3, 2, 7));
        assert_eq!(gauges.queue(), (5, 2));
        assert_eq!(gauges.scan(), (11, 1));
        assert_eq!(gauges.handoff_sessions(), 4);
        assert_eq!(
            gauges.render(),
            "# TYPE tierstore_put_ingest_ledger_entries gauge\n\
             tierstore_put_ingest_ledger_entries{kind=\"declared\"} 3\n\
             tierstore_put_ingest_ledger_entries{kind=\"undeclared\"} 2\n\
             # TYPE tierstore_put_ingest_ledger_full_total counter\n\
             tierstore_put_ingest_ledger_full_total 7\n\
             # TYPE tierstore_put_ingest_queued gauge\n\
             tierstore_put_ingest_queued 5\n\
             # TYPE tierstore_put_ingest_queue_full_total counter\n\
             tierstore_put_ingest_queue_full_total 2\n\
             # TYPE tierstore_put_ingest_scan_dirs gauge\n\
             tierstore_put_ingest_scan_dirs 11\n\
             # TYPE tierstore_put_ingest_scan_truncated_total counter\n\
             tierstore_put_ingest_scan_truncated_total 1\n\
             # TYPE tierstore_handoff_sessions gauge\n\
             tierstore_handoff_sessions 4\n"
        );
    }
}
