//! What the core reports of its attaches, as the cache counts and renders it: the bucket of a span
//! at each bound; the family at zero; and the reports added up, rendered line for line; and that
//! the families of the older manifest reads are not rendered.

use super::{Attach, BOUNDS_MS, BUCKETS, Outcome, bucket_of};
use crate::server::local_cache::testing::Rig;

/// The lines of the family of the attaches in the cache's `/metricz` text.
fn families(rig: &Rig) -> Vec<String> {
    rig.cache
        .metrics()
        .lines()
        .filter(|line| line.contains("tierstore_fs_tree_attach_"))
        .map(str::to_owned)
        .collect()
}

/// The bounds of the buckets as rendered, `+Inf` last.
const LE: [&str; BUCKETS] = [
    "0.001", "0.002", "0.005", "0.01", "0.025", "0.05", "0.1", "0.25", "0.5", "1", "2.5", "5",
    "10", "30", "60", "300", "+Inf",
];

/// The lines of the histogram `name` with `label` (`outcome="ok",`) whose cumulative bucket
/// counts are `below`, and whose sum is `sum` as rendered.
fn histogram(name: &str, label: &str, below: [u64; BUCKETS], sum: &str) -> Vec<String> {
    let mut lines: Vec<String> = LE
        .iter()
        .zip(below)
        .map(|(le, n)| format!("{name}_bucket{{{label}le=\"{le}\"}} {n}"))
        .collect();
    let alone = label.trim_end_matches(',');
    lines.push(format!("{name}_sum{{{alone}}} {sum}"));
    lines.push(format!("{name}_count{{{alone}}} {}", below[BUCKETS - 1]));
    lines
}

/// The text of the family: the attaches by outcome (`ok`, `absent`, `failed`), each histogram
/// given as its cumulative counts and its sum.
fn expected(attaches: [([u64; BUCKETS], &str); 3]) -> Vec<String> {
    let attach = "tierstore_fs_tree_attach_seconds";
    let mut lines = vec![format!("# TYPE {attach} histogram")];
    for (outcome, (below, sum)) in ["ok", "absent", "failed"].iter().zip(attaches) {
        let label = format!("outcome=\"{outcome}\",");
        lines.extend(histogram(attach, &label, below, sum));
    }
    lines
}

/// The cumulative counts of spans of which `per[i]` fell in the bucket `i`.
fn cumulated(per: [u64; BUCKETS]) -> [u64; BUCKETS] {
    let mut below = 0;
    per.map(|n| {
        below += n;
        below
    })
}

/// Asserts that a span falls in the bucket of the first bound at or over it: 0 and 1 ms in the
/// first, a bound in its own bucket and one more in the next, and over the last bound in the one
/// above it.
#[test]
fn a_span_falls_in_the_bucket_of_the_first_bound_at_or_over_it() {
    assert_eq!(bucket_of(0), 0);
    assert_eq!(bucket_of(1), 0);
    assert_eq!(bucket_of(2), 1);
    assert_eq!(bucket_of(3), 2);
    assert_eq!(bucket_of(100), 6);
    assert_eq!(bucket_of(101), 7);
    assert_eq!(bucket_of(300_000), BOUNDS_MS.len() - 1);
    assert_eq!(bucket_of(300_001), BOUNDS_MS.len());
    assert_eq!(bucket_of(u64::MAX), BOUNDS_MS.len());
}

/// Asserts that a cache that has had no report renders the family whole, at zero, with the bounds
/// of the buckets in seconds from 1 ms to 300 s.
#[tokio::test]
async fn a_cache_with_no_report_renders_every_series_at_zero() {
    let rig = Rig::new("tscache-attaches-zero");
    let zero = ([0; BUCKETS], "0");
    assert_eq!(families(&rig), expected([zero; 3]));
}

/// Asserts that the reports add up: attaches of 0, 3 and 245 ms that were attached, one of 1 ms
/// that was absent and one of 400000 ms (over the last bound) that failed.
#[tokio::test]
async fn reports_add_up_by_outcome() {
    let rig = Rig::new("tscache-attaches-sum");
    for (outcome, ms) in [
        (Outcome::Ok, 0),
        (Outcome::Ok, 3),
        (Outcome::Ok, 245),
        (Outcome::Absent, 1),
        (Outcome::Failed, 400_000),
    ] {
        rig.cache.tree_attached(Attach { outcome, ms });
    }
    let mut ok = [0; BUCKETS];
    ok[0] = 1;
    ok[2] = 1;
    ok[7] = 1;
    let mut absent = [0; BUCKETS];
    absent[0] = 1;
    let mut failed = [0; BUCKETS];
    failed[BUCKETS - 1] = 1;
    let attaches = [
        (cumulated(ok), "0.248"),
        (cumulated(absent), "0.001"),
        (cumulated(failed), "400"),
    ];
    assert_eq!(families(&rig), expected(attaches));
}

/// Asserts that the cache's `/metricz` text has none of the families of the reads of manifests
/// that the file system's core no longer makes (the manifests fetched by where they came from, the
/// fills of a manifest, the levels and rounds of a read, the node's fills of a tree and the
/// gauges of the fills of trees), and still has the family of the attaches, the joins of fills
/// with the two values of their `path` label (`mount` at 0: no mount fills now) and the counts of
/// the skips of an eviction by a pin.
#[tokio::test]
async fn the_families_of_the_older_manifest_reads_are_not_rendered() {
    let rig = Rig::new("tscache-attaches-gone");
    let text = rig.cache.metrics();
    for gone in [
        "tierstore_fs_manifest_fetch_total",
        "tierstore_fs_manifest_fill_seconds",
        "tierstore_fs_tree_levels_total",
        "tierstore_fs_tree_fill_rounds_total",
        "tierstore_cache_manifest_fill_seconds",
        "tierstore_cache_tree_fills_",
    ] {
        assert!(!text.contains(gone), "{gone}");
    }
    assert!(text.contains("# TYPE tierstore_fs_tree_attach_seconds histogram"));
    let joins: Vec<&str> = text
        .lines()
        .filter(|line| line.contains("tierstore_cache_fill_joins_total"))
        .collect();
    assert_eq!(
        joins,
        [
            "# TYPE tierstore_cache_fill_joins_total counter",
            "tierstore_cache_fill_joins_total{path=\"mount\"} 0",
            "tierstore_cache_fill_joins_total{path=\"s3\"} 0",
        ]
    );
    assert!(text.contains("tierstore_cache_pin_skips_total 0\n"));
    assert!(text.contains("tierstore_cache_pinned_skips_total 0\n"));
}
