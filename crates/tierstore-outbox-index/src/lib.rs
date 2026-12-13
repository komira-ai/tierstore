//! The write-behind outbox's index (`docs/design/ack-levels.md`, sections 6.3 and 7.3; slice 2 of
//! section 16): the outbox's records that have not passed, in memory and ordered by key, with
//! tombstones, the `max_records` bound, and which lane files are freed and which are compacted.
//!
//! The outbox is a directory of append-only lane files, each holding records (a put's body, or a
//! delete) one after another (6.1). This crate holds no file and reads no clock: it is told where
//! each record lies in its lane ([`Location`]) and what happens to it, and it answers what the
//! node needs from memory:
//!
//! - **Reads and listings** (8.1): [`OutboxIndex::lookup`] gives a key's newest record that is not
//!   fenced, a live put or a tombstone; [`OutboxIndex::range`] walks the keys under a prefix in key
//!   order, so a listing can merge them into the upstream's pages; [`OutboxIndex::records_under`]
//!   counts the records not passed under a prefix, fenced ones too, what a node says of a
//!   claimable prefix (`docs/design/write-behind-ownership.md` 4.2 and 7).
//! - **Tombstones** (6.3, 7.5): a delete record stays in the index, and a key's lookup answers
//!   [`Lookup::Tombstone`], until the delete itself passes (the upstream acknowledged it).
//! - **The bound** (6.3, 7.3): [`OutboxIndex::insert`], the path of a new write-behind put or
//!   delete, refuses a record once the index holds `max_records`, so the index is bounded by
//!   construction; [`OutboxIndex::restore`], the path of replay at start, takes every record the
//!   lane files hold, so an acknowledged record is never left out because the bound was lowered.
//! - **A record's state** (7.1, 7.2): waiting for its copy, being copied, or kept as a conflict or
//!   refusal; a record leaves the index when it passes ([`OutboxIndex::pass`]), the records of one
//!   key oldest first. Each record carries the generation of the claim it was written under (0 for
//!   none).
//! - **The fence** (`docs/design/write-behind-ownership.md` 5.2): a record whose key a HEAD showed
//!   an object of a higher generation for is [`State::Fenced`] ([`OutboxIndex::fence`]). It is
//!   never served, so a lookup or a listing skips it and falls back to the key's older record that
//!   is not fenced, or to none; it does not hold back the records of its key behind it; it counts
//!   as kept for compaction; and it stays until the operator drops it, which passes it.
//! - **Freeing** (7.3): a lane file is freed once the lane is sealed (its writer moved on to the
//!   next file) and every record in it has passed or is void; [`OutboxIndex::pass`] and
//!   [`OutboxIndex::seal`] name the lane when that happens, and the caller deletes its file.
//! - **Compaction** (7.3): a sealed lane whose live records are only kept or fenced ones, or only a
//!   few ([`COMPACT_LIVE_DIVISOR`]), is compacted: [`OutboxIndex::plan_compaction`] names it and
//!   its records, the caller writes them forward into a current lane, byte for byte, so each keeps
//!   its sequence number, and [`OutboxIndex::finish_compaction`] moves them and frees the old
//!   lane.
//!
//! Every map here is bounded by the records it holds: a key, and a lane, is in the index only
//! while one of its records is (the lane being compacted, until its compaction ends), and the
//! records are at most `max_records`, or what replay found when that is more.

mod error;
mod index;
mod lanes;
mod types;

pub use error::IndexError;
pub use index::{Compaction, OutboxIndex};
pub use lanes::COMPACT_LIVE_DIVISOR;
pub use types::{Kind, LaneId, Location, Lookup, Record, RecordView, Seq, State};
