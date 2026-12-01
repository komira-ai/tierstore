//! The numbers of a row: the percentiles of a pass's times, its rate, and the line that prints
//! them. Nothing here judges a time.

use std::fmt;
use std::time::Duration;

/// Milliseconds of `time`.
pub(super) fn ms(time: Duration) -> f64 {
    time.as_secs_f64() * 1000.0
}

/// The `percent`th percentile of `sorted` (ascending, not empty) by the nearest rank: the least
/// value that `percent` of the values are at or below.
pub(super) fn percentile(sorted: &[f64], percent: f64) -> f64 {
    let rank = (percent / 100.0 * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

/// The times of a pass, in milliseconds: how many, and where they lie.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Summary {
    pub n: usize,
    pub p50: f64,
    pub p90: f64,
    pub p99: f64,
    pub max: f64,
}

impl Summary {
    /// The summary of `times` (any order); none when there are none.
    pub(super) fn of(times: &[f64]) -> Option<Self> {
        let mut sorted = times.to_vec();
        sorted.sort_by(f64::total_cmp);
        let max = *sorted.last()?;
        Some(Self {
            n: sorted.len(),
            p50: percentile(&sorted, 50.0),
            p90: percentile(&sorted, 90.0),
            p99: percentile(&sorted, 99.0),
            max,
        })
    }
}

/// One row of the report: a pass as one arm saw it.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Row {
    pub pass: &'static str,
    pub arm: &'static str,
    pub summary: Summary,
    /// The time the arm's requests took altogether, in milliseconds.
    pub wall_ms: f64,
    /// The bytes they moved.
    pub bytes: u64,
}

impl Row {
    /// The MiB a second over the wall time; 0 when no time passed.
    pub(super) fn mib_s(&self) -> f64 {
        if self.wall_ms > 0.0 {
            self.bytes as f64 / f64::from(1 << 20) / (self.wall_ms / 1000.0)
        } else {
            0.0
        }
    }
}

impl fmt::Display for Row {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = &self.summary;
        write!(
            f,
            "ROW {} arm={} n={} p50_ms={:.2} p90_ms={:.2} p99_ms={:.2} max_ms={:.2} wall_ms={:.1} mib_s={:.1}",
            self.pass,
            self.arm,
            s.n,
            s.p50,
            s.p90,
            s.p99,
            s.max,
            self.wall_ms,
            self.mib_s()
        )
    }
}

/// The line of a paired pass: the p50 of the node's time less the direct arm's, over the pairs
/// (the same iteration of both arms); none for no pair.
pub(super) fn pair_line(pass: &str, node: &[f64], direct: &[f64]) -> Option<String> {
    let diffs: Vec<f64> = node.iter().zip(direct).map(|(n, d)| n - d).collect();
    let p50 = Summary::of(&diffs)?.p50;
    Some(format!(
        "PAIR {pass} n={} node_minus_direct_p50_ms={p50:.2}",
        diffs.len()
    ))
}

#[cfg(test)]
#[path = "stats_tests.rs"]
mod tests;
