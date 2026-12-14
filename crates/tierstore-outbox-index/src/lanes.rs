//! The lanes the index knows of, and the rule that says which sealed lane is compacted.

use std::collections::BTreeSet;

use crate::types::Seq;

/// A sealed lane is compacted when its live records take at most one part in this many of its
/// file (`docs/design/ack-levels.md` 7.3: "a file whose remaining live records are only a few").
/// So compaction writes at most a sixteenth of a lane file forward to free all of it.
pub const COMPACT_LIVE_DIVISOR: u64 = 16;

/// One lane file, while one of its records is in the index or until its writer seals it.
#[derive(Debug, Default)]
pub(crate) struct Lane {
    /// The records of the index that lie in this lane.
    pub(crate) seqs: BTreeSet<Seq>,
    /// The file's length, once its writer sealed it: no record is appended to it any more.
    pub(crate) sealed: Option<u64>,
}

/// What [`wants_compaction`] reads of a sealed lane's live records.
#[derive(Debug, Default)]
pub(crate) struct Live {
    /// How many there are.
    pub(crate) records: usize,
    /// How many of them are kept or fenced.
    pub(crate) kept: usize,
    /// Whether a copy of one is in flight, reading the lane.
    pub(crate) copying: bool,
    /// Their bytes in the lane.
    pub(crate) bytes: u64,
}

/// Whether a sealed lane of `file_bytes` with these live records is compacted: none of them is
/// being copied (a copy reads the lane), and they are only kept ones, or only a few.
pub(crate) fn wants_compaction(file_bytes: u64, live: &Live) -> bool {
    !live.copying
        && (live.kept == live.records
            || live.bytes.saturating_mul(COMPACT_LIVE_DIVISOR) <= file_bytes)
}
