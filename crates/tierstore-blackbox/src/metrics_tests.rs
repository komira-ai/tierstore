//! The queue gauges of a `/metricz` text.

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
        }
    );
    assert_eq!(
        Gauges::of("tierstore_provider_preparing 2.0\nbroken\ntierstore_provider_preparing x\n"),
        Gauges {
            queued_bytes: None,
            preparing: Some(2),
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
    };
    assert_eq!(idle.idle(), Ok(()));
    let busy = Gauges {
        queued_bytes: Some(512),
        preparing: None,
    };
    assert_eq!(
        busy.idle(),
        Err(format!("{QUEUED_BYTES} 512, {PREPARING} not shown"))
    );
}

/// Asserts that the `/metricz` page of a build node's cache, as the node renders it, shows every
/// gauge the harness reads, each 0 while nothing is queued, so a fresh node is idle. It catches a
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
    assert_eq!(
        gauges,
        Gauges {
            queued_bytes: Some(0),
            preparing: Some(0),
        }
    );
    assert_eq!(gauges.idle(), Ok(()));
}
