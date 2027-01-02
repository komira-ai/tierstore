//! How long the mount provider's preparations take, for the cache's `/metricz`:
//! `tierstore_prepare_seconds`, from the `Prepare` that began a preparation to its tree placed,
//! and `tierstore_prepare_step_seconds{step}`, each step of it ([`Step`]).
//!
//! A preparation is admitted by its list's bytes (`turn`: the store's answer that gives the size,
//! and the wait in the queue of the tree lists, until admitted; for a tree with no sidecar, after
//! the read that found none), reads the tree's L2 sidecar (`sidecar`), reads the tree's list when the sidecar is not there (`list`), checks what it read
//! and walks the tree it names (`parse`), and places the tree at the source's path (`place`). Each
//! step is sampled when it ends: a read whatever it found (the object, none, a failure), the parse
//! once the list is checked and walked, the place once the tree is placed; a step a release cut
//! short, or a parse or place that refused the tree, is not. The whole is sampled for a tree
//! placed only.
//!
//! Three more spans of a preparation, which overlap the steps above and are not steps of the answer
//! to `Mount`, are sampled under the same family as they end, each named as the stage the log of a
//! `Mount` that waits names it (`provider/waits.rs`): `size`, each read's wait for the store's
//! answer that gives the size of the sidecar or the list (the first part of `turn`, whatever the
//! answer was); `roots`, the listing of the tree's roots, which runs beside the read of its list
//! and so is part of no step above (a slow listing shows as a long `parse`, which is lapped once
//! both have ended); and `open`, from the tree placed until its root is written and the read path
//! has opened its session, sampled for a tree placed only. The parts of `open`, sampled as the
//! session opens (`served/opening.rs`), by the preparation whose open made it, whether or not its
//! tree is then placed: `open_admit`, the admission of its mount (its wait for room and the take
//! of its holds); `open_packs`, the opens of its packs from its mount client's handshake to the
//! last pack opened; and within that, on the FUSE front, `open_holders`, the handshake's wait for
//! the mount protocol server's holder lock, and `open_turn`, the longest wait of one of its pack
//! opens for its turn on the work lane. A preparation's `open` is longer than its parts by the
//! root written, a wait for another mount of the tree, and the work between them.
//!
//! The spans are on the cache's clock, the wall clock of the node, to the millisecond, and the
//! parts of `open` on the clock of the served trees, the evictor's (`ServedParts::clock`): a span
//! across a step of the clock back is 0.

use std::fmt::Write as _;
use std::sync::Mutex;

// A module of `starts`, whose `Starts` holds the histograms beside the mounts' reports.
use super::super::{LocalCache, locked};
use super::seconds;

/// The families, each with a `# TYPE` line, and their series, written out for `docs/metrics.md`.
pub(in crate::server::local_cache) const PREPARE: &str = "tierstore_prepare_seconds";
const PREPARE_BUCKET: &str = "tierstore_prepare_seconds_bucket";
const PREPARE_SUM: &str = "tierstore_prepare_seconds_sum";
const PREPARE_COUNT: &str = "tierstore_prepare_seconds_count";
pub(in crate::server::local_cache) const STEP: &str = "tierstore_prepare_step_seconds";
const STEP_BUCKET: &str = "tierstore_prepare_step_seconds_bucket";
const STEP_SUM: &str = "tierstore_prepare_step_seconds_sum";
const STEP_COUNT: &str = "tierstore_prepare_step_seconds_count";

/// The upper bounds of the buckets, in milliseconds: from the millisecond a mount is meant to take
/// up to the minute a read of a list may.
pub(in crate::server::local_cache) const BOUNDS_MS: [u64; 15] = [
    1, 2, 5, 10, 25, 50, 100, 250, 500, 1_000, 2_500, 5_000, 10_000, 30_000, 60_000,
];

/// A step of a preparation, in the order a preparation takes them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::server) enum Step {
    /// The admission of the tree's list by its bytes: the answer that gives its size, and the wait
    /// in the queue of the tree lists (the label is the one releases before gave the wait for a
    /// turn of a count of preparations, kept for the dashboards that read it).
    Turn,
    /// The read of the tree's L2 sidecar.
    Sidecar,
    /// The read of the tree's list, for want of a sidecar.
    List,
    /// The check of what was read, and the walk of the tree it names.
    Parse,
    /// The placement of the tree at the source's path.
    Place,
    /// A read's wait for the store's answer that gives the size of the sidecar or the list: a span,
    /// not a step of the answer to `Mount` (module docs).
    Size,
    /// The listing of the tree's roots, beside the read of its list: a span (module docs).
    Roots,
    /// From the tree placed until the read path has opened its session: a span (module docs).
    Open,
    /// The admission of the session's mount, a part of `open`: a span (module docs).
    OpenAdmit,
    /// The wait of the mount client's handshake for the server's holder lock, a part of `open`: a
    /// span (module docs).
    OpenHolders,
    /// The longest wait of one of the tree's pack opens for its turn on the work lane, a part of
    /// `open`: a span (module docs).
    OpenTurn,
    /// The opens of the tree's packs, a part of `open`: a span (module docs).
    OpenPacks,
}

impl Step {
    /// Every step, in the order a preparation takes them, then the spans.
    pub(in crate::server) const ALL: [Self; 12] = [
        Self::Turn,
        Self::Sidecar,
        Self::List,
        Self::Parse,
        Self::Place,
        Self::Size,
        Self::Roots,
        Self::Open,
        Self::OpenAdmit,
        Self::OpenHolders,
        Self::OpenTurn,
        Self::OpenPacks,
    ];

    /// The name of the step: its `step` label on `/metricz`, and its name in the answer to
    /// `Mount`.
    pub(in crate::server) const fn name(self) -> &'static str {
        match self {
            Self::Turn => "turn",
            Self::Sidecar => "sidecar",
            Self::List => "list",
            Self::Parse => "parse",
            Self::Place => "place",
            Self::Size => "size",
            Self::Roots => "roots",
            Self::Open => "open",
            Self::OpenAdmit => "open_admit",
            Self::OpenHolders => "open_holders",
            Self::OpenTurn => "open_turn",
            Self::OpenPacks => "open_packs",
        }
    }

    /// The place of the step in [`Step::ALL`].
    const fn place(self) -> usize {
        match self {
            Self::Turn => 0,
            Self::Sidecar => 1,
            Self::List => 2,
            Self::Parse => 3,
            Self::Place => 4,
            Self::Size => 5,
            Self::Roots => 6,
            Self::Open => 7,
            Self::OpenAdmit => 8,
            Self::OpenHolders => 9,
            Self::OpenTurn => 10,
            Self::OpenPacks => 11,
        }
    }
}

/// One histogram: the samples in each bucket of [`BOUNDS_MS`], not cumulated (those above the
/// last bound are the count less their sum), their count and their sum.
#[derive(Clone, Copy, Debug, Default)]
struct Histogram {
    buckets: [u64; BOUNDS_MS.len()],
    count: u64,
    sum_ms: u64,
}

impl Histogram {
    fn observe(&mut self, ms: u64) {
        if let Some(bucket) = BOUNDS_MS.iter().position(|bound| ms <= *bound) {
            self.buckets[bucket] += 1;
        }
        self.count += 1;
        self.sum_ms = self.sum_ms.saturating_add(ms);
    }

    /// The series of the histogram in the Prometheus text format, each named from `bucket`,
    /// `sum` and `count`, with `label` (`step="turn",` or empty) before `le`.
    fn render(&self, text: &mut String, (bucket, sum, count): (&str, &str, &str), label: &str) {
        let mut below = 0;
        for (bound, samples) in BOUNDS_MS.iter().zip(self.buckets) {
            below += samples;
            let le = seconds(*bound);
            let _ = writeln!(text, "{bucket}{{{label}le=\"{le}\"}} {below}");
        }
        let _ = writeln!(text, "{bucket}{{{label}le=\"+Inf\"}} {}", self.count);
        let label = label.trim_end_matches(',');
        let braced = if label.is_empty() {
            String::new()
        } else {
            format!("{{{label}}}")
        };
        let _ = writeln!(text, "{sum}{braced} {}", seconds(self.sum_ms));
        let _ = writeln!(text, "{count}{braced} {}", self.count);
    }
}

/// The histograms of one cache's provider.
#[derive(Debug, Default)]
struct State {
    prepare: Histogram,
    steps: [Histogram; Step::ALL.len()],
}

/// The times of the preparations of one cache's provider.
#[derive(Debug, Default)]
pub(in crate::server::local_cache) struct PrepareTimes {
    state: Mutex<State>,
}

impl PrepareTimes {
    /// Samples `ms` of `step`.
    fn step(&self, step: Step, ms: u64) {
        locked(&self.state).steps[step.place()].observe(ms);
    }

    /// Samples `ms` from a `Prepare` to its tree placed.
    fn placed(&self, ms: u64) {
        locked(&self.state).prepare.observe(ms);
    }

    /// The families in the Prometheus text format, all of one moment: the whole, then every step,
    /// sampled or not, in the order of [`Step::ALL`].
    pub(in crate::server::local_cache) fn render(&self) -> String {
        let state = locked(&self.state);
        let mut text = format!("# TYPE {PREPARE} histogram\n");
        let names = (PREPARE_BUCKET, PREPARE_SUM, PREPARE_COUNT);
        state.prepare.render(&mut text, names, "");
        let _ = writeln!(text, "# TYPE {STEP} histogram");
        for (step, histogram) in Step::ALL.iter().zip(&state.steps) {
            let label = format!("step=\"{}\",", step.name());
            histogram.render(&mut text, (STEP_BUCKET, STEP_SUM, STEP_COUNT), &label);
        }
        text
    }
}

impl LocalCache {
    /// The time on the cache's clock, in milliseconds: what the provider times its preparations
    /// by.
    pub(in crate::server) fn now_ms(&self) -> u64 {
        self.inner.clock.now()
    }

    /// A step of a preparation took `ms`.
    pub(in crate::server) fn prepare_step(&self, step: Step, ms: u64) {
        self.inner.starts.prepare_times.step(step, ms);
    }

    /// A preparation placed its tree `ms` after the `Prepare` that began it.
    pub(in crate::server) fn prepare_placed(&self, ms: u64) {
        self.inner.starts.prepare_times.placed(ms);
    }
}

#[cfg(test)]
#[path = "prepare_times_tests.rs"]
mod tests;
