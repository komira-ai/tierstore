//! The preparations gauge of a `/metricz` text, and the bounded gauges beside their limits.

use std::sync::Arc;

use tierstore::server::local_cache::{CacheConfig, LocalCache, SystemDisk};
use tierstore::{MemoryBackend, TestClock};
use tierstore_testkit::dir::TestDir;

use super::*;

/// Asserts that each gauge is read from its own series, summed over its labels when its name has
/// none, and the one series with exactly the labels its name has (the sources are the row of the
/// resource `sources` of `tierstore_resource_held`, not the row of any other resource),
/// whatever its help and type lines and the metrics around it, with a gauge the text lacks left
/// none.
#[test]
fn each_gauge_is_the_sum_of_its_series() {
    let text = "\
# HELP tierstore_resource_held What is charged against each resource.
# TYPE tierstore_resource_held gauge
tierstore_resource_held{resource=\"memory\"} 7
tierstore_resource_held{resource=\"sources\"} 1048576
tierstore_resource_held{resource=\"sources_other\"} 9
tierstore_provider_preparing_total 5
tierstore_provider_preparing{class=\"a\"} 3
tierstore_provider_preparing{class=\"b\"} 4
tierstore_cache_bytes 99
";
    assert_eq!(
        Gauges::of(text),
        Gauges {
            preparing: Some(7),
            bounded: [
                Bounded {
                    value: Some(1_048_576),
                    limit: None,
                },
                Bounded::default(),
            ],
        }
    );
    assert_eq!(
        Gauges::of("tierstore_provider_preparing 2.0\nbroken\ntierstore_provider_preparing x\n"),
        Gauges {
            preparing: Some(2),
            bounded: [Bounded::default(); 2],
        }
    );
    assert_eq!(Gauges::of(""), Gauges::default());
}

/// Asserts that the node is idle when the gauge of the preparations is 0, and otherwise that it
/// is named with its value, or as not shown if the node does not show it.
#[test]
fn the_node_is_idle_when_the_preparations_gauge_is_zero() {
    let idle = Gauges {
        preparing: Some(0),
        ..Gauges::default()
    };
    assert_eq!(idle.idle(), Ok(()));
    let busy = Gauges {
        preparing: Some(3),
        ..Gauges::default()
    };
    assert_eq!(busy.idle(), Err(format!("{PREPARING} 3")));
    assert_eq!(
        Gauges::default().idle(),
        Err(format!("{PREPARING} not shown"))
    );
}

/// Asserts that the `/metricz` page of a cache node's cache, as the node renders it, shows every
/// gauge the harness reads, each 0 while nothing is under way, so a fresh node is idle. It catches
/// a harness that waits for a gauge the node no longer shows (it would call such a node busy for
/// ever, with `<name> not shown`), and a node that stops showing one the harness reads.
#[tokio::test]
async fn a_fresh_node_s_own_page_shows_every_gauge_and_is_idle() {
    let dir = TestDir::under(std::env::temp_dir(), "blackbox-metricz");
    let mut config = CacheConfig::new(dir.path().join("cache"), 1 << 20, Vec::new());
    // No floor of free space: what the cache keeps does not hang on the free space of the
    // machine the test runs on.
    config.free_floor = 0;
    let cache = LocalCache::open(
        config,
        Arc::new(MemoryBackend::new()),
        Arc::new(SystemDisk),
        Arc::new(TestClock::new()),
    )
    .expect("the cache opens in its scratch directory");
    let gauges = Gauges::of(&cache.metrics());
    assert_eq!(gauges.preparing, Some(0));
    assert_eq!(gauges.idle(), Ok(()));
}

/// Asserts that each bounded gauge is read beside its `_limit`, and that a gauge over its limit is
/// named with both, one at its limit is not, and a gauge or a limit the node does not show is named
/// as not shown, in the order of [`BOUNDED`]; the preparations, which a node admits by the bytes of
/// their lists and shows no limit of, are not judged, whatever their count.
#[test]
fn a_bounded_gauge_is_judged_by_the_limit_the_node_shows() {
    let text = "\
tierstore_provider_preparing 9
tierstore_resource_held{resource=\"sources\"} 16385
tierstore_resource_budget{resource=\"sources\"} 16384
tierstore_blocking_threads 64
";
    let gauges = Gauges::of(text);
    assert_eq!(
        gauges.bounded[0],
        Bounded {
            value: Some(16_385),
            limit: Some(16_384),
        }
    );
    assert_eq!(gauges.preparing, Some(9));
    assert_eq!(gauges.bounded(PREPARING), None);
    assert_eq!(gauges.bounded(SOURCES), Some(16_385));
    assert_eq!(gauges.bounded("tierstore_no_such_gauge"), None);
    assert_eq!(
        gauges.over(),
        [
            format!("{SOURCES} 16385, over its limit 16384"),
            "tierstore_blocking_threads_limit not shown".to_owned(),
        ]
    );
    let within = Gauges::of(
        "tierstore_provider_preparing 12\n\
         tierstore_resource_held{resource=\"sources\"} 3000\n\
         tierstore_resource_budget{resource=\"sources\"} 16384\n\
         tierstore_blocking_threads 12\n\
         tierstore_blocking_threads_limit 64\n",
    );
    assert_eq!(within.over(), Vec::<String>::new());
}

/// Asserts that the peer reads are each outcome's own series, in whatever order the text has them,
/// that an outcome that is missing or has no number counts 0, and that a text with none of the
/// four has no peer reads.
#[test]
fn the_peer_reads_are_the_series_of_their_outcomes() {
    let text = "\
# TYPE tierstore_peer_reads_total counter
tierstore_peer_reads_total{outcome=\"record\"} 3
tierstore_peer_reads_total{outcome=\"tombstone\"} 1
tierstore_peer_reads_total{outcome=\"none\"} 20
tierstore_peer_reads_total{outcome=\"unreachable\"} 0
";
    assert_eq!(
        peer_reads_of(text),
        Some(PeerReads {
            record: 3,
            tombstone: 1,
            none: 20,
            unreachable: 0,
        })
    );
    let partial = "tierstore_peer_reads_total{outcome=\"none\"} 4\ntierstore_peer_reads_total{outcome=\"record\"} x\n";
    assert_eq!(
        peer_reads_of(partial),
        Some(PeerReads {
            none: 4,
            ..PeerReads::default()
        })
    );
    assert_eq!(peer_reads_of("tierstore_claims{state=\"held\"} 1\n"), None);
    assert_eq!(peer_reads_of(""), None);
}
