//! The outbox (`docs/design/ack-levels.md`, sections 6 to 8): the lane files (slice 1 of section
//! 16: the record format, the lanes, the group commit, void records, and the replay with its cut
//! rule), and the node's outbox that joins them with the index and the copier for the S3 front's
//! write and read paths (slice 5). A prefix is open to write-behind when a policy gives it
//! `writers = "node"`; a policy or header asking `page` or `disk` for a key under no open prefix
//! is answered at the node's own level.
//!
//! - [`format`]: a record is a header, the body as chunks of up to 1 MiB with a CRC32C each, and
//!   a trailer with the sequence number, the body's length and SHA-256, the outcome (`live` or
//!   `void`) and a CRC32C of the header and the trailer (6.1; `docs/stored-formats.md`).
//! - [`lanes::Lanes`]: a fixed number of lanes, one body written into each at a time; a writer waits for
//!   a free lane. The sequence number is assigned as the trailer is written, so sequence order is
//!   commit order. A lane moves to a new file past `lane_bytes`, and new files are made and their
//!   names synced ahead of need.
//! - [`commit::GroupCommit`]: a `page` record is answered once written; a `disk` record once a round of
//!   the group commit synced its lane file. No timer: one round at a time, one `fdatasync` per
//!   lane file written since the round before (6.2).
//! - [`replay::replay`]: what a start finds, file by file, cut at the first bad record of each (6.4),
//!   less the records below the floor.
//! - [`floor`]: the sequence number below which every record has passed, written as records
//!   pass; a lane file is removed once its records are all below it.
//! - [`node::Outbox`]: the writes behind, the reads of the records, the copier and the settling of
//!   what passed.
//! - [`claims`]: the claims of `docs/design/write-behind-ownership.md` (slice C1): a key under a
//!   prefix with claim segments is written behind only while this node holds a live claim on its
//!   claimable prefix, and its record ends void at a trailer that finds the claim gone.
//! - [`conditions`]: the check at the start that the upstream does what the claims and the fence of
//!   generations need (slice C3).
//!
//! The files are reached through [`files::LaneFiles`]: a directory of the local disk
//! ([`files::DirLaneFiles`]), or in the tests `tierstore_journal::fake::MemFs`, which keeps the durable
//! and the volatile bytes apart and can crash, tear or drop what was not synced.

pub(crate) mod claims;
pub(crate) mod commit;
#[cfg(test)]
mod commit_tests;
pub(crate) mod conditions;
#[cfg(test)]
mod conditions_tests;
#[cfg(test)]
mod crash_tests;
#[cfg(test)]
mod dir_files_tests;
pub(crate) mod files;
pub(crate) mod floor;
#[cfg(test)]
mod floor_tests;
pub(crate) mod format;
#[cfg(test)]
mod format_tests;
#[cfg(test)]
mod hand_tests;
pub(crate) mod lanes;
#[cfg(test)]
mod lanes_tests;
pub(crate) mod node;
pub(crate) mod node_id;
#[cfg(test)]
mod node_tests;
pub(crate) mod replay;
#[cfg(test)]
mod replay_tests;
mod report;
#[cfg(test)]
mod report_tests;
#[cfg(test)]
mod start_tests;
#[cfg(test)]
mod stored_format_tests;
#[cfg(test)]
mod testing;

use std::io;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

use files::LaneName;
use lanes::BodyFault;

/// Why a call on the lanes, or the opening of the outbox, failed.
#[derive(Debug, thiserror::Error)]
pub(crate) enum LaneError {
    /// A call on one lane file failed.
    #[error("outbox: {op} of lane file {file}: {source}")]
    File {
        /// `create`, `read` or `write`.
        op: &'static str,
        /// The lane file.
        file: LaneName,
        /// What the file system answered.
        source: io::Error,
    },
    /// The listing or the sync of the outbox directory failed.
    #[error("outbox: the outbox directory: {source}")]
    Dir {
        /// What the file system answered.
        source: io::Error,
    },
    /// A group commit's sync failed: this outbox takes no record until the process restarts.
    #[error(
        "outbox: the sync of lane file {file} failed ({cause}); the outbox takes no record until it restarts"
    )]
    SyncFailed {
        /// The lane file whose sync failed first.
        file: LaneName,
        /// What the file system answered.
        cause: String,
    },
    /// A record's key is empty.
    #[error("outbox: a record's key is empty")]
    EmptyKey,
    /// A record's key is longer than the format holds.
    #[error("outbox: a key of {0} bytes is longer than 1024")]
    KeyTooLong(usize),
    /// A record's order group is longer than the format holds.
    #[error("outbox: an order group of {0} bytes is longer than 1024")]
    GroupTooLong(usize),
    /// A delete record was given a body.
    #[error("outbox: a delete record has no body")]
    DeleteBody,
    /// A body is not of the length its request declared.
    #[error("outbox: a body of {got} bytes where the request declared {declared}")]
    Length {
        /// The length the request declared.
        declared: u64,
        /// The bytes given, or the bytes the body would have with the last write.
        got: u64,
    },
    /// The record ended, or an earlier write of it failed: it can only be given up.
    #[error("outbox: the record has ended, or an earlier write of it failed")]
    Failed,
    /// The floor file does not read: a start does not go on over it.
    #[error("outbox: {0}")]
    Floor(#[from] floor::FloorError),
    /// The node's id cannot be read or made: a start does not go on without it.
    #[error("outbox: {0}")]
    NodeId(#[from] node_id::NodeIdError),
    /// A record read back is not as it was written: its header or trailer does not check.
    #[error("outbox: the record at {offset} of lane file {file} is not as it was written")]
    Record {
        /// The lane file.
        file: LaneName,
        /// The offset of the record's header.
        offset: u64,
    },
    /// The outbox's budget is more than its file system holds beside the cache: the bound would
    /// not be reached before the disk is full (7.3).
    #[error(
        "outbox: a budget of {budget} bytes is more than its file system holds for it: {total} bytes, less the cache's budget of {cache} bytes when the cache is on the same file system, leaves {room}"
    )]
    Budget {
        /// The outbox's budget.
        budget: u64,
        /// The size of the outbox's file system.
        total: u64,
        /// The cache's budget, counted when the cache shares the file system (else 0).
        cache: u64,
        /// What is left for the outbox.
        room: u64,
    },
    /// The upstream does not do a condition a prefix with claim segments needs: the start does not
    /// go on over it (`docs/design/write-behind-ownership.md` 5.2).
    #[error("outbox: a prefix with claim segments needs a condition the upstream does not do: {0}")]
    Conditions(#[from] conditions::MissingCondition),
    /// The peer channel cannot be opened: its key file does not read, or its address cannot be
    /// bound (`docs/design/write-behind-ownership.md` 9).
    #[error("outbox: the peer channel: {0}")]
    Peer(String),
    /// A body read back does not check.
    #[error("outbox: the body in lane file {file} at {offset}: {fault}")]
    Body {
        /// The lane file.
        file: LaneName,
        /// The offset of the frame or chunk that failed the check.
        offset: u64,
        /// The check that failed.
        fault: BodyFault,
    },
}

impl LaneError {
    fn file(op: &'static str, file: LaneName, source: io::Error) -> Self {
        Self::File { op, file, source }
    }
}

/// Locks a mutex; a holder that panicked has failed its own caller, and the state it guards is
/// whole between calls, so it is used as it is.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Waits on a condition variable, as [`lock`] takes a poisoned lock.
fn wait<'a, T>(c: &Condvar, g: MutexGuard<'a, T>) -> MutexGuard<'a, T> {
    c.wait(g).unwrap_or_else(PoisonError::into_inner)
}
