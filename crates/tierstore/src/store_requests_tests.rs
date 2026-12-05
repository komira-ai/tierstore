//! The request histogram of the stores: every request a store over S3 sent is counted under its
//! tier, the series of one store and operation are the bucket lines, the sum and the count, and a
//! proxy shows its marks store only when it has one.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use objstore_s3::Capabilities;
use objstore_s3::s3::fake::FakeS3;
use objstore_s3::s3::{OpTimes, REQUEST_BOUNDS, RequestOp};

use super::{REQUEST_SECONDS, histogram, render, seconds};
use crate::{Backend, MemoryBackend, Proxy, ProxyConfig, S3Backend, SystemClock};

fn backend(s3: &FakeS3) -> S3Backend {
    S3Backend::new(s3.config(Capabilities::default())).unwrap()
}

/// The sum of the `_count` samples of each tier in `text`.
fn counts_by_tier(text: &str) -> BTreeMap<String, u64> {
    let mut counts = BTreeMap::new();
    let prefix = format!("{REQUEST_SECONDS}_count{{tier=\"");
    for line in text.lines() {
        let Some(rest) = line.strip_prefix(&prefix) else {
            continue;
        };
        let (tier, _) = rest.split_once('"').unwrap();
        let (_, value) = line.rsplit_once(' ').unwrap();
        *counts.entry(tier.to_owned()).or_default() += value.parse::<u64>().unwrap();
    }
    counts
}

/// Asserts that each request each store sent, a refused one (a GET of a missing key) included,
/// is counted once in the histogram under the store's tier: the counts of a tier add up to the
/// requests its S3 service received, and a store that sent nothing counts nothing.
#[tokio::test]
async fn every_store_request_is_counted_in_the_request_histogram() {
    let (hot_s3, cold_s3, marks_s3) = (
        FakeS3::start().await,
        FakeS3::start().await,
        FakeS3::start().await,
    );
    let (hot, cold, marks) = (backend(&hot_s3), backend(&cold_s3), backend(&marks_s3));
    hot.put("a", Bytes::from_static(b"one")).await.unwrap();
    hot.get("a", None).await.unwrap();
    hot.head("a").await.unwrap();
    hot.list("").await.unwrap();
    hot.delete("a").await.unwrap();
    assert!(cold.get("missing", None).await.is_err());
    let text = render(&[("hot", &hot), ("cold", &cold), ("marks", &marks)]);
    let counts = counts_by_tier(&text);
    let sent = |s3: &FakeS3| s3.requests().len() as u64;
    let expected = BTreeMap::from([
        ("cold".to_owned(), sent(&cold_s3)),
        ("hot".to_owned(), sent(&hot_s3)),
        ("marks".to_owned(), 0),
    ]);
    assert_eq!(counts, expected, "{text}");
    assert!(sent(&hot_s3) >= 5, "{:?}", hot_s3.requests());
    assert_eq!(sent(&cold_s3), 1);
    let get = format!("{REQUEST_SECONDS}_count{{tier=\"cold\",op=\"get\"}} 1\n");
    assert!(text.contains(&get), "{text}");
}

/// Asserts the exact series of one store and operation: a bucket line for each bound with the
/// requests at or under it, `+Inf` with them all, then the sum in seconds and the count.
#[test]
fn the_series_of_an_operation_are_its_buckets_its_sum_and_its_count() {
    let mut at_most = [3; REQUEST_BOUNDS.len()];
    at_most[0] = 1;
    at_most[1] = 2;
    let times = OpTimes {
        at_most,
        count: 4,
        sum: Duration::from_millis(1500),
    };
    let mut text = String::new();
    histogram(&mut text, "tier=\"hot\",op=\"put\"", &times);
    let les = [
        "0.001", "0.002", "0.003", "0.005", "0.007", "0.01", "0.015", "0.02", "0.025", "0.05",
        "0.1", "0.25", "0.5", "1", "2.5", "5", "10", "30", "60",
    ];
    let mut expected = String::new();
    for (le, n) in les.iter().zip(at_most) {
        expected.push_str(&format!(
            "tierstore_store_request_seconds_bucket{{tier=\"hot\",op=\"put\",le=\"{le}\"}} {n}\n"
        ));
    }
    expected.push_str(
        "tierstore_store_request_seconds_bucket{tier=\"hot\",op=\"put\",le=\"+Inf\"} 4\n",
    );
    expected.push_str("tierstore_store_request_seconds_sum{tier=\"hot\",op=\"put\"} 1.5\n");
    expected.push_str("tierstore_store_request_seconds_count{tier=\"hot\",op=\"put\"} 4\n");
    assert_eq!(text, expected);
}

/// Asserts that the family has one `# TYPE` line and then, for a store not over S3, the series of
/// every operation in the order of [`RequestOp::ALL`], each at zero.
#[test]
fn a_store_not_over_s3_renders_every_operation_at_zero() {
    let memory = MemoryBackend::new();
    let text = render(&[("hot", &memory)]);
    let mut expected = "# TYPE tierstore_store_request_seconds histogram\n".to_owned();
    for op in RequestOp::ALL {
        histogram(
            &mut expected,
            &format!("tier=\"hot\",op=\"{}\"", op.name()),
            &OpTimes::default(),
        );
    }
    assert_eq!(text, expected);
    assert_eq!(text.lines().filter(|l| l.starts_with('#')).count(), 1);
    assert!(
        text.contains("tierstore_store_request_seconds_count{tier=\"hot\",op=\"session\"} 0\n")
    );
}

/// Asserts how a time is written: in seconds, with no trailing zeros, a whole number without a
/// point.
#[test]
fn a_time_is_written_in_seconds_as_prometheus_writes_a_number() {
    assert_eq!(seconds(Duration::from_millis(1)), "0.001");
    assert_eq!(seconds(Duration::from_millis(2500)), "2.5");
    assert_eq!(seconds(Duration::from_secs(60)), "60");
    assert_eq!(seconds(Duration::ZERO), "0");
}

/// Asserts that a proxy's metrics show the request histogram of its hot and cold stores, and of
/// its marks store only when it has one.
#[tokio::test]
async fn a_proxy_shows_the_requests_of_its_stores_and_of_its_marks_store_only_when_it_has_one() {
    let marks_series = "tierstore_store_request_seconds_count{tier=\"marks\",op=\"get\"} 0\n";
    for with_marks in [false, true] {
        let mut config = ProxyConfig::new("p1", 1 << 20, Arc::new(SystemClock));
        if with_marks {
            config.marks = Some(Arc::new(MemoryBackend::new()));
        }
        let hot: Arc<dyn Backend> = Arc::new(MemoryBackend::new());
        let cold: Arc<dyn Backend> = Arc::new(MemoryBackend::new());
        let proxy = Proxy::open(hot, cold, config).await.unwrap();
        let text = proxy.metrics();
        for tier in ["hot", "cold"] {
            let series =
                format!("tierstore_store_request_seconds_count{{tier=\"{tier}\",op=\"get\"}} 0\n");
            assert!(text.contains(&series), "{text}");
        }
        assert_eq!(text.contains(marks_series), with_marks, "{text}");
        assert_eq!(
            text.matches("# TYPE tierstore_store_request_seconds ")
                .count(),
            1
        );
    }
}
