//! The time of each request the stores of a [`Proxy`](crate::Proxy) sent, by store and
//! operation: the histogram `tierstore_store_request_seconds{tier,op}`, in the Prometheus text
//! format.
//!
//! A store's requests are the S3 client's ([`Backend::request_times`]; the module docs of
//! `objstore_s3::s3` say what a request's time is): every request it sent, a CreateSession, a
//! request sent again and a failed one included, from just before it is signed until its answer's
//! headers arrived. `tier` names the store (`hot`, `cold`, or `marks` for the marks bucket of the
//! hot store), and `op` the operation ([`RequestOp::name`]). A store that is not over S3 sends no
//! requests, and renders its series at zero.

use std::fmt::Write as _;
use std::time::Duration;

use objstore_s3::s3::{OpTimes, REQUEST_BOUNDS, RequestOp};

use crate::Backend;

/// The full name of the family and of its series, written out in the source, where the docs test
/// (`server/docs_tests.rs`) finds the names `docs/metrics.md` gives; the metrics page test
/// (`server/metrics_page_tests.rs`) holds the page to what `/metricz` renders.
pub(crate) const REQUEST_SECONDS: &str = "tierstore_store_request_seconds";
const REQUEST_SECONDS_BUCKET: &str = "tierstore_store_request_seconds_bucket";
const REQUEST_SECONDS_SUM: &str = "tierstore_store_request_seconds_sum";
const REQUEST_SECONDS_COUNT: &str = "tierstore_store_request_seconds_count";

/// The family of `stores`, each with the value of its `tier` label: every operation of each.
pub(crate) fn render(stores: &[(&str, &dyn Backend)]) -> String {
    let mut text = format!("# TYPE {REQUEST_SECONDS} histogram\n");
    for (tier, store) in stores {
        for op in RequestOp::ALL {
            let labels = format!("tier=\"{tier}\",op=\"{}\"", op.name());
            histogram(&mut text, &labels, &store.request_times(op));
        }
    }
    text
}

/// The series of one store and operation, whose labels are `labels`.
fn histogram(text: &mut String, labels: &str, times: &OpTimes) {
    for (bound, at_most) in REQUEST_BOUNDS.iter().zip(times.at_most) {
        let le = seconds(*bound);
        let _ = writeln!(
            text,
            "{REQUEST_SECONDS_BUCKET}{{{labels},le=\"{le}\"}} {at_most}"
        );
    }
    let count = times.count;
    let _ = writeln!(
        text,
        "{REQUEST_SECONDS_BUCKET}{{{labels},le=\"+Inf\"}} {count}"
    );
    let sum = seconds(times.sum);
    let _ = writeln!(text, "{REQUEST_SECONDS_SUM}{{{labels}}} {sum}");
    let _ = writeln!(text, "{REQUEST_SECONDS_COUNT}{{{labels}}} {count}");
}

/// `time` in seconds, as Prometheus writes a number: `0.001`, `2.5`, `60`.
fn seconds(time: Duration) -> String {
    time.as_secs_f64().to_string()
}

#[cfg(test)]
#[path = "store_requests_tests.rs"]
mod tests;
