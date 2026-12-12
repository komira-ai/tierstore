//! The times of the requests of the S3 upstream's client, for the cache's `/metricz`, as the pools
//! of its connections count them (`objstore-s3`'s `s3/slots.rs`), for every request of the cache's
//! clients, which share the pools: four histograms.
//!
//! - `tierstore_upstream_connection_wait_seconds`: each request's wait for a connection, from
//!   asking for one to taking it (nothing for one that found one free). A request refused (the
//!   counter `tierstore_upstream_requests_refused_total`) is not in it.
//! - `tierstore_upstream_class_connection_wait_seconds{class}`: the same waits, by the class of
//!   the request (`metadata`, `demand`, `prepare`, `background`), every class always shown; its
//!   classes add up to the wait above, which stays as it was, unlabelled.
//! - `tierstore_upstream_request_seconds{op,outcome}`: each request's time from just before it is
//!   signed until its answer's headers arrived, or it failed, by operation and outcome (the
//!   answer's status class, or `failed` for none).
//! - `tierstore_upstream_connection_held_seconds{op}`: how long each request held its connection,
//!   from taking it until it was let go: when the request failed, or when its answer was dropped,
//!   body and all. Counted when the connection is let go.
//!
//! So a wait that grows says the connections are all taken; a held time far past the request's
//! time says the answers' bodies are slow to come or to be read. An operation and outcome with no
//! request has no series. An upstream that is not an S3 store shows each family's `# TYPE` line
//! and the series of the waits, in all and of each class, at 0.

use std::fmt::Write as _;
use std::time::Duration;

use objstore_s3::s3::{Connections, OpTimes, Outcome, REQUEST_BOUNDS, RequestClass, RequestOp};

/// The full names of the families and of their series, written out for `docs/metrics.md`.
const WAIT: &str = "tierstore_upstream_connection_wait_seconds";
const WAIT_SERIES: [&str; 3] = [
    "tierstore_upstream_connection_wait_seconds_bucket",
    "tierstore_upstream_connection_wait_seconds_sum",
    "tierstore_upstream_connection_wait_seconds_count",
];
const CLASS_WAIT: &str = "tierstore_upstream_class_connection_wait_seconds";
const CLASS_WAIT_SERIES: [&str; 3] = [
    "tierstore_upstream_class_connection_wait_seconds_bucket",
    "tierstore_upstream_class_connection_wait_seconds_sum",
    "tierstore_upstream_class_connection_wait_seconds_count",
];
const REQUEST: &str = "tierstore_upstream_request_seconds";
const REQUEST_SERIES: [&str; 3] = [
    "tierstore_upstream_request_seconds_bucket",
    "tierstore_upstream_request_seconds_sum",
    "tierstore_upstream_request_seconds_count",
];
const HELD: &str = "tierstore_upstream_connection_held_seconds";
const HELD_SERIES: [&str; 3] = [
    "tierstore_upstream_connection_held_seconds_bucket",
    "tierstore_upstream_connection_held_seconds_sum",
    "tierstore_upstream_connection_held_seconds_count",
];

/// What the families show: the waits, in all and of each class in the order of
/// [`RequestClass::ALL`], and the answers' and held times of each operation (and outcome) that
/// has any.
#[derive(Debug, Default)]
struct Shown {
    wait: OpTimes,
    class_waits: [OpTimes; RequestClass::ALL.len()],
    answers: Vec<(RequestOp, Outcome, OpTimes)>,
    held: Vec<(RequestOp, OpTimes)>,
}

impl Shown {
    /// The times of `connections` now.
    fn of(connections: &Connections) -> Self {
        let mut answers = Vec::new();
        let mut held = Vec::new();
        for op in RequestOp::ALL {
            for outcome in Outcome::ALL {
                answers.push((op, outcome, connections.answer_times(op, outcome)));
            }
            held.push((op, connections.held_times(op)));
        }
        answers.retain(|(_, _, times)| times.count > 0);
        held.retain(|(_, times)| times.count > 0);
        Self {
            wait: connections.wait_times(),
            class_waits: RequestClass::ALL.map(|class| connections.class_wait_times(class)),
            answers,
            held,
        }
    }
}

/// The families of the times of `connections`, the pools of the upstream's client; `None` for an
/// upstream that is not an S3 store.
pub(in crate::server::local_cache) fn render(connections: Option<&Connections>) -> String {
    text(&connections.map(Shown::of).unwrap_or_default())
}

fn text(shown: &Shown) -> String {
    let mut text = format!("# TYPE {WAIT} histogram\n");
    series(&mut text, WAIT_SERIES, "", &shown.wait);
    let _ = writeln!(text, "# TYPE {CLASS_WAIT} histogram");
    for (class, times) in RequestClass::ALL.iter().zip(&shown.class_waits) {
        let labels = format!("class=\"{}\"", class.name());
        series(&mut text, CLASS_WAIT_SERIES, &labels, times);
    }
    let _ = writeln!(text, "# TYPE {REQUEST} histogram");
    for (op, outcome, times) in &shown.answers {
        let labels = format!("op=\"{}\",outcome=\"{}\"", op.name(), outcome.name());
        series(&mut text, REQUEST_SERIES, &labels, times);
    }
    let _ = writeln!(text, "# TYPE {HELD} histogram");
    for (op, times) in &shown.held {
        series(
            &mut text,
            HELD_SERIES,
            &format!("op=\"{}\"", op.name()),
            times,
        );
    }
    text
}

/// The series of one histogram, named `bucket`, `sum` and `count`, whose labels are `labels`
/// (none when empty).
fn series(text: &mut String, [bucket, sum, count]: [&str; 3], labels: &str, times: &OpTimes) {
    let before = if labels.is_empty() {
        String::new()
    } else {
        format!("{labels},")
    };
    let le = REQUEST_BOUNDS.iter().map(|bound| seconds(*bound));
    for (le, at_most) in le.zip(times.at_most) {
        let _ = writeln!(text, "{bucket}{{{before}le=\"{le}\"}} {at_most}");
    }
    let total = times.count;
    let _ = writeln!(text, "{bucket}{{{before}le=\"+Inf\"}} {total}");
    let braced = if labels.is_empty() {
        String::new()
    } else {
        format!("{{{labels}}}")
    };
    let _ = writeln!(text, "{sum}{braced} {}", seconds(times.sum));
    let _ = writeln!(text, "{count}{braced} {total}");
}

/// `time` in seconds, as Prometheus writes a number: `0.001`, `2.5`, `60`.
fn seconds(time: Duration) -> String {
    time.as_secs_f64().to_string()
}

#[cfg(test)]
#[path = "upstream_times_tests.rs"]
mod tests;
