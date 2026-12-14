//! The values the index takes and gives.

use std::fmt;

/// A record's sequence number, assigned when its trailer is written, so sequence order is commit
/// order (`docs/design/ack-levels.md` 6.1). A compacted record keeps its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Seq(pub u64);

impl fmt::Display for Seq {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// The number of a lane file in the outbox directory (6.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LaneId(pub u64);

impl fmt::Display for LaneId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Where a record lies: its lane file, and the span of the whole record in it (header, body chunks
/// and trailer), from `offset`, `len` bytes long.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Location {
    /// The lane file.
    pub lane: LaneId,
    /// The record's first byte in the file.
    pub offset: u64,
    /// The record's length in bytes.
    pub len: u64,
}

/// What a record says of its key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A put: the key holds this record's body.
    Put,
    /// A delete: the key is gone; in the index, a tombstone.
    Delete,
}

/// Where a record is on its way upstream (`docs/design/ack-levels.md` 7.1, 7.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Not being copied: before its first copy, or between two attempts.
    Waiting,
    /// A copy of it is in flight, reading its body from its lane.
    Copying,
    /// Kept as a conflict or a refusal until the operator drops it; never copied again by itself.
    Kept,
    /// Fenced: a HEAD of its key showed an object written at a higher generation than the
    /// record's (`docs/design/write-behind-ownership.md` 5.2). It is never copied and never
    /// served, and is kept until the operator drops it.
    Fenced,
}

impl fmt::Display for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            State::Waiting => "waiting",
            State::Copying => "copying",
            State::Kept => "kept",
            State::Fenced => "fenced",
        })
    }
}

/// A committed record, as the lane writer or replay hands it to the index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    /// The object's key.
    pub key: String,
    /// Its sequence number.
    pub seq: Seq,
    /// Put or delete.
    pub kind: Kind,
    /// Where it lies.
    pub location: Location,
    /// The generation of the claim it was written under, or 0 for none.
    pub generation: u64,
}

/// A record in the index, as [`crate::OutboxIndex::get`] shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecordView<'a> {
    /// The object's key.
    pub key: &'a str,
    /// Its sequence number.
    pub seq: Seq,
    /// Put or delete.
    pub kind: Kind,
    /// Where it lies now: in a later lane once compaction moved it.
    pub location: Location,
    /// The generation of the claim it was written under, or 0 for none.
    pub generation: u64,
    /// Its state.
    pub state: State,
}

/// What the outbox says of a key: its newest record that has not passed and is not fenced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lookup {
    /// A put not yet passed: the key is served from this record.
    Live {
        /// The record.
        seq: Seq,
        /// Where its body is.
        location: Location,
    },
    /// A delete not yet passed: the key is absent (404), whatever the upstream holds.
    Tombstone {
        /// The delete's record.
        seq: Seq,
    },
}
