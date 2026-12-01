//! The series of `/metricz` the bench reports, and their change.

use super::*;

const TEXT: &str = r#"# HELP tierstore_cache_hits_total hits
# TYPE tierstore_cache_hits_total counter
tierstore_cache_hits_total{tier="local"} 12
tierstore_cache_misses_total 3
tierstore_s3_requests_total{op="get",status="200"} 7.5
tierstore_s3_request_seconds_bucket{le="0.1"} 4
tierstore_s3_request_seconds_sum 1.25
tierstore_fetch_upstream_bytes 100
tierstore_provider_preparing 0
tierstore_cache_nothing notanumber
justaword
"#;

/// Asserts which lines are series the bench reports: the cache's, the S3 front's and any whose
/// name has the upstream, with their labels in the key; not another family, a bucket, a comment, a
/// value that is no number or a line of one word.
#[test]
fn only_the_reported_families_are_parsed() {
    let series = parse(TEXT);
    let names: Vec<&str> = series.keys().map(String::as_str).collect();
    assert_eq!(
        names,
        [
            "tierstore_cache_hits_total{tier=\"local\"}",
            "tierstore_cache_misses_total",
            "tierstore_fetch_upstream_bytes",
            "tierstore_s3_request_seconds_sum",
            "tierstore_s3_requests_total{op=\"get\",status=\"200\"}",
        ]
    );
    assert_eq!(
        series["tierstore_s3_requests_total{op=\"get\",status=\"200\"}"],
        7.5
    );
}

/// Asserts the change over a pass: a series that rose or fell is shown with its change, one that
/// did not move is not, a new one counts from 0, and one that is gone is not shown.
#[test]
fn a_delta_shows_the_series_that_moved() {
    let before = parse(
        "tierstore_cache_hits_total 5\ntierstore_cache_misses_total 2\ntierstore_cache_gone 1\n",
    );
    let after = parse(
        "tierstore_cache_hits_total 9\ntierstore_cache_misses_total 2\ntierstore_cache_fills_total 4\n",
    );
    assert_eq!(
        delta(&before, &after),
        [
            ("tierstore_cache_fills_total".to_owned(), 4.0),
            ("tierstore_cache_hits_total".to_owned(), 4.0),
        ]
    );
    assert_eq!(
        delta(&after, &before),
        [
            ("tierstore_cache_gone".to_owned(), 1.0),
            ("tierstore_cache_hits_total".to_owned(), -4.0),
        ]
    );
}

/// Asserts the line of a pass: whole numbers without decimals, others with three, `none` for no
/// change.
#[test]
fn the_counters_line_names_each_change() {
    assert_eq!(line("put-8m", &[]), "COUNTERS put-8m none");
    assert_eq!(
        line(
            "put-8m",
            &[("a{x=\"1\"}".to_owned(), 3.0), ("b".to_owned(), -0.5)]
        ),
        "COUNTERS put-8m a{x=\"1\"}=3 b=-0.500"
    );
}
