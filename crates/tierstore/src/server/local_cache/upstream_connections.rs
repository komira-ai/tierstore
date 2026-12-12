//! The connections of the S3 upstream's client, for the cache's `/metricz` (`objstore-s3`'s
//! `s3/slots.rs`): for each endpoint, the connections that carry a request now, a gauge with an
//! `endpoint` label, beside the most that may, a gauge; the requests waiting for a connection,
//! a gauge, and those of each class, a gauge with a `class` label (`metadata`, `demand`,
//! `prepare`, `background`, every class always shown), beside the most of one class that may
//! wait, a gauge; and the requests that got no connection and were not sent, a counter with a
//! `reason` label: `queue_full` (the queue was at its bound) or `waited_out` (no connection came
//! free in the upstream's request timeout). The client keeps as many idle connections of an
//! endpoint as the limit at most besides, each closed once idle for
//! `server.s3_pool_idle_timeout`. An upstream that is not an S3 store shows each family with its
//! limits and counts at 0 and no endpoint. The times of the same requests are in
//! `upstream_times.rs`.

use std::fmt::Write as _;

use objstore_s3::s3::{ConnectionCounts, RequestClass};

#[path = "upstream_times.rs"]
mod times;
pub(super) use times::render as render_times;

/// The families, each with a `# TYPE` line, written out for `docs/metrics.md`.
const IN_USE: &str = "tierstore_upstream_connections_in_use";
const LIMIT: &str = "tierstore_upstream_connections_limit";
const WAITING: &str = "tierstore_upstream_requests_waiting";
const CLASS_WAITING: &str = "tierstore_upstream_class_requests_waiting";
const WAITING_LIMIT: &str = "tierstore_upstream_requests_waiting_limit";
const REFUSED: &str = "tierstore_upstream_requests_refused_total";

/// What the families show: the counts of an S3 upstream's client, or nothing for another.
#[derive(Debug, Default)]
struct Shown {
    per_endpoint: usize,
    in_use: Vec<(String, usize)>,
    waiting: usize,
    /// The requests of each class waiting, in the order of [`RequestClass::ALL`].
    waiting_by_class: [usize; RequestClass::ALL.len()],
    waiting_limit: usize,
    queue_full: u64,
    waited_out: u64,
}

impl From<ConnectionCounts> for Shown {
    fn from(counts: ConnectionCounts) -> Self {
        Self {
            per_endpoint: counts.per_endpoint,
            in_use: counts.in_use,
            waiting: counts.waiting,
            waiting_by_class: counts.waiting_by_class,
            waiting_limit: counts.waiting_limit,
            queue_full: counts.queue_full,
            waited_out: counts.waited_out,
        }
    }
}

/// The families of `counts`, the connections of the upstream's client; `None` for an upstream
/// that is not an S3 store.
pub(super) fn render(counts: Option<ConnectionCounts>) -> String {
    text(&counts.map(Shown::from).unwrap_or_default())
}

fn text(shown: &Shown) -> String {
    let mut text = format!("# TYPE {IN_USE} gauge\n");
    for (endpoint, used) in &shown.in_use {
        let _ = writeln!(text, "{IN_USE}{{endpoint=\"{endpoint}\"}} {used}");
    }
    let _ = write!(
        text,
        "# TYPE {LIMIT} gauge\n{LIMIT} {}\n\
         # TYPE {WAITING} gauge\n{WAITING} {}\n\
         # TYPE {CLASS_WAITING} gauge\n",
        shown.per_endpoint, shown.waiting
    );
    for (class, waiting) in RequestClass::ALL.iter().zip(shown.waiting_by_class) {
        let _ = writeln!(
            text,
            "{CLASS_WAITING}{{class=\"{}\"}} {waiting}",
            class.name()
        );
    }
    let _ = write!(
        text,
        "# TYPE {WAITING_LIMIT} gauge\n{WAITING_LIMIT} {}\n\
         # TYPE {REFUSED} counter\n\
         {REFUSED}{{reason=\"queue_full\"}} {}\n\
         {REFUSED}{{reason=\"waited_out\"}} {}\n",
        shown.waiting_limit, shown.queue_full, shown.waited_out
    );
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Asserts the text in full for an S3 upstream of two endpoints: the connections in use of
    /// each, the limit, the requests waiting in all and of each class, their limit, and the
    /// refusals by reason.
    #[test]
    fn each_endpoint_shows_its_connections_in_use_beside_the_limits_and_refusals() {
        let shown = Shown {
            per_endpoint: 64,
            in_use: vec![
                ("http://192.0.2.1:9300".to_owned(), 64),
                ("http://192.0.2.2:9300".to_owned(), 3),
            ],
            waiting: 17,
            waiting_by_class: [1, 0, 12, 4],
            waiting_limit: 4096,
            queue_full: 2,
            waited_out: 5,
        };
        assert_eq!(
            text(&shown),
            "# TYPE tierstore_upstream_connections_in_use gauge\n\
             tierstore_upstream_connections_in_use{endpoint=\"http://192.0.2.1:9300\"} 64\n\
             tierstore_upstream_connections_in_use{endpoint=\"http://192.0.2.2:9300\"} 3\n\
             # TYPE tierstore_upstream_connections_limit gauge\n\
             tierstore_upstream_connections_limit 64\n\
             # TYPE tierstore_upstream_requests_waiting gauge\n\
             tierstore_upstream_requests_waiting 17\n\
             # TYPE tierstore_upstream_class_requests_waiting gauge\n\
             tierstore_upstream_class_requests_waiting{class=\"metadata\"} 1\n\
             tierstore_upstream_class_requests_waiting{class=\"demand\"} 0\n\
             tierstore_upstream_class_requests_waiting{class=\"prepare\"} 12\n\
             tierstore_upstream_class_requests_waiting{class=\"background\"} 4\n\
             # TYPE tierstore_upstream_requests_waiting_limit gauge\n\
             tierstore_upstream_requests_waiting_limit 4096\n\
             # TYPE tierstore_upstream_requests_refused_total counter\n\
             tierstore_upstream_requests_refused_total{reason=\"queue_full\"} 2\n\
             tierstore_upstream_requests_refused_total{reason=\"waited_out\"} 5\n"
        );
    }

    /// Asserts that an upstream that is not an S3 store shows every family, no endpoint, every
    /// class waiting, and every value 0.
    #[test]
    fn an_upstream_that_is_not_s3_shows_every_family_at_0() {
        let text = render(None);
        assert_eq!(
            text.lines().filter(|l| l.starts_with("# TYPE")).count(),
            6,
            "{text}"
        );
        for class in ["metadata", "demand", "prepare", "background"] {
            let line =
                format!("tierstore_upstream_class_requests_waiting{{class=\"{class}\"}} 0\n");
            assert!(text.contains(&line), "{line} in {text}");
        }
        assert!(
            text.lines()
                .filter(|line| !line.starts_with('#'))
                .all(|line| line.ends_with(" 0")),
            "{text}"
        );
        assert!(!text.contains("endpoint="), "{text}");
    }

    /// Asserts that the counts of a store's client reach the families as they are: a store of
    /// one endpoint, nothing sent, shows that endpoint with none in use and the default limits.
    #[test]
    fn the_counts_of_a_client_are_shown_as_they_are() {
        let config = objstore_s3::s3::S3Config {
            endpoint: "http://192.0.2.1:9300".to_owned(),
            region: "us-east-1".to_owned(),
            bucket: "tierstore".to_owned(),
            addressing: objstore_s3::s3::Addressing::Path,
            ca_pem: None,
            credentials: objstore_s3::s3::Credentials::new("k", "s"),
            capabilities: objstore_s3::Capabilities::default(),
            connect_timeout: std::time::Duration::from_secs(5),
            request_timeout: std::time::Duration::from_secs(60),
            min_body_rate: None,
        };
        let store = objstore_s3::s3::S3Store::new(config).unwrap();
        let text = render(Some(store.connection_counts()));
        assert!(
            text.contains(
                "tierstore_upstream_connections_in_use{endpoint=\"http://192.0.2.1:9300\"} 0\n\
                 # TYPE tierstore_upstream_connections_limit gauge\n\
                 tierstore_upstream_connections_limit 64\n"
            ),
            "{text}"
        );
        assert!(
            text.contains("tierstore_upstream_requests_waiting_limit 4096\n"),
            "{text}"
        );
        assert!(
            text.contains("tierstore_upstream_class_requests_waiting{class=\"background\"} 0\n"),
            "{text}"
        );
    }
}
