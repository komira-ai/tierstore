//! What the put ingest may hold in memory at once. Every bound is a constant here, and the tests
//! give smaller ones through [`Bounds`].
//!
//! - The ledger holds at most [`MOST_NAMES_PER_JOB`] names of one job's directory and
//!   [`MOST_NAMES`] in all, declarations and committed files with no declaration together. A name
//!   past a bound is not recorded and is counted: the file, or the `.part` name that declares it,
//!   stays on disk, and the next whole scan finds it again.
//! - The queue of files waiting for one of the [`MOST_PUTS`](super::MOST_PUTS) puts holds at most
//!   [`MOST_QUEUED`] files. A file past it is not queued and is counted; it stays on disk and the
//!   next whole scan finds it again.
//! - A whole scan holds at most [`MOST_SCAN_DIRS`] directories (builds and jobs together) and
//!   [`MOST_NAMES`] names, and at most [`MOST_NAMES_PER_JOB`] names of one job's directory. A scan
//!   that stops at a bound is truncated and counted; it forgets nothing (`Run::scan`).
//!
//! The gauges and counters are on `/metricz` (`local_cache/ingest_gauges.rs`).

/// The most names of one job's directory the ledger records and a scan reads. A job commits tens of
/// objects; each entry of the ledger is about 300 bytes (the directory, the name and the digest,
/// and the map's own), so a directory at the bound holds about 300 KiB.
pub(super) const MOST_NAMES_PER_JOB: usize = 1024;

/// The most names the ledger records in all, in each of its two maps, and a scan reads in all: 64
/// times the bound of one directory, about 20 MiB of entries in each map at the bound.
pub(super) const MOST_NAMES: usize = 65_536;

/// The most files that wait for a put: each is a directory and a name, about 200 bytes, so the
/// queue holds at most about 800 KiB. A build node starts about 300 jobs a minute, and each commits
/// tens of objects, so the queue holds a few hundred files at most while the upstream is slow.
pub(super) const MOST_QUEUED: usize = 4096;

/// The most directories a whole scan holds, builds and jobs together: a directory is about 250
/// bytes (its key and what it holds), so a scan holds at most about 25 MB of them. A directory not
/// changed for [`ABANDONED_MS`](super::ABANDONED_MS) is removed, so a node that starts about
/// 300 jobs a minute has at most some hundred thousand live ones only if jobs never end.
pub(super) const MOST_SCAN_DIRS: usize = 100_000;

/// The bounds of one ingest.
#[derive(Clone, Copy, Debug)]
pub(super) struct Bounds {
    /// The most names of one directory (see [`MOST_NAMES_PER_JOB`]).
    pub(super) per_job: usize,
    /// The most names in all (see [`MOST_NAMES`]).
    pub(super) names: usize,
    /// The most files queued (see [`MOST_QUEUED`]).
    pub(super) queued: usize,
    /// The most directories of a scan (see [`MOST_SCAN_DIRS`]).
    pub(super) dirs: usize,
}

impl Default for Bounds {
    fn default() -> Self {
        Self {
            per_job: MOST_NAMES_PER_JOB,
            names: MOST_NAMES,
            queued: MOST_QUEUED,
            dirs: MOST_SCAN_DIRS,
        }
    }
}
