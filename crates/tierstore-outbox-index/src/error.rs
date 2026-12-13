//! What the index refuses.

use crate::types::{LaneId, Seq, State};

/// A change the index refuses; the index is unchanged by it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IndexError {
    /// A new record when the index already holds `max_records` (`docs/design/ack-levels.md` 6.3,
    /// 7.3).
    #[error("the outbox index holds {max_records} records, its max_records")]
    Full {
        /// The bound.
        max_records: usize,
    },
    /// A record whose sequence number the index already holds.
    #[error("record {seq} is already in the outbox index")]
    DuplicateSeq {
        /// The sequence number.
        seq: Seq,
    },
    /// A sequence number the index does not hold.
    #[error("record {seq} is not in the outbox index")]
    UnknownSeq {
        /// The sequence number.
        seq: Seq,
    },
    /// A change of state from a state that does not allow it.
    #[error("record {seq} is {state}, not {wanted}")]
    WrongState {
        /// The record.
        seq: Seq,
        /// Its state.
        state: State,
        /// The state the change needs.
        wanted: State,
    },
    /// A record passing while an older record of its key, one that is not fenced, has not: one
    /// key's records land upstream in sequence order (7.1).
    #[error("record {seq} of key {key:?} cannot pass before the key's older record {older}")]
    OutOfKeyOrder {
        /// The record.
        seq: Seq,
        /// Its key.
        key: String,
        /// The key's oldest record that is not fenced.
        older: Seq,
    },
    /// A record put into, or a second seal of, a lane its writer already sealed.
    #[error("lane {lane} is sealed")]
    LaneSealed {
        /// The lane.
        lane: LaneId,
    },
    /// The end of a compaction when none was planned.
    #[error("no lane is being compacted")]
    NoCompaction,
    /// A compacted record moved to the lane it is compacted out of.
    #[error("record {seq} cannot move into lane {lane}, the lane being compacted")]
    MoveIntoCompactedLane {
        /// The record.
        seq: Seq,
        /// The lane.
        lane: LaneId,
    },
}
