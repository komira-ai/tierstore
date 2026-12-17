//! The families of the node's outbox on `/metricz` (`docs/design/ack-levels.md`, section 10), read
//! from one snapshot of the outbox ([`OutboxMetrics`]), so that every series of a scrape is of
//! one moment. A node with no outbox shows none of them.
//!
//! The families are the answers by level, the gauges of what has not passed (records, bytes,
//! lane bytes, the age of the oldest, the records kept for the operator), the histogram of the
//! copy times, and the counters of the records passed, the copy attempts that failed, the writes
//! that went through, the barriers, the lane tails cut at the replay and the records lost; and
//! the node's claims, by state, the answers of its claim calls, and the reads that asked the
//! claimants of a key not yet copied. Each
//! has a `# TYPE` line before its samples, and a labelled family has a sample for every value of
//! its label, 0 or not.

use std::fmt::{Display, Write as _};

use super::starts::seconds;
use crate::outbox_copier::Failure;
use crate::server::ops::ack::AckLevel;
use crate::server::outbox::claims::Answered;
use crate::server::outbox::node::{COPY_BOUNDS_MS, LostWhy, OutboxMetrics, Through};
use crate::server::peer::Read;

/// The families, each with a `# TYPE` line, written out for `docs/metrics.md`.
const ACKS: &str = "tierstore_outbox_acks_total";
const UNPASSED_RECORDS: &str = "tierstore_outbox_unpassed_records";
const UNPASSED_BYTES: &str = "tierstore_outbox_unpassed_bytes";
const LANE_BYTES: &str = "tierstore_outbox_lane_bytes";
const OLDEST_UNPASSED: &str = "tierstore_outbox_oldest_unpassed_seconds";
const COPY: &str = "tierstore_outbox_copy_seconds";
const COPY_BUCKET: &str = "tierstore_outbox_copy_seconds_bucket";
const COPY_SUM: &str = "tierstore_outbox_copy_seconds_sum";
const COPY_COUNT: &str = "tierstore_outbox_copy_seconds_count";
const PASSED: &str = "tierstore_outbox_passed_total";
const COPY_FAILURES: &str = "tierstore_outbox_copy_failures_total";
const KEPT: &str = "tierstore_outbox_kept_records";
const WRITTEN_THROUGH: &str = "tierstore_outbox_written_through_total";
const BARRIER_WAITS: &str = "tierstore_outbox_barrier_waits_total";
const DROPPED: &str = "tierstore_outbox_dropped_total";
const LOST: &str = "tierstore_outbox_lost_records_total";
const CLAIMS: &str = "tierstore_claims";
const CLAIM_ANSWERS: &str = "tierstore_claim_answers_total";
const PEER_READS: &str = "tierstore_peer_reads_total";

/// The levels of `acks`, in its order.
const LEVELS: [AckLevel; 4] = [
    AckLevel::Page,
    AckLevel::Disk,
    AckLevel::Hot,
    AckLevel::Cold,
];

/// The outcomes of `passed`, in its order.
const OUTCOMES: [&str; 4] = ["created", "same", "cancelled", "deleted"];

/// The states of `claims`, in its order.
const CLAIM_STATES: [&str; 3] = ["held", "lapsed", "released_unpassed"];

/// The outcomes of `barrier_waits`, in its order.
const WAITS: [&str; 3] = ["passed", "deadline", "kept"];

/// A gauge named `name` of `value`.
fn gauge(text: &mut String, name: &str, value: impl Display) {
    let _ = write!(text, "# TYPE {name} gauge\n{name} {value}\n");
}

/// A counter named `name` with a sample for each of `values`, each under its `label`.
fn counter<'a>(
    text: &mut String,
    (name, label): (&str, &str),
    values: impl IntoIterator<Item = (&'a str, u64)>,
) {
    let _ = writeln!(text, "# TYPE {name} counter");
    for (value_label, value) in values {
        let _ = writeln!(text, "{name}{{{label}=\"{value_label}\"}} {value}");
    }
}

/// The families of `metrics`, in the Prometheus text format.
pub(super) fn render(metrics: &OutboxMetrics) -> String {
    let mut text = String::new();
    let acks = LEVELS.iter().map(|level| level.as_str());
    counter(&mut text, (ACKS, "level"), acks.zip(metrics.acks));
    gauge(&mut text, UNPASSED_RECORDS, metrics.unpassed_records);
    gauge(&mut text, UNPASSED_BYTES, metrics.unpassed_bytes);
    gauge(&mut text, LANE_BYTES, metrics.lane_bytes);
    let oldest = seconds(metrics.oldest_unpassed_ms.unwrap_or(0));
    gauge(&mut text, OLDEST_UNPASSED, oldest);
    copy_seconds(&mut text, metrics);
    let passed = OUTCOMES.into_iter().zip(metrics.passed);
    counter(&mut text, (PASSED, "outcome"), passed);
    let failures = Failure::ALL.iter().map(|why| why.label());
    let failures = failures.zip(metrics.failures);
    counter(&mut text, (COPY_FAILURES, "reason"), failures);
    gauge(&mut text, KEPT, metrics.kept_records);
    let through = Through::ALL.iter().map(|why| why.label());
    let through = through.zip(metrics.written_through);
    counter(&mut text, (WRITTEN_THROUGH, "reason"), through);
    let waits = WAITS.into_iter().zip(metrics.barrier_waits);
    counter(&mut text, (BARRIER_WAITS, "outcome"), waits);
    let torn = [("torn", metrics.dropped_torn)];
    counter(&mut text, (DROPPED, "why"), torn);
    let lost = LostWhy::ALL.iter().map(|why| why.label());
    counter(&mut text, (LOST, "why"), lost.zip(metrics.lost));
    let _ = writeln!(text, "# TYPE {CLAIMS} gauge");
    for (state, count) in CLAIM_STATES.into_iter().zip(metrics.claims) {
        let _ = writeln!(text, "{CLAIMS}{{state=\"{state}\"}} {count}");
    }
    let answers = Answered::ALL.iter().map(|answered| answered.label());
    let answers = answers.zip(metrics.claim_answers);
    counter(&mut text, (CLAIM_ANSWERS, "outcome"), answers);
    let reads = Read::ALL.iter().map(|read| read.label());
    counter(
        &mut text,
        (PEER_READS, "outcome"),
        reads.zip(metrics.peer_reads),
    );
    text
}

/// The histogram of the copy times: cumulative buckets, the sum in seconds and the count.
fn copy_seconds(text: &mut String, metrics: &OutboxMetrics) {
    let copy = &metrics.copy;
    let _ = writeln!(text, "# TYPE {COPY} histogram");
    let mut below = 0;
    for (bound, count) in COPY_BOUNDS_MS.iter().zip(copy.buckets) {
        below += count;
        let le = seconds(*bound);
        let _ = writeln!(text, "{COPY_BUCKET}{{le=\"{le}\"}} {below}");
    }
    let _ = writeln!(text, "{COPY_BUCKET}{{le=\"+Inf\"}} {}", copy.count);
    let _ = writeln!(text, "{COPY_SUM} {}", seconds(copy.sum_ms));
    let _ = writeln!(text, "{COPY_COUNT} {}", copy.count);
}

#[cfg(test)]
#[path = "outbox_metrics_tests.rs"]
mod tests;
