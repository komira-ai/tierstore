//! The preparations gauge of a `/metricz` text, and the bounded gauges beside their limits.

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
# HELP tierstore_provider_preparing_total Preparations.
# TYPE tierstore_provider_preparing_total counter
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
            preparing: Some(2),
            bounded: [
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
fn the_node_is_idle_when_the_gauge_is_zero() {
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
    let unseen = Gauges::default();
    assert_eq!(unseen.idle(), Err(format!("{PREPARING} not shown")));
}

/// Asserts that the `/metricz` page of a cache node's cache, as the node renders it, shows every
/// gauge the harness reads, each 0 while nothing is under way, so a fresh node is idle. It catches a
/// harness that waits for a gauge the node no longer shows (it would call such a node busy for
/// ever, with `<name> not shown`), and a node that stops showing one the harness reads.
#[tokio::test]
async fn a_fresh_node_s_own_page_shows_every_gauge_and_is_idle() {
    let dir = TestDir::under(std::env::temp_dir(), "blackbox-metricz");
    let config = CacheConfig::new(dir.path().join("cache"), 1 << 20, Vec::new());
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
/// as not shown, in the order of [`BOUNDED`].
#[test]
fn a_bounded_gauge_is_judged_by_the_limit_the_node_shows() {
    let text = "\
tierstore_provider_preparing 9
tierstore_provider_preparing_limit 8
tierstore_provider_sources_limit 16384
tierstore_blocking_threads 64
";
    let gauges = Gauges::of(text);
    assert_eq!(
        gauges.bounded[0],
        Bounded {
            value: Some(9),
            limit: Some(8),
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
        "tierstore_provider_preparing 8\n\
         tierstore_provider_preparing_limit 8\n\
         tierstore_provider_sources 3000\n\
         tierstore_provider_sources_limit 16384\n\
         tierstore_blocking_threads 12\n\
         tierstore_blocking_threads_limit 64\n",
    );
    assert_eq!(within.over(), Vec::<String>::new());
}
