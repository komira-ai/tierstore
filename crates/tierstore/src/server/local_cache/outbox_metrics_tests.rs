//! The text of the outbox's families on `/metricz` (`docs/design/ack-levels.md`, section 10):
//! what [`render`] writes of a snapshot, in full, and which cache shows it.

use std::collections::BTreeMap;

use tierstore_limits::Manager;

use super::render;
use crate::server::local_cache::metrics_text_tests::families;
use crate::server::local_cache::testing::Rig;
use crate::server::outbox::node::{COPY_BOUNDS_MS, Histogram, OutboxMetrics, OutboxSettings};

/// A snapshot whose every count is different from the next, and whose copy times are one at 1 s,
/// two at 2.5 s, and one above the last bound.
fn counted() -> OutboxMetrics {
    let mut buckets = [0; 16];
    buckets[7] = 1;
    buckets[8] = 2;
    OutboxMetrics {
        acks: [1, 2, 3, 4],
        unpassed_records: 5,
        unpassed_bytes: 600,
        lane_bytes: 700,
        oldest_unpassed_ms: Some(1500),
        copy: Histogram {
            buckets,
            count: 4,
            sum_ms: 9000,
        },
        passed: [1, 2, 3, 4],
        failures: [1, 2, 3, 4, 5, 6, 7, 8],
        kept_records: 9,
        written_through: [1, 2, 3, 4, 5, 6, 7],
        barrier_waits: [1, 2, 3],
        dropped_torn: 7,
        lost: [1, 2, 3, 4, 5],
        claims: [1, 2, 3],
        claim_answers: [4, 5, 6],
        peer_reads: [7, 8, 9, 10],
    }
}

/// Asserts the text of a snapshot, in full: each family has its `# TYPE` line before its samples,
/// a sample for every value of its label in the order of the values, the age of the oldest in
/// seconds, and the copy times as a histogram with cumulative buckets, the sum in seconds and the
/// count, whose `+Inf` bucket holds the time above the last bound; the reads that asked the
/// claimants are counted by outcome, `record`, `tombstone`, `none` and `unreachable`.
#[test]
fn a_snapshot_is_written_as_the_families_of_the_design() {
    let want = "\
# TYPE tierstore_outbox_acks_total counter
tierstore_outbox_acks_total{level=\"page\"} 1
tierstore_outbox_acks_total{level=\"disk\"} 2
tierstore_outbox_acks_total{level=\"hot\"} 3
tierstore_outbox_acks_total{level=\"cold\"} 4
# TYPE tierstore_outbox_unpassed_records gauge
tierstore_outbox_unpassed_records 5
# TYPE tierstore_outbox_unpassed_bytes gauge
tierstore_outbox_unpassed_bytes 600
# TYPE tierstore_outbox_lane_bytes gauge
tierstore_outbox_lane_bytes 700
# TYPE tierstore_outbox_oldest_unpassed_seconds gauge
tierstore_outbox_oldest_unpassed_seconds 1.5
# TYPE tierstore_outbox_copy_seconds histogram
tierstore_outbox_copy_seconds_bucket{le=\"0.005\"} 0
tierstore_outbox_copy_seconds_bucket{le=\"0.01\"} 0
tierstore_outbox_copy_seconds_bucket{le=\"0.025\"} 0
tierstore_outbox_copy_seconds_bucket{le=\"0.05\"} 0
tierstore_outbox_copy_seconds_bucket{le=\"0.1\"} 0
tierstore_outbox_copy_seconds_bucket{le=\"0.2\"} 0
tierstore_outbox_copy_seconds_bucket{le=\"0.5\"} 0
tierstore_outbox_copy_seconds_bucket{le=\"1\"} 1
tierstore_outbox_copy_seconds_bucket{le=\"2.5\"} 3
tierstore_outbox_copy_seconds_bucket{le=\"5\"} 3
tierstore_outbox_copy_seconds_bucket{le=\"10\"} 3
tierstore_outbox_copy_seconds_bucket{le=\"30\"} 3
tierstore_outbox_copy_seconds_bucket{le=\"60\"} 3
tierstore_outbox_copy_seconds_bucket{le=\"120\"} 3
tierstore_outbox_copy_seconds_bucket{le=\"300\"} 3
tierstore_outbox_copy_seconds_bucket{le=\"900\"} 3
tierstore_outbox_copy_seconds_bucket{le=\"+Inf\"} 4
tierstore_outbox_copy_seconds_sum 9
tierstore_outbox_copy_seconds_count 4
# TYPE tierstore_outbox_passed_total counter
tierstore_outbox_passed_total{outcome=\"created\"} 1
tierstore_outbox_passed_total{outcome=\"same\"} 2
tierstore_outbox_passed_total{outcome=\"cancelled\"} 3
tierstore_outbox_passed_total{outcome=\"deleted\"} 4
# TYPE tierstore_outbox_copy_failures_total counter
tierstore_outbox_copy_failures_total{reason=\"unavailable\"} 1
tierstore_outbox_copy_failures_total{reason=\"slow_down\"} 2
tierstore_outbox_copy_failures_total{reason=\"upstream_conflict\"} 3
tierstore_outbox_copy_failures_total{reason=\"full\"} 4
tierstore_outbox_copy_failures_total{reason=\"not_found\"} 5
tierstore_outbox_copy_failures_total{reason=\"refused\"} 6
tierstore_outbox_copy_failures_total{reason=\"read_back\"} 7
tierstore_outbox_copy_failures_total{reason=\"exists\"} 8
# TYPE tierstore_outbox_kept_records gauge
tierstore_outbox_kept_records 9
# TYPE tierstore_outbox_written_through_total counter
tierstore_outbox_written_through_total{reason=\"bytes\"} 1
tierstore_outbox_written_through_total{reason=\"records\"} 2
tierstore_outbox_written_through_total{reason=\"age\"} 3
tierstore_outbox_written_through_total{reason=\"sync_failed\"} 4
tierstore_outbox_written_through_total{reason=\"not_open\"} 5
tierstore_outbox_written_through_total{reason=\"unreadable\"} 6
tierstore_outbox_written_through_total{reason=\"unclaimed\"} 7
# TYPE tierstore_outbox_barrier_waits_total counter
tierstore_outbox_barrier_waits_total{outcome=\"passed\"} 1
tierstore_outbox_barrier_waits_total{outcome=\"deadline\"} 2
tierstore_outbox_barrier_waits_total{outcome=\"kept\"} 3
# TYPE tierstore_outbox_dropped_total counter
tierstore_outbox_dropped_total{why=\"torn\"} 7
# TYPE tierstore_outbox_lost_records_total counter
tierstore_outbox_lost_records_total{why=\"sync_failed\"} 1
tierstore_outbox_lost_records_total{why=\"read_back\"} 2
tierstore_outbox_lost_records_total{why=\"missing_at_start\"} 3
tierstore_outbox_lost_records_total{why=\"dropped\"} 4
tierstore_outbox_lost_records_total{why=\"fenced\"} 5
# TYPE tierstore_claims gauge
tierstore_claims{state=\"held\"} 1
tierstore_claims{state=\"lapsed\"} 2
tierstore_claims{state=\"released_unpassed\"} 3
# TYPE tierstore_claim_answers_total counter
tierstore_claim_answers_total{outcome=\"granted\"} 4
tierstore_claim_answers_total{outcome=\"renewed\"} 5
tierstore_claim_answers_total{outcome=\"refused\"} 6
# TYPE tierstore_peer_reads_total counter
tierstore_peer_reads_total{outcome=\"record\"} 7
tierstore_peer_reads_total{outcome=\"tombstone\"} 8
tierstore_peer_reads_total{outcome=\"none\"} 9
tierstore_peer_reads_total{outcome=\"unreachable\"} 10
";
    assert_eq!(render(&counted()), want);
}

/// Asserts that an outbox holding no record shows the age of its oldest as 0, not as a missing
/// series: the gauge keeps its `# TYPE` line and its sample.
#[test]
fn the_age_of_the_oldest_is_zero_when_no_record_is_held() {
    let none = OutboxMetrics {
        oldest_unpassed_ms: None,
        ..counted()
    };
    let text = render(&none);
    assert!(
        text.contains("# TYPE tierstore_outbox_oldest_unpassed_seconds gauge\ntierstore_outbox_oldest_unpassed_seconds 0\n"),
        "{text}"
    );
}

/// Asserts that every family of the text has exactly one `# TYPE` line before its samples, of the
/// kind of the design (the gauges, the one histogram, and every other family a counter), and that
/// a labelled family has one sample for each value of its label.
#[test]
fn every_family_has_one_type_line_of_its_kind_and_a_sample_for_each_label_value() {
    let text = render(&counted());
    // The samples of the histogram are named by its family and a suffix; `families` reads them
    // under the family's name.
    let named = ["_bucket", "_sum", "_count"]
        .iter()
        .fold(text.clone(), |text, suffix| {
            text.replace(
                &format!("tierstore_outbox_copy_seconds{suffix}"),
                "tierstore_outbox_copy_seconds",
            )
        });
    let found = families(&named).unwrap_or_else(|problem| panic!("{problem}\n{text}"));
    let kinds: BTreeMap<&str, &str> = found
        .iter()
        .map(|(name, kind, _)| (name.as_str(), kind.as_str()))
        .collect();
    let gauges = [
        "tierstore_outbox_unpassed_records",
        "tierstore_outbox_unpassed_bytes",
        "tierstore_outbox_lane_bytes",
        "tierstore_outbox_oldest_unpassed_seconds",
        "tierstore_outbox_kept_records",
    ];
    let labelled_gauges = ["tierstore_claims"];
    for (name, kind) in &kinds {
        let want = if gauges.contains(name) || labelled_gauges.contains(name) {
            "gauge"
        } else if *name == "tierstore_outbox_copy_seconds" {
            "histogram"
        } else {
            "counter"
        };
        assert_eq!(*kind, want, "{name}");
    }
    assert_eq!(found.len(), 16, "{text}");
    let labelled = [
        ("tierstore_outbox_acks_total", "level", 4),
        ("tierstore_outbox_passed_total", "outcome", 4),
        ("tierstore_outbox_copy_failures_total", "reason", 8),
        ("tierstore_outbox_written_through_total", "reason", 7),
        ("tierstore_outbox_barrier_waits_total", "outcome", 3),
        ("tierstore_outbox_dropped_total", "why", 1),
        ("tierstore_outbox_lost_records_total", "why", 5),
        ("tierstore_claims", "state", 3),
        ("tierstore_claim_answers_total", "outcome", 3),
        ("tierstore_peer_reads_total", "outcome", 4),
    ];
    for (name, label, values) in labelled {
        let (_, _, samples) = found.iter().find(|(n, _, _)| n == name).expect(name);
        assert_eq!(samples.len(), values, "{name}");
        let each = samples
            .iter()
            .all(|sample| sample.starts_with(&format!("{name}{{{label}=\"")));
        assert!(each, "{name}: {samples:?}");
    }
    let (_, _, samples) = found
        .iter()
        .find(|(n, _, _)| n == "tierstore_outbox_copy_seconds")
        .expect("the histogram");
    assert_eq!(samples.len(), COPY_BOUNDS_MS.len() + 3, "{samples:?}");
    for name in gauges {
        let (_, _, samples) = found.iter().find(|(n, _, _)| n == name).expect(name);
        assert_eq!(samples.len(), 1, "{name}");
    }
}

/// Asserts that a cache with no outbox shows none of the families, and that one with an outbox
/// shows every one of them, each at 0 before anything is written.
#[tokio::test]
async fn a_node_without_an_outbox_shows_none_of_the_families_and_one_with_shows_all() {
    let without = Rig::new("tsoutbox-metrics-none");
    let none = without.cache.metrics();
    assert!(!none.contains("tierstore_outbox_") && !none.contains("tierstore_claim"));
    assert!(!none.contains("tierstore_peer_"));

    let with = Rig::with("tsoutbox-metrics-some", |config| {
        config.write_through = true;
        let path = config.path.parent().unwrap().join("outbox");
        config.outbox = Some(OutboxSettings::at(path, 1 << 30));
    });
    with.cache.open_outbox(Manager::unlimited()).await.unwrap();
    let text = with.cache.metrics();
    let ours: Vec<&str> = text
        .lines()
        .filter(|line| {
            let line = line.trim_start_matches("# TYPE ");
            let ours = line.starts_with("tierstore_outbox_") || line.starts_with("tierstore_claim");
            ours || line.starts_with("tierstore_peer_")
        })
        .collect();
    let at_rest = OutboxMetrics {
        acks: [0; 4],
        unpassed_records: 0,
        unpassed_bytes: 0,
        lane_bytes: 0,
        oldest_unpassed_ms: None,
        copy: Histogram::default(),
        passed: [0; 4],
        failures: [0; 8],
        kept_records: 0,
        written_through: [0; 7],
        barrier_waits: [0; 3],
        dropped_torn: 0,
        lost: [0; 5],
        claims: [0; 3],
        claim_answers: [0; 3],
        peer_reads: [0; 4],
    };
    let want = render(&at_rest);
    assert_eq!(ours, want.lines().collect::<Vec<_>>(), "{text}");
}
