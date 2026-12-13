//! What the file system's core tells the cache of the trees it reads, for the cache's `/metricz`:
//! how long each attach of a tree on a lookup took. The core calls the cache in this process
//! (`treefs/in_process.rs`), which hands each report to the methods of [`LocalCache`] below.
//!
//! - **Attach.** A lookup of `trees/<digest>` that no run has attached reads the tree and attaches
//!   it (`treefs/core/implicit.rs`). When it ends, the core reports an [`Attach`]: the
//!   milliseconds from the lookup's start to its answer on the core's clock, and the outcome
//!   (`ok`, `absent` for a tree the cold store has no folder record of, `failed` for any other
//!   that cannot be read or numbered). One sample of `tierstore_fs_tree_attach_seconds` each.
//!
//! A report reaches the cache's counts at once, on the caller's thread, with no queue.

use std::fmt::Write as _;
use std::sync::Mutex;

use super::starts::seconds;
use super::{LocalCache, locked};

/// The families, with a `# TYPE` line each, and their series, each written out for
/// `docs/metrics.md`.
const ATTACH: &str = "tierstore_fs_tree_attach_seconds";
const ATTACH_BUCKET: &str = "tierstore_fs_tree_attach_seconds_bucket";
const ATTACH_SUM: &str = "tierstore_fs_tree_attach_seconds_sum";
const ATTACH_COUNT: &str = "tierstore_fs_tree_attach_seconds_count";

/// The upper bounds of the buckets of the histograms, in milliseconds: from under a millisecond,
/// through the launch budget of 100 ms, to a read that waits out a slow upstream.
pub(in crate::server) const BOUNDS_MS: [u64; 16] = [
    1, 2, 5, 10, 25, 50, 100, 250, 500, 1_000, 2_500, 5_000, 10_000, 30_000, 60_000, 300_000,
];

/// The buckets of a histogram: one for each bound, and one above the last.
pub(in crate::server) const BUCKETS: usize = BOUNDS_MS.len() + 1;

/// The bucket a span of `ms` milliseconds falls in: that of the first bound at or over it, or the
/// one above the last.
pub(in crate::server) fn bucket_of(ms: u64) -> usize {
    BOUNDS_MS
        .iter()
        .position(|bound| ms <= *bound)
        .unwrap_or(BOUNDS_MS.len())
}

/// How an attach on a lookup ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::server) enum Outcome {
    /// The tree was attached.
    Ok,
    /// The cold store has no folder record of the tree: the lookup is `ENOENT`.
    Absent,
    /// The tree could not be read or numbered: the lookup is `EIO`.
    Failed,
}

impl Outcome {
    /// Every outcome, in the order they are rendered.
    const ALL: [Self; 3] = [Self::Ok, Self::Absent, Self::Failed];

    /// The word of the outcome, as the label `outcome`.
    pub(in crate::server) fn word(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Absent => "absent",
            Self::Failed => "failed",
        }
    }
}

/// An attach on a lookup: how it ended and how long it took.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::server) struct Attach {
    pub outcome: Outcome,
    pub ms: u64,
}

/// A histogram of spans in milliseconds over [`BOUNDS_MS`]; `opens.rs` keeps its own of these.
#[derive(Debug, Default)]
pub(super) struct Histogram {
    /// The spans in each bucket, not cumulated.
    buckets: [u64; BUCKETS],
    count: u64,
    sum_ms: u64,
}

impl Histogram {
    /// Adds the spans whose buckets are `buckets` and whose sum is `sum_ms`.
    pub(super) fn add(&mut self, buckets: &[u64; BUCKETS], sum_ms: u64) {
        for (mine, more) in self.buckets.iter_mut().zip(buckets) {
            *mine = mine.saturating_add(*more);
        }
        let more = buckets.iter().fold(0u64, |all, n| all.saturating_add(*n));
        self.count = self.count.saturating_add(more);
        self.sum_ms = self.sum_ms.saturating_add(sum_ms);
    }

    /// The series of the histogram `name`, with `label` (`outcome="ok",`, or nothing) before `le`
    /// in its buckets and alone on its sum and count.
    pub(super) fn render(&self, text: &mut String, names: [&str; 3], label: &str) {
        let [bucket, sum, count] = names;
        let mut below = 0u64;
        for (bound, n) in BOUNDS_MS.iter().zip(self.buckets) {
            below = below.saturating_add(n);
            let le = seconds(*bound);
            let _ = writeln!(text, "{bucket}{{{label}le=\"{le}\"}} {below}");
        }
        let _ = writeln!(text, "{bucket}{{{label}le=\"+Inf\"}} {}", self.count);
        let alone = label.trim_end_matches(',');
        let braces = if alone.is_empty() {
            String::new()
        } else {
            format!("{{{alone}}}")
        };
        let _ = writeln!(text, "{sum}{braces} {}", seconds(self.sum_ms));
        let _ = writeln!(text, "{count}{braces} {}", self.count);
    }
}

/// The counts of the reports taken so far.
#[derive(Debug, Default)]
struct State {
    /// `tierstore_fs_tree_attach_seconds`, by [`Outcome::ALL`].
    attaches: [Histogram; 3],
}

/// The reports of the mounts of one cache.
#[derive(Debug, Default)]
pub(super) struct Attaches {
    state: Mutex<State>,
}

impl Attaches {
    /// Counts the report of an attach.
    fn attached(&self, attach: Attach) {
        let mut one = [0u64; BUCKETS];
        one[bucket_of(attach.ms)] = 1;
        // The outcomes are numbered in the order of `Outcome::ALL`.
        let at = attach.outcome as usize;
        locked(&self.state).attaches[at].add(&one, attach.ms);
    }

    /// The family in the Prometheus text format: the attaches by outcome.
    pub(super) fn render(&self) -> String {
        let state = locked(&self.state);
        let mut text = format!("# TYPE {ATTACH} histogram\n");
        for (outcome, histogram) in Outcome::ALL.iter().zip(&state.attaches) {
            let label = format!("outcome=\"{}\",", outcome.word());
            let names = [ATTACH_BUCKET, ATTACH_SUM, ATTACH_COUNT];
            histogram.render(&mut text, names, &label);
        }
        text
    }
}

impl LocalCache {
    /// The core reported an attach of a tree on a lookup.
    pub(in crate::server) fn tree_attached(&self, attach: Attach) {
        self.inner.starts.attaches.attached(attach);
    }
}

// The commits of the put directory, which the file system reports as the runs below.
#[path = "commits.rs"]
pub(in crate::server) mod commits;

// The attaches and detaches of runs, which the mount reports as it reports the attaches above.
#[path = "runs.rs"]
pub(in crate::server) mod runs;

#[cfg(test)]
#[path = "attaches_tests.rs"]
mod tests;
