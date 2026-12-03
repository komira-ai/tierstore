//! The lanes the index knows of, and the rule that says which sealed lane is compacted.

/// A sealed lane is compacted when its live records take at most one part in this many of its
/// file (`docs/design/ack-levels.md` 7.3: "a file whose remaining live records are only a few").
/// So compaction writes at most a sixteenth of a lane file forward to free all of it.
pub const COMPACT_LIVE_DIVISOR: u64 = 16;
