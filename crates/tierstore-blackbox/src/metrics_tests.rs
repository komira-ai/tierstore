//! The queue gauges of a `/metricz` text, and the bounded gauges beside their limits.

use std::sync::Arc;

use tierstore::server::local_cache::{CacheConfig, LocalCache, SystemDisk};
use tierstore::{MemoryBackend, TestClock};
use tierstore_testkit::dir::TestDir;

use super::*;

/// Asserts that each gauge is read from its own series, summed over its labels, whatever its
/// help and type lines and the metrics around it, with a gauge the text lacks left none.
#[test]
fn each_gauge_is_the_sum_of_its_series() {
    let text = "\
# HELP tierstore_provider_prefetch_queued_bytes Heap bytes.
# TYPE tierstore_provider_prefetch_queued_bytes gauge
tierstore_provider_prefetch_queued_bytes 1048576
tierstore_provider_prefetch_queued_bytes_total 5
tierstore_provider_preparing{class=\"a\"} 3
tierstore_provider_preparing{class=\"b\"} 4
tierstore_cache_bytes 99
";
    assert_eq!(
        Gauges::of(text),
        Gauges {
            queued_bytes: Some(1_048_576),
            preparing: Some(7),
            bounded: [
                Bounded {
                    value: Some(1_048_576),
                    limit: None,
                },
                Bounded {
                    value: Some(7),
                    limit: None,
                },
                Bounded::default(),
                Bounded::default(),
            ],
        }
    );
    assert_eq!(
        Gauges::of("tierstore_provider_preparing 2.0\nbroken\ntierstore_provider_preparing x\n"),
        Gauges {
            queued_bytes: None,
            preparing: Some(2),
            bounded: [
                Bounded::default(),
                Bounded {
                    value: Some(2),
                    limit: None,
                },
                Bounded::default(),
                Bounded::default(),
            ],
        }
    );
    assert_eq!(Gauges::of(""), Gauges::default());
}

/// Asserts that the queues are idle when every gauge is 0, and otherwise that each one that is
/// not, or that the node does not show, is named with its value.
#[test]
fn the_queues_are_idle_when_every_gauge_is_zero() {
    let idle = Gauges {
        queued_bytes: Some(0),
        preparing: Some(0),
        ..Gauges::default()
    };
    assert_eq!(idle.idle(), Ok(()));
    let busy = Gauges {
        queued_bytes: Some(512),
        preparing: None,
        ..Gauges::default()
    };
    assert_eq!(
        busy.idle(),
        Err(format!("{QUEUED_BYTES} 512, {PREPARING} not shown"))
    );
}

/// Asserts that the `/metricz` page of a cache node's cache, as the node renders it, shows every
/// gauge the harness reads, each 0 while nothing is queued, so a fresh node is idle. It catches a
/// harness that waits for a gauge the node no longer shows (it would call such a node busy for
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
    assert_eq!((gauges.queued_bytes, gauges.preparing), (Some(0), Some(0)));
    assert_eq!(gauges.idle(), Ok(()));
}

/// Asserts that each bounded gauge is read beside its `_limit`, and that a gauge over its limit is
/// named with both, one at its limit is not, and a gauge or a limit the node does not show is named
/// as not shown, in the order of [`BOUNDED`].
#[test]
fn a_bounded_gauge_is_judged_by_the_limit_the_node_shows() {
    let text = "\
tierstore_provider_prefetch_queued_bytes 268435456
tierstore_provider_prefetch_queued_bytes_limit 268435456
tierstore_provider_preparing 9
tierstore_provider_preparing_limit 8
tierstore_provider_sources_limit 16384
tierstore_blocking_threads 64
";
    let gauges = Gauges::of(text);
    assert_eq!(
        gauges.bounded[0],
        Bounded {
            value: Some(268_435_456),
            limit: Some(268_435_456),
        }
    );
    assert_eq!(gauges.bounded(PREPARING), Some(9));
    assert_eq!(gauges.bounded(SOURCES), None);
    assert_eq!(gauges.bounded("tierstore_no_such_gauge"), None);
    assert_eq!(
        gauges.over(),
        [
            format!("{PREPARING} 9, over its limit 8"),
            format!("{SOURCES} not shown"),
            format!("{BLOCKING_THREADS}_limit not shown"),
        ]
    );
    let within = Gauges::of(
        "tierstore_provider_prefetch_queued_bytes 0\n\
         tierstore_provider_prefetch_queued_bytes_limit 268435456\n\
         tierstore_provider_preparing 8\n\
         tierstore_provider_preparing_limit 8\n\
         tierstore_provider_sources 3000\n\
         tierstore_provider_sources_limit 16384\n\
         tierstore_blocking_threads 12\n\
         tierstore_blocking_threads_limit 64\n",
    );
    assert_eq!(within.over(), Vec::<String>::new());
}
