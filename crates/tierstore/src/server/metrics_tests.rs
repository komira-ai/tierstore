//! `/metricz`: the counters of the proxy's reads, through the S3 front, the proxy and the two
//! tiers of the rig. Nothing waits and no test depends on time.

use bytes::Bytes;
use http_body_util::Full;
use hyper::{Request, StatusCode};

use crate::{ByteRange, Error, Op};

use super::testing::{Reply, Rig};
use crate::Backend;

pub(super) const BUDGET: u64 = 1 << 20;

/// Every series of `/metricz` with its labels, as the text names it.
const SERIES: &[&str] = &[
    "tierstore_hits_total{tier=\"hot\",op=\"get\"}",
    "tierstore_hits_total{tier=\"hot\",op=\"head\"}",
    "tierstore_hits_total{tier=\"cold\",op=\"get\"}",
    "tierstore_hits_total{tier=\"cold\",op=\"head\"}",
    "tierstore_misses_total{tier=\"hot\",op=\"get\"}",
    "tierstore_misses_total{tier=\"hot\",op=\"head\"}",
    "tierstore_misses_total{tier=\"cold\",op=\"get\"}",
    "tierstore_misses_total{tier=\"cold\",op=\"head\"}",
    "tierstore_read_errors_total{tier=\"hot\",op=\"get\"}",
    "tierstore_read_errors_total{tier=\"hot\",op=\"head\"}",
    "tierstore_read_errors_total{tier=\"cold\",op=\"get\"}",
    "tierstore_read_errors_total{tier=\"cold\",op=\"head\"}",
    "tierstore_reads_total{tier=\"hot\",op=\"get\"}",
    "tierstore_reads_total{tier=\"hot\",op=\"head\"}",
    "tierstore_reads_total{tier=\"cold\",op=\"get\"}",
    "tierstore_reads_total{tier=\"cold\",op=\"head\"}",
    "tierstore_bytes_served_total{tier=\"hot\"}",
    "tierstore_bytes_served_total{tier=\"cold\"}",
    "tierstore_bytes_read_total{tier=\"hot\"}",
    "tierstore_bytes_read_total{tier=\"cold\"}",
    "tierstore_promotions_total",
    "tierstore_promoted_bytes_total",
    "tierstore_promotions_skipped_total{reason=\"critical\"}",
    "tierstore_promotions_skipped_total{reason=\"full\"}",
    "tierstore_promotions_skipped_total{reason=\"raced\"}",
    "tierstore_promotions_skipped_total{reason=\"failed\"}",
    "tierstore_drain_late_requests_total",
    "tierstore_s3_put_failures_total{reason=\"timeout\"}",
    "tierstore_s3_put_failures_total{reason=\"incomplete\"}",
    "tierstore_s3_put_failures_total{reason=\"bad_digest\"}",
    "tierstore_s3_put_failures_total{reason=\"too_large\"}",
    "tierstore_s3_put_failures_total{reason=\"busy\"}",
    "tierstore_s3_put_failures_total{reason=\"exists\"}",
    "tierstore_s3_put_failures_total{reason=\"upstream\"}",
    "tierstore_s3_put_failures_total{reason=\"other\"}",
    "tierstore_s3_connections_open",
    "tierstore_s3_reads_in_flight",
    "tierstore_s3_reads_refused_total",
    "tierstore_s3_bodies_in_flight",
    "tierstore_s3_bodies_waiting",
    "tierstore_s3_connections_limit",
    "tierstore_s3_reads_limit",
    "tierstore_s3_bodies_limit",
    "tierstore_s3_detached_in_flight",
    "tierstore_s3_detached_refused_total",
];

async fn metricz(rig: &Rig) -> Reply {
    let request = Request::builder()
        .method("GET")
        .uri("/metricz")
        .body(Full::new(Bytes::new()))
        .unwrap();
    rig.send_raw(request).await
}

/// The value of the series `name` in the text of a `/metricz`.
pub(super) fn sample(text: &str, name: &str) -> u64 {
    let prefix = format!("{name} ");
    let line = text
        .lines()
        .find(|line| line.starts_with(&prefix))
        .unwrap_or_else(|| panic!("no series {name} in:\n{text}"));
    line[prefix.len()..].parse().expect("a number")
}

/// The value of the series `name` on the `/metricz` of the rig.
async fn value(rig: &Rig, name: &str) -> u64 {
    sample(&metricz(rig).await.body, name)
}

pub(super) const HOT_HIT_GET: &str = "tierstore_hits_total{tier=\"hot\",op=\"get\"}";
pub(super) const HOT_MISS_GET: &str = "tierstore_misses_total{tier=\"hot\",op=\"get\"}";
pub(super) const HOT_ERR_GET: &str = "tierstore_read_errors_total{tier=\"hot\",op=\"get\"}";
pub(super) const HOT_READS_GET: &str = "tierstore_reads_total{tier=\"hot\",op=\"get\"}";
pub(super) const HOT_HIT_HEAD: &str = "tierstore_hits_total{tier=\"hot\",op=\"head\"}";
pub(super) const HOT_MISS_HEAD: &str = "tierstore_misses_total{tier=\"hot\",op=\"head\"}";
pub(super) const HOT_ERR_HEAD: &str = "tierstore_read_errors_total{tier=\"hot\",op=\"head\"}";
pub(super) const HOT_READS_HEAD: &str = "tierstore_reads_total{tier=\"hot\",op=\"head\"}";
pub(super) const COLD_HIT_GET: &str = "tierstore_hits_total{tier=\"cold\",op=\"get\"}";
pub(super) const COLD_MISS_GET: &str = "tierstore_misses_total{tier=\"cold\",op=\"get\"}";
pub(super) const COLD_ERR_GET: &str = "tierstore_read_errors_total{tier=\"cold\",op=\"get\"}";
pub(super) const COLD_READS_GET: &str = "tierstore_reads_total{tier=\"cold\",op=\"get\"}";
pub(super) const COLD_HIT_HEAD: &str = "tierstore_hits_total{tier=\"cold\",op=\"head\"}";
pub(super) const COLD_MISS_HEAD: &str = "tierstore_misses_total{tier=\"cold\",op=\"head\"}";
pub(super) const COLD_ERR_HEAD: &str = "tierstore_read_errors_total{tier=\"cold\",op=\"head\"}";
pub(super) const COLD_READS_HEAD: &str = "tierstore_reads_total{tier=\"cold\",op=\"head\"}";
pub(super) const HOT_SERVED: &str = "tierstore_bytes_served_total{tier=\"hot\"}";
pub(super) const COLD_SERVED: &str = "tierstore_bytes_served_total{tier=\"cold\"}";
pub(super) const HOT_BYTES: &str = "tierstore_bytes_read_total{tier=\"hot\"}";
pub(super) const COLD_BYTES: &str = "tierstore_bytes_read_total{tier=\"cold\"}";

/// Every series of the request histogram of the stores (`store_requests.rs`) of the rig's proxy,
/// over a hot and a cold store and no marks store: of each operation of each store, a bucket for
/// each bound and `+Inf`, the sum and the count.
fn request_series() -> Vec<String> {
    const OPS: [&str; 8] = [
        "get",
        "head",
        "put",
        "copy",
        "delete",
        "list",
        "multipart",
        "session",
    ];
    const LES: [&str; 20] = [
        "0.001", "0.002", "0.003", "0.005", "0.007", "0.01", "0.015", "0.02", "0.025", "0.05",
        "0.1", "0.25", "0.5", "1", "2.5", "5", "10", "30", "60", "+Inf",
    ];
    let family = "tierstore_store_request_seconds";
    let mut series = Vec::new();
    for tier in ["hot", "cold"] {
        for op in OPS {
            let labels = format!("tier=\"{tier}\",op=\"{op}\"");
            for le in LES {
                series.push(format!("{family}_bucket{{{labels},le=\"{le}\"}}"));
            }
            series.push(format!("{family}_sum{{{labels}}}"));
            series.push(format!("{family}_count{{{labels}}}"));
        }
    }
    series
}

fn skipped(reason: &str) -> String {
    format!("tierstore_promotions_skipped_total{{reason=\"{reason}\"}}")
}

/// A rig with the object `key` in the cold tier only.
async fn cold_only(key: &str, body: &'static [u8]) -> Rig {
    let rig = Rig::new(BUDGET).await;
    rig.cold_mem
        .put(key, Bytes::from_static(body))
        .await
        .unwrap();
    rig
}

/// Asserts that `/metricz` answers without a signature with every series, labels included, at
/// zero before any read, and the gauges of the limits of the front's bounds at the defaults of
/// their settings. It would catch a renamed or
/// dropped series, a label that changed, and a probe that asks for a key.
#[tokio::test]
async fn metricz_lists_every_series_with_its_labels() {
    let rig = Rig::new(BUDGET).await;
    let reply = metricz(&rig).await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.header("content-type"), "text/plain");
    for &series in SERIES {
        let want = match series {
            "tierstore_s3_connections_limit" => 8192,
            "tierstore_s3_reads_limit" => 512,
            "tierstore_s3_bodies_limit" => 32,
            _ => 0,
        };
        assert_eq!(value(&rig, series).await, want, "{series}");
    }
    let text = metricz(&rig).await.body;
    for series in request_series() {
        assert_eq!(sample(&text, &series), 0, "{series}");
    }
}

/// Asserts that `/metricz` has the build gauge with the crate version and the commit the build
/// embeds, with value 1, once, whatever else the server has. It would catch a gauge that is not
/// exported, one that names another version or no commit, and one on only some shapes.
#[tokio::test]
async fn metricz_has_the_build_gauge_with_version_and_commit() {
    use super::build_info::{COMMIT, VERSION};
    let expected = format!("tierstore_build_info{{version=\"{VERSION}\",commit=\"{COMMIT}\"}} 1");
    for rig in [
        Rig::new(BUDGET).await,
        Rig::with(BUDGET, |config| config.proxy = None).await,
    ] {
        let body = metricz(&rig).await.body;
        let lines: Vec<&str> = body.lines().collect();
        let found = lines.iter().filter(|l| **l == expected).count();
        assert_eq!(found, 1, "{body}");
        assert!(
            body.contains("# TYPE tierstore_build_info gauge\n"),
            "{body}"
        );
        assert!(!COMMIT.is_empty());
    }
}

/// Asserts that a server given a slot renders it as the `slot` label of the build gauge, on a
/// storage shape and on one with no proxy, and that a server given none renders no `slot` text
/// anywhere. Where the hook is built (Linux and macOS) it also asserts that the update hook's
/// reader finds the slot, the version and the commit in that text. It would catch a gauge that
/// never names its slot (the hook's probe through the public port then never sees the new
/// instance), and a label added to every scrape.
#[tokio::test]
async fn metricz_names_the_slot_in_the_build_gauge_only_when_there_is_one() {
    use super::build_info::{COMMIT, VERSION};
    for rig in [
        Rig::with(BUDGET, |config| config.slot = Some(9301)).await,
        Rig::with(BUDGET, |config| {
            config.proxy = None;
            config.slot = Some(9301);
        })
        .await,
    ] {
        let body = metricz(&rig).await.body;
        let labels = format!("version=\"{VERSION}\",commit=\"{COMMIT}\",slot=\"9301\"");
        let expected = format!("tierstore_build_info{{{labels}}} 1");
        assert_eq!(
            body.lines().filter(|l| **l == expected).count(),
            1,
            "{body}"
        );
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            let build = super::update_hook::build_of(&body).expect("a gauge");
            assert!(build.is(VERSION), "{body}");
            assert_eq!(build.slot, Some(9301), "{body}");
        }
    }
    let plain = metricz(&Rig::new(BUDGET).await).await.body;
    assert!(!plain.contains("slot"), "{plain}");
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    assert_eq!(
        super::update_hook::build_of(&plain).expect("a gauge").slot,
        None
    );
}

/// Asserts that a server started from a file renders the digest of that file as the one sample of
/// `tierstore_config_info`, after the build gauge, on a storage shape and on one with no proxy,
/// and that a server not started from a file renders no such text. Where the hook is built it also
/// asserts that the update hook's reader finds that digest, and none in the plain text. It would
/// catch a digest that never reaches `/metricz` (the hook of a Mac then never sees a config update
/// served) and a block on a server that read no file.
#[tokio::test]
async fn metricz_names_the_digest_of_the_file_the_server_read_only_when_there_is_one() {
    let sha = super::build_info::config_sha256("[server]\n");
    for rig in [
        Rig::with(BUDGET, |config| config.config_sha256 = Some(sha.clone())).await,
        Rig::with(BUDGET, |config| {
            config.proxy = None;
            config.config_sha256 = Some(sha.clone());
        })
        .await,
    ] {
        let body = metricz(&rig).await.body;
        let block = super::build_info::config_gauge(&sha);
        assert_eq!(body.matches(block.as_str()).count(), 1, "{body}");
        assert!(body.ends_with(&block), "{body}");
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        assert_eq!(
            super::update_hook::config_of(&body).as_deref(),
            Some(sha.as_str())
        );
    }
    let plain = metricz(&Rig::new(BUDGET).await).await.body;
    assert!(!plain.contains("tierstore_config_info"), "{plain}");
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    assert_eq!(super::update_hook::config_of(&plain), None);
}

/// Asserts that a server with no proxy and no OCI front answers `/metricz` 200 with one comment
/// line that names the sources, and then the server's own series, the late requests of the drain,
/// the failed puts of each reason and the gauges and counter of its bounds (`bounds`), at zero,
/// then the gauges of their limits at the defaults of their settings, and
/// the heap's committed bytes, of which only the form is asserted (the value is mimalloc's), and
/// (left out here, checked on its own) the build gauge,
/// and nothing else. It would catch a probe that fails or says
/// nothing when there is nothing to count, and a server whose own series is shown only with a
/// source.
#[tokio::test]
async fn metricz_without_a_source_is_the_line_naming_them_and_the_servers_own_series() {
    let rig = Rig::with(BUDGET, |config| config.proxy = None).await;
    let reply = metricz(&rig).await;
    assert_eq!(reply.status, StatusCode::OK);
    let lines: Vec<&str> = reply
        .body
        .lines()
        .filter(|line| !line.contains("tierstore_build_info"))
        .filter(|line| !line.contains("tierstore_heap_resident_bytes"))
        .collect();
    let heap: Vec<&str> = reply
        .body
        .lines()
        .filter(|line| line.contains("tierstore_heap_resident_bytes"))
        .collect();
    assert_eq!(heap.len(), 2, "{}", reply.body);
    assert_eq!(heap[0], "# TYPE tierstore_heap_resident_bytes gauge");
    // The sample is a whole number of bytes; its value is what mimalloc has committed, which is
    // its own to decide, so it is not asserted.
    let committed = heap[1].strip_prefix("tierstore_heap_resident_bytes ");
    assert!(
        committed.is_some_and(|value| value.parse::<u64>().is_ok()),
        "{}",
        reply.body
    );
    let bounds = super::bounds::bound_families(0, 0, 0, (0, 0));
    let limits = super::bounds::limit_families(8192, 512, 32);
    let detached = super::bounds::detached_families(0, 0);
    // The source line, two of the drain, nine of the failed puts, then the bounds, the limits and
    // the detached calls.
    let own = 12 + bounds.lines().count() + limits.lines().count() + detached.lines().count();
    assert_eq!(lines.len(), own, "{}", reply.body);
    for name in ["proxy", "OCI read front", "local cache"] {
        assert!(
            lines[0].starts_with('#') && lines[0].contains(name),
            "{}",
            reply.body
        );
    }
    assert_eq!(
        lines[1],
        "# TYPE tierstore_drain_late_requests_total counter"
    );
    assert_eq!(lines[2], "tierstore_drain_late_requests_total 0");
    assert_eq!(lines[3], "# TYPE tierstore_s3_put_failures_total counter");
    let reasons = [
        "timeout",
        "incomplete",
        "bad_digest",
        "too_large",
        "busy",
        "exists",
        "upstream",
        "other",
    ];
    for (line, reason) in lines[4..12].iter().zip(reasons) {
        let want = format!("tierstore_s3_put_failures_total{{reason=\"{reason}\"}} 0");
        assert_eq!(*line, want);
    }
    assert_eq!(lines[12..].join("\n") + "\n", bounds + &limits + &detached);
}

/// Asserts that a server with a proxy and an OCI front shows both blocks, the proxy's first, each
/// ending in a newline so that no two lines run together, and that the series of the one do not
/// replace those of the other. It would catch a probe that picks one block.
#[tokio::test]
async fn metricz_renders_every_block_the_server_has() {
    let oci = std::sync::Arc::new(super::oci::OciMetrics::default());
    let rig = Rig::with(BUDGET, |config| config.oci_metrics = Some(oci)).await;
    let body = metricz(&rig).await.body;
    let proxy = body.find("tierstore_hits_total{").expect("the proxy block");
    let front = body
        .find("tierstore_oci_requests_total{")
        .expect("the OCI block");
    assert!(proxy < front, "{body}");
    assert!(body.ends_with('\n'), "{body}");
    assert_eq!(sample(&body, HOT_HIT_GET), 0);
    assert!(!body.contains("no proxy"), "{body}");
}

/// Asserts that a GET of an object only in the cold tier counts a hot miss, a cold read, a cold
/// hit and the bytes read from the cold tier and served, and that a second GET counts the same
/// again, since the read copies nothing into the hot tier (the copy is the reconciler's, on an
/// entry). It would catch a cold read that is not counted, and bytes counted on the wrong tier.
#[tokio::test]
async fn a_get_of_a_cold_object_counts_the_cold_read() {
    let rig = cold_only("obj", b"twelve bytes").await;
    let first = rig.get("obj", None).await;
    assert_eq!(first.status, StatusCode::OK);
    assert_eq!(first.body, "twelve bytes");
    assert_eq!(value(&rig, HOT_MISS_GET).await, 1);
    assert_eq!(value(&rig, COLD_READS_GET).await, 1);
    assert_eq!(value(&rig, COLD_HIT_GET).await, 1);
    assert_eq!(value(&rig, COLD_MISS_GET).await, 0);
    assert_eq!(value(&rig, HOT_HIT_GET).await, 0);
    assert_eq!(value(&rig, COLD_BYTES).await, 12);
    assert_eq!(value(&rig, COLD_SERVED).await, 12);
    assert_eq!(value(&rig, HOT_SERVED).await, 0);
    // The front opens the read with one call per tier: no head is made.
    assert_eq!(value(&rig, HOT_MISS_HEAD).await, 0);
    assert_eq!(value(&rig, COLD_READS_HEAD).await, 0);

    let second = rig.get("obj", None).await;
    assert_eq!(second.body, "twelve bytes");
    assert_eq!(value(&rig, HOT_MISS_GET).await, 2);
    assert_eq!(value(&rig, HOT_HIT_GET).await, 0);
    assert_eq!(value(&rig, HOT_HIT_HEAD).await, 0);
    assert_eq!(value(&rig, HOT_SERVED).await, 0);
    assert_eq!(value(&rig, COLD_READS_GET).await, 2);
    assert_eq!(value(&rig, COLD_READS_HEAD).await, 0);
    assert_eq!(value(&rig, COLD_SERVED).await, 24);
}

/// Asserts that a GET of an object in the hot tier counts a hot hit and its bytes and no cold
/// read or miss. It would catch a hit counted against the cold tier.
#[tokio::test]
async fn a_get_of_a_hot_object_counts_only_a_hot_hit() {
    let rig = Rig::new(BUDGET).await;
    assert_eq!(rig.put("hot", b"hello").await.status, StatusCode::OK);
    assert_eq!(rig.get("hot", None).await.body, "hello");
    assert_eq!(value(&rig, HOT_HIT_GET).await, 1);
    assert_eq!(value(&rig, HOT_READS_GET).await, 1);
    assert_eq!(value(&rig, HOT_SERVED).await, 5);
    assert_eq!(value(&rig, HOT_BYTES).await, 5);
    assert_eq!(value(&rig, COLD_BYTES).await, 0);
    assert_eq!(value(&rig, HOT_MISS_GET).await, 0);
    assert_eq!(value(&rig, COLD_READS_GET).await, 0);
    assert_eq!(value(&rig, COLD_READS_HEAD).await, 0);
    assert_eq!(value(&rig, COLD_SERVED).await, 0);
}

/// Asserts that a GET of a key neither tier holds counts a miss on each tier (on the get, the
/// one call the front makes) and one cold read, counts nothing on the head, and serves and
/// serves nothing. It would catch a missing key that is not counted as a miss.
#[tokio::test]
async fn a_get_of_a_missing_key_counts_a_miss_on_each_tier() {
    let rig = Rig::new(BUDGET).await;
    assert_eq!(rig.get("nope", None).await.status, StatusCode::NOT_FOUND);
    assert_eq!(value(&rig, HOT_MISS_GET).await, 1);
    assert_eq!(value(&rig, COLD_MISS_GET).await, 1);
    assert_eq!(value(&rig, COLD_READS_GET).await, 1);
    assert_eq!(value(&rig, HOT_READS_HEAD).await, 0);
    assert_eq!(value(&rig, COLD_READS_HEAD).await, 0);
    assert_eq!(value(&rig, HOT_HIT_GET).await, 0);
    assert_eq!(value(&rig, COLD_HIT_GET).await, 0);
    assert_eq!(value(&rig, HOT_SERVED).await, 0);
    assert_eq!(value(&rig, COLD_SERVED).await, 0);
}

/// Asserts that a ranged GET of a cold object serves the bytes of the range, reads only the range
/// from the cold tier and asks for no copy-back, so a second ranged GET is served by the cold tier
/// again. It would catch cold bytes counted as the whole object, and a ranged read that copies
/// the object back.
#[tokio::test]
async fn a_ranged_get_of_a_cold_object_serves_and_reads_only_the_range() {
    let rig = cold_only("obj", b"0123456789").await;
    let reply = rig.get("obj", Some("bytes=2-4")).await;
    assert_eq!(reply.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(reply.body, "234");
    assert_eq!(value(&rig, COLD_SERVED).await, 3);
    assert_eq!(value(&rig, COLD_BYTES).await, 3);
    let again = rig.get("obj", Some("bytes=5-9")).await;
    assert_eq!(again.body, "56789");
    assert_eq!(value(&rig, HOT_SERVED).await, 0);
    assert_eq!(value(&rig, COLD_SERVED).await, 8);
}

/// Asserts that a HEAD of a cold object counts a hot miss, a cold read and a cold hit on the
/// head, serves no bytes and copies nothing back. It would catch a head that asks for a copy-back.
#[tokio::test]
async fn a_head_of_a_cold_object_counts_the_read_and_copies_nothing() {
    let rig = cold_only("obj", b"abc").await;
    assert_eq!(rig.call("HEAD", "obj", b"").await.status, StatusCode::OK);
    assert_eq!(value(&rig, HOT_MISS_HEAD).await, 1);
    assert_eq!(value(&rig, COLD_READS_HEAD).await, 1);
    assert_eq!(value(&rig, COLD_HIT_HEAD).await, 1);
    assert_eq!(value(&rig, COLD_READS_GET).await, 0);
    assert_eq!(value(&rig, COLD_SERVED).await, 0);
    assert_eq!(rig.call("HEAD", "obj", b"").await.status, StatusCode::OK);
    assert_eq!(value(&rig, HOT_HIT_HEAD).await, 0);
    assert_eq!(value(&rig, COLD_HIT_HEAD).await, 2);
}

/// Asserts that a cold read for which no copy-back is asked, because the hot tier is at its
/// critical mark, counts the reason, and that the read itself is answered. It would catch a
/// reason that is not counted.
#[tokio::test]
async fn a_cold_read_with_no_copy_back_asked_counts_why() {
    let rig = cold_only("a", b"aaaa").await;
    // 96 percent of the budget: above the critical mark (95), below the budget, which is `Full`.
    let hot_bytes = BUDGET / 100 * 96;
    let json = format!(
        r#"{{"hot_bytes":{hot_bytes},"copy_lag":0,"time":{}}}"#,
        super::testing::NOW
    );
    rig.hot_mem
        .put("_tiering/usage", Bytes::from(json))
        .await
        .unwrap();
    assert_eq!(rig.get("a", None).await.body, "aaaa");
    assert_eq!(value(&rig, &skipped("critical")).await, 1);
}

/// Asserts that a read that fails with something other than "not found" counts neither a hit
/// nor a miss on the tier that failed, and that a range past the end of a cold object is an
/// error that serves no bytes. It would catch an outage counted as a miss, which would lower
/// the hit rate of a tier that is down.
#[tokio::test]
async fn a_failed_read_is_not_counted_as_a_hit_or_a_miss() {
    let rig = cold_only("obj", b"abc").await;
    let proxy = rig.config.proxy.clone().expect("a proxy");

    rig.hot.fail_next(Op::Get, 1);
    assert!(matches!(
        proxy.get("obj", None).await,
        Err(Error::Unavailable(_))
    ));
    rig.hot.fail_next(Op::Head, 1);
    assert!(matches!(
        proxy.head("obj").await,
        Err(Error::Unavailable(_))
    ));
    assert_eq!(value(&rig, HOT_ERR_GET).await, 1);
    assert_eq!(value(&rig, HOT_ERR_HEAD).await, 1);
    assert_eq!(
        value(&rig, HOT_HIT_GET).await + value(&rig, HOT_HIT_HEAD).await,
        0
    );
    assert_eq!(value(&rig, HOT_MISS_GET).await, 0);
    assert_eq!(value(&rig, HOT_MISS_HEAD).await, 0);
    assert_eq!(value(&rig, COLD_READS_GET).await, 0);

    rig.cold.fail_next(Op::Get, 1);
    assert!(matches!(
        proxy.get("obj", None).await,
        Err(Error::Unavailable(_))
    ));
    rig.cold.fail_next(Op::Head, 1);
    assert!(matches!(
        proxy.head("obj").await,
        Err(Error::Unavailable(_))
    ));
    assert_eq!(value(&rig, COLD_ERR_GET).await, 1);
    assert_eq!(value(&rig, COLD_ERR_HEAD).await, 1);
    assert_eq!(value(&rig, COLD_READS_GET).await, 1);
    assert_eq!(value(&rig, COLD_READS_HEAD).await, 1);
    assert_eq!(value(&rig, COLD_HIT_GET).await, 0);
    assert_eq!(value(&rig, COLD_MISS_GET).await, 0);
    assert_eq!(value(&rig, COLD_HIT_HEAD).await, 0);
    assert_eq!(value(&rig, COLD_MISS_HEAD).await, 0);

    // A range past the end of the object: the cold tier is asked for the range alone, cannot
    // give it, and nothing is read or copied.
    let past = proxy.get("obj", Some(ByteRange::new(9, 1))).await;
    assert!(past.is_err());
    assert_eq!(value(&rig, COLD_SERVED).await, 0);
    assert_eq!(value(&rig, COLD_BYTES).await, 0);
}

/// Asserts that an object deleted between the head and the get (the get finds neither tier)
/// counts a miss on each tier for the get. It would catch a get miss that is never counted.
#[tokio::test]
async fn a_get_that_finds_neither_tier_counts_a_get_miss() {
    let rig = Rig::new(BUDGET).await;
    let proxy = rig.config.proxy.clone().expect("a proxy");
    assert!(matches!(
        proxy.get("gone", None).await,
        Err(Error::NotFound(_))
    ));
    assert_eq!(value(&rig, HOT_MISS_GET).await, 1);
    assert_eq!(value(&rig, COLD_MISS_GET).await, 1);
    assert_eq!(value(&rig, COLD_READS_GET).await, 1);
}

/// Asserts that a hot tier that is down, met by a GET through the S3 front, moves
/// `read_errors_total` of the hot tier and leaves every hit and miss where it was, and that the
/// reads of the cold tier, which was never asked, stay at zero. It would catch an outage that
/// counts as a miss (the hit rate of a tier that is down would fall) or as nothing.
#[tokio::test]
async fn a_hot_outage_moves_the_error_counter_and_not_the_hit_rate() {
    let rig = cold_only("obj", b"abc").await;
    rig.hot.set_down(true);
    let reply = rig.get("obj", None).await;
    assert_ne!(reply.status, StatusCode::OK);
    assert_eq!(value(&rig, HOT_ERR_GET).await, 1);
    assert_eq!(value(&rig, HOT_READS_GET).await, 1);
    for series in [
        HOT_HIT_GET,
        HOT_HIT_HEAD,
        HOT_MISS_GET,
        HOT_MISS_HEAD,
        HOT_READS_HEAD,
        COLD_READS_GET,
        COLD_READS_HEAD,
    ] {
        assert_eq!(value(&rig, series).await, 0, "{series}");
    }
}

/// Asserts that a GET whose cold read finds nothing (the object is there for a head, and not for
/// the read) counts a cold miss at `op="get"` and answers 404, and counts nothing at `op="head"`,
/// which the front does not make.
#[tokio::test]
async fn a_get_whose_cold_read_finds_nothing_counts_a_cold_get_miss() {
    let rig = cold_only("obj", b"abc").await;
    rig.cold
        .fail_next_with(Op::Get, Error::NotFound("obj".to_owned()));
    let reply = rig.get("obj", None).await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    assert_eq!(value(&rig, COLD_READS_HEAD).await, 0);
    assert_eq!(value(&rig, COLD_MISS_GET).await, 1);
    assert_eq!(value(&rig, COLD_HIT_GET).await, 0);
    assert_eq!(value(&rig, HOT_MISS_GET).await, 1);
    assert_eq!(value(&rig, COLD_SERVED).await, 0);
}

/// Asserts that no series of `/metricz` is named twice, whatever its value, and that every line
/// is a comment or `name value` or `name{labels} value`, and that the only series beyond
/// `SERIES` and the request histogram of the stores are `tierstore_build_info` and
/// `tierstore_heap_resident_bytes`. It would catch two code paths that emit the same series,
/// which a scraper takes as a duplicate and drops, and an unlisted series in place of the gauge.
#[tokio::test]
async fn no_series_is_emitted_twice() {
    let rig = cold_only("obj", b"abc").await;
    assert_eq!(rig.get("obj", None).await.status, StatusCode::OK);
    let text = metricz(&rig).await.body;
    let mut seen = std::collections::BTreeSet::new();
    for line in text.lines().filter(|line| !line.starts_with('#')) {
        let (name, number) = line.rsplit_once(' ').expect("name and value");
        assert!(number.parse::<u64>().is_ok(), "{line}");
        assert!(seen.insert(name.to_owned()), "{name} twice in:\n{text}");
    }
    // Every series of SERIES and of the request histogram, and two more: the build gauge, whose
    // labels name the build and so are not in the list, and the heap's committed bytes, shown
    // whenever mimalloc's statistics can be read. Any other extra series fails here.
    let requests = request_series();
    let extra: Vec<&String> = seen
        .iter()
        .filter(|name| !SERIES.contains(&name.as_str()) && !requests.contains(name))
        .collect();
    assert_eq!(extra.len(), 2, "series beyond SERIES: {extra:?}");
    assert!(
        extra[0].starts_with("tierstore_build_info{"),
        "the first series beyond SERIES is {}, not tierstore_build_info",
        extra[0]
    );
    assert_eq!(extra[1], "tierstore_heap_resident_bytes");
    assert_eq!(
        seen.len(),
        SERIES.len() + requests.len() + 2,
        "a series of SERIES or of the request histogram is missing"
    );
}

/// Asserts that a ranged GET of a cold object while the hot tier is above its critical mark
/// reads only the range from the cold tier (bytes read equal bytes served), copies nothing and
/// counts a `critical` skip. It would catch bytes read counted as the whole object where the
/// proxy asked for the part.
#[tokio::test]
async fn a_ranged_get_of_a_cold_object_with_the_hot_tier_critical_reads_the_part() {
    let rig = cold_only("obj", b"0123456789").await;
    let hot_bytes = BUDGET / 100 * 96;
    let json = format!(
        r#"{{"hot_bytes":{hot_bytes},"copy_lag":0,"time":{}}}"#,
        super::testing::NOW
    );
    rig.hot_mem
        .put("_tiering/usage", Bytes::from(json))
        .await
        .unwrap();
    let reply = rig.get("obj", Some("bytes=2-4")).await;
    assert_eq!(reply.body, "234");
    assert_eq!(value(&rig, COLD_BYTES).await, 3);
    assert_eq!(value(&rig, COLD_SERVED).await, 3);
    assert_eq!(value(&rig, COLD_HIT_GET).await, 1);
    assert_eq!(value(&rig, &skipped("critical")).await, 1);
}
