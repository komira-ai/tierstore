//! What the put ingest may hold in memory at once. The bound is a constant here, and the tests
//! give a smaller one through [`Bounds`].
//!
//! The queue of files waiting for one of the [`MOST_PUTS`](super::MOST_PUTS) puts holds at most
//! [`MOST_QUEUED`] files. A file past it is not queued and is counted; it stays on disk, and the
//! next whole scan (`SCAN_EVERY`) offers it again, and puts it once a slot is free. Nothing is
//! removed for it.
//!
//! The ledger and a whole scan are not bounded: a bound there would let a committed file be seen
//! while its `.part` declaration is not, and the file would be refused and removed. The queue's
//! size is on `/metricz` (`local_cache/ingest_gauges.rs`).

/// The most files that wait for a put: each is a directory and a name, about 200 bytes, so the
/// queue holds at most about 800 KiB. A build node starts about 300 jobs a minute, and each commits
/// tens of objects, so the queue holds a few hundred files at most while the upstream is slow.
pub(super) const MOST_QUEUED: usize = 4096;

/// The bounds of one ingest.
#[derive(Clone, Copy, Debug)]
pub(super) struct Bounds {
    /// The most files queued (see [`MOST_QUEUED`]).
    pub(super) queued: usize,
}

impl Default for Bounds {
    fn default() -> Self {
        Self {
            queued: MOST_QUEUED,
        }
    }
}
