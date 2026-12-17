//! What an outbox counts, and the snapshot of it that the metrics read (`docs/design/ack-levels.md`
//! section 10): the answers by level, the writes that went through by reason, the barriers by
//! outcome, the lane tails cut at the replay, and the times the copies took. The losses are the
//! ledger's ([`super::ledger`]), the passes and the failed attempts the copier's.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use super::bounds::Through;
use super::ledger::LostWhy;
use crate::outbox_copier::Failure;
use crate::server::ops::ack::AckLevel;
use crate::server::outbox::claims::Answered;
use crate::server::outbox::lock;
use crate::server::peer::Read as PeerRead;

/// The upper bounds of the buckets of the copy times, in milliseconds: those of the other
/// histograms of the cache (`local_cache/starts.rs`).
pub(crate) const COPY_BOUNDS_MS: [u64; 16] = [
    5, 10, 25, 50, 100, 200, 500, 1_000, 2_500, 5_000, 10_000, 30_000, 60_000, 120_000, 300_000,
    900_000,
];

/// How a barrier or a flush ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Waited {
    /// Every record it waited for passed.
    Passed,
    /// Its deadline came first.
    Deadline,
    /// A record it waited for is kept for the operator.
    Kept,
}

/// One histogram of spans in milliseconds over [`COPY_BOUNDS_MS`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Histogram {
    /// The spans in each bucket, not cumulated; those above the last bound are the count less
    /// the buckets' sum.
    pub(crate) buckets: [u64; COPY_BOUNDS_MS.len()],
    /// How many spans were seen.
    pub(crate) count: u64,
    /// Their sum, in milliseconds.
    pub(crate) sum_ms: u64,
}

impl Histogram {
    /// Adds a span of `ms` milliseconds.
    fn observe(&mut self, ms: u64) {
        if let Some(bucket) = COPY_BOUNDS_MS.iter().position(|bound| ms <= *bound) {
            self.buckets[bucket] += 1;
        }
        self.count += 1;
        self.sum_ms = self.sum_ms.saturating_add(ms);
    }
}

/// What the outbox counts, apart from the copier's counts and the ledger.
#[derive(Debug, Default)]
pub(super) struct Counted {
    /// The writes that went through, by [`Through`].
    through: [AtomicU64; Through::ALL.len()],
    /// The puts and deletes answered, by [`AckLevel`].
    acks: [AtomicU64; 4],
    /// The barriers and flushes, by [`Waited`].
    waited: [AtomicU64; 3],
    /// The lane files cut at a bad record by the replay at the open.
    pub(super) torn: AtomicU64,
    /// The time each copy took: from its record's commit (the open, for a replayed one) to its
    /// passing as created, the same or deleted.
    copy: Mutex<Histogram>,
}

impl Counted {
    /// Counts a write that went through for `why`.
    pub(super) fn through(&self, why: Through) {
        self.through[why as usize].fetch_add(1, Ordering::Relaxed);
    }

    /// The writes that went through for `why`.
    pub(super) fn through_count(&self, why: Through) -> u64 {
        self.through[why as usize].load(Ordering::Relaxed)
    }

    /// Counts an answer at `level`.
    pub(super) fn acked(&self, level: AckLevel) {
        self.acks[level as usize].fetch_add(1, Ordering::Relaxed);
    }

    /// Counts a barrier or a flush that ended as `how`.
    pub(super) fn waited(&self, how: Waited) {
        self.waited[how as usize].fetch_add(1, Ordering::Relaxed);
    }

    /// Counts a copy that took `ms` milliseconds.
    pub(super) fn copied(&self, ms: u64) {
        lock(&self.copy).observe(ms);
    }

    /// Reads every count.
    pub(super) fn read(&self) -> Read {
        Read {
            acks: load(&self.acks),
            waited: load(&self.waited),
            torn: self.torn.load(Ordering::Relaxed),
            copy: *lock(&self.copy),
        }
    }
}

/// The values of `counts`.
fn load<const N: usize>(counts: &[AtomicU64; N]) -> [u64; N] {
    std::array::from_fn(|at| counts[at].load(Ordering::Relaxed))
}

/// The counts of a [`Counted`], read at one time.
#[derive(Debug)]
pub(super) struct Read {
    pub(super) acks: [u64; 4],
    pub(super) waited: [u64; 3],
    pub(super) torn: u64,
    pub(super) copy: Histogram,
}

/// A snapshot of what the outbox counts and holds, for `/metricz` (section 10). Each array is in
/// the order of its labels: `acks` by level (`page`, `disk`, `hot`, `cold`), `passed` as `created`,
/// `same`, `cancelled`, `deleted`, `failures` as [`Failure::ALL`], `written_through` as
/// [`Through::ALL`], `barrier_waits` as `passed`, `deadline`, `kept`, `lost` as [`LostWhy::ALL`],
/// `claims` as `held`, `lapsed`, `released_unpassed`, `claim_answers` as [`Answered::ALL`],
/// `peer_reads` as [`PeerRead::ALL`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OutboxMetrics {
    /// Puts and deletes answered, by the level reached.
    pub(crate) acks: [u64; 4],
    /// The records that have not passed.
    pub(crate) unpassed_records: u64,
    /// The bodies of those records, in bytes.
    pub(crate) unpassed_bytes: u64,
    /// The bytes of the lane files.
    pub(crate) lane_bytes: u64,
    /// The age of the oldest record that has not passed, in milliseconds; none when none is held.
    pub(crate) oldest_unpassed_ms: Option<u64>,
    /// The time the copies took.
    pub(crate) copy: Histogram,
    /// The records passed, by how.
    pub(crate) passed: [u64; 4],
    /// The attempts that failed, by [`Failure`].
    pub(crate) failures: [u64; Failure::ALL.len()],
    /// The records kept as conflicts or refusals.
    pub(crate) kept_records: u64,
    /// The writes that went through, by [`Through`].
    pub(crate) written_through: [u64; Through::ALL.len()],
    /// The barriers and flushes, by how they ended.
    pub(crate) barrier_waits: [u64; 3],
    /// The lane files cut at a bad record by the replay.
    pub(crate) dropped_torn: u64,
    /// The records lost, by [`LostWhy`].
    pub(crate) lost: [u64; LostWhy::ALL.len()],
    /// The claims in memory: held live, lapsed, and released with records under them that have
    /// not passed.
    pub(crate) claims: [u64; 3],
    /// The answers of the claim calls, by [`Answered`].
    pub(crate) claim_answers: [u64; Answered::ALL.len()],
    /// The reads that missed and asked the claimants, by [`PeerRead`].
    pub(crate) peer_reads: [u64; PeerRead::ALL.len()],
}

#[cfg(test)]
mod tests {
    use super::{COPY_BOUNDS_MS, Histogram};

    /// Asserts that a span at a bound goes in that bound's bucket, and a span above the last bound
    /// is counted and summed but goes in no bucket.
    #[test]
    fn a_span_above_every_bound_is_counted_in_no_bucket() {
        let mut histogram = Histogram::default();
        histogram.observe(COPY_BOUNDS_MS[0]);
        histogram.observe(COPY_BOUNDS_MS[COPY_BOUNDS_MS.len() - 1] + 1);
        let mut buckets = [0; COPY_BOUNDS_MS.len()];
        buckets[0] = 1;
        let want = Histogram {
            buckets,
            count: 2,
            sum_ms: 900_006,
        };
        assert_eq!(histogram, want);
    }
}
