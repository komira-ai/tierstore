//! The preparations gauge of a `/metricz` text.

use std::sync::Arc;

use tierstore::server::local_cache::{CacheConfig, LocalCache, SystemDisk};
use tierstore::{MemoryBackend, TestClock};
use tierstore_testkit::dir::TestDir;

use super::*;

/// Asserts that the gauge is read from its own series, summed over its labels, whatever its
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
    assert_eq!(Gauges::of(text), Gauges { preparing: Some(7) });
    assert_eq!(
        Gauges::of("tierstore_provider_preparing 2.0\nbroken\ntierstore_provider_preparing x\n"),
        Gauges { preparing: Some(2) }
    );
    assert_eq!(Gauges::of(""), Gauges::default());
}

/// Asserts that the node is idle when the gauge is 0, and otherwise that the gauge, with its value
/// or that the node does not show it, is named.
#[test]
fn the_node_is_idle_when_the_gauge_is_zero() {
    let idle = Gauges { preparing: Some(0) };
    assert_eq!(idle.idle(), Ok(()));
    let busy = Gauges { preparing: Some(3) };
    assert_eq!(busy.idle(), Err(format!("{PREPARING} 3")));
    let unseen = Gauges { preparing: None };
    assert_eq!(unseen.idle(), Err(format!("{PREPARING} not shown")));
}

/// Asserts that the `/metricz` page of a build node's cache, as the node renders it, shows every
/// gauge the harness reads, each 0 while nothing is under way, so a fresh node is idle. It catches
/// a harness that waits for a gauge the node no longer shows (it would call such a node busy for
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
    assert_eq!(gauges, Gauges { preparing: Some(0) });
    assert_eq!(gauges.idle(), Ok(()));
}
