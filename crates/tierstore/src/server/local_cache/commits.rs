//! What `tierstore fs` tells the node of the commits of its put directory, for the cache's
//! `/metricz`: how long each took, and its parts. A commit is a rename of a `.part` name to a
//! final one that uploads the staged file (`treefs/put/space_rename.rs`), timed on the put
//! directory's clock from the rename to its answer; its four parts add up to it:
//!
//! - **wait**: the waits for another commit of the file or of the key to end, before this one
//!   could begin;
//! - **hash**: the check of the staged file and its SHA-256: nothing to read when every write to
//!   the file was the next one (the digest was made as they came), the whole file read again when
//!   one was not;
//! - **upload**: the put of the file through the cache to the upstream, asked again while the
//!   answer allows: the PUT, and the link of the file into the cache (the copy the cache keeps is
//!   then made on a task of its own, which the commit does not wait for);
//! - **record**: the answer recorded in the put directory's journal and the staged name removed.
//!
//! A commit is reported once it has begun its upload, with its outcome: `ok` when the rename
//! answered success, `failed` when it did not. A rename refused before the upload (a busy file or
//! key past its deadline, a digest that is not the name's, a file too large) is not a commit and is
//! not reported. One sample of `tierstore_fs_put_commit_seconds` and one of each part of
//! `tierstore_fs_put_commit_part_seconds`.

use std::fmt::Write as _;
use std::sync::Mutex;

use super::super::{LocalCache, locked};
use super::{BUCKETS, Histogram, bucket_of};

/// The families, with a `# TYPE` line each, and their series, each written out for
/// `docs/metrics.md`.
const COMMIT: &str = "tierstore_fs_put_commit_seconds";
const COMMIT_BUCKET: &str = "tierstore_fs_put_commit_seconds_bucket";
const COMMIT_SUM: &str = "tierstore_fs_put_commit_seconds_sum";
const COMMIT_COUNT: &str = "tierstore_fs_put_commit_seconds_count";
const PART: &str = "tierstore_fs_put_commit_part_seconds";
const PART_BUCKET: &str = "tierstore_fs_put_commit_part_seconds_bucket";
const PART_SUM: &str = "tierstore_fs_put_commit_part_seconds_sum";
const PART_COUNT: &str = "tierstore_fs_put_commit_part_seconds_count";

/// How a commit ended: the label `outcome`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::server) enum CommitOutcome {
    /// The rename answered success.
    Ok,
    /// The rename did not.
    Failed,
}

impl CommitOutcome {
    /// Every outcome, in the order they are rendered.
    pub(super) const ALL: [Self; 2] = [Self::Ok, Self::Failed];

    /// The word of the outcome, in a report and as the label `outcome`.
    pub(super) fn word(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Failed => "failed",
        }
    }
}

/// The parts of a commit, in the order of a report and of the rendered series: the label `part`.
const PARTS: [&str; 4] = ["wait", "hash", "upload", "record"];

/// A commit of the put directory: how it ended, how long it took, and its parts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::server) struct PutCommit {
    pub outcome: CommitOutcome,
    pub ms: u64,
    /// The milliseconds of each part, in the order of [`PARTS`]: wait, hash, upload, record.
    pub parts: [u64; 4],
}

/// One span of `ms` milliseconds in a histogram.
fn one(histogram: &mut Histogram, ms: u64) {
    let mut buckets = [0u64; BUCKETS];
    buckets[bucket_of(ms)] = 1;
    histogram.add(&buckets, ms);
}

/// The counts of the reports taken so far, each by [`CommitOutcome::ALL`].
#[derive(Debug, Default)]
struct State {
    /// `tierstore_fs_put_commit_seconds`.
    commits: [Histogram; 2],
    /// `tierstore_fs_put_commit_part_seconds`, by [`PARTS`] and then by outcome.
    parts: [[Histogram; 2]; 4],
}

/// The reports of the commits of the put directories of one cache.
#[derive(Debug, Default)]
pub(in crate::server::local_cache) struct Commits {
    state: Mutex<State>,
}

impl Commits {
    /// Counts the report of a commit.
    fn committed(&self, commit: PutCommit) {
        let mut state = locked(&self.state);
        // The outcomes are numbered in the order of `CommitOutcome::ALL`.
        let at = commit.outcome as usize;
        one(&mut state.commits[at], commit.ms);
        for (part, ms) in state.parts.iter_mut().zip(commit.parts) {
            one(&mut part[at], ms);
        }
    }

    /// The families in the Prometheus text format, all of one moment: the commits by outcome and
    /// their parts by part and outcome.
    pub(in crate::server::local_cache) fn render(&self) -> String {
        let state = locked(&self.state);
        let mut text = format!("# TYPE {COMMIT} histogram\n");
        for (outcome, histogram) in CommitOutcome::ALL.iter().zip(&state.commits) {
            let label = format!("outcome=\"{}\",", outcome.word());
            let names = [COMMIT_BUCKET, COMMIT_SUM, COMMIT_COUNT];
            histogram.render(&mut text, names, &label);
        }
        let _ = writeln!(text, "# TYPE {PART} histogram");
        for (part, histograms) in PARTS.iter().zip(&state.parts) {
            for (outcome, histogram) in CommitOutcome::ALL.iter().zip(histograms) {
                let label = format!("part=\"{part}\",outcome=\"{}\",", outcome.word());
                let names = [PART_BUCKET, PART_SUM, PART_COUNT];
                histogram.render(&mut text, names, &label);
            }
        }
        text
    }
}

impl LocalCache {
    /// A put directory reported a commit.
    pub(in crate::server) fn put_committed(&self, commit: PutCommit) {
        self.inner.starts.commits.committed(commit);
    }
}

#[cfg(test)]
#[path = "commits_tests.rs"]
mod tests;
