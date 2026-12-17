//! The compiler-cache example (examples/build-cache): sccache 0.19.0 with its S3 backend on
//! tierstore. CI installs sccache (its version and SHA-256 pinned in ci.yml); where it is not on
//! `PATH` each test says so on stderr and ends.

use crate::{keeping_nothing, run_example, scratch};

/// Asserts the example's report is its expected.txt, line for line: the second build is all
/// sccache hits and tierstore answers its 31 reads from the cache with no request and no byte to
/// the cold tier, the objects are those of the first build, the store lists them, and the third
/// build's rewrite of `.sccache_check` replaces the object, with no put refused.
#[test]
fn the_build_cache_example_gives_its_expected_output() {
    let dir = scratch("example-build-cache");
    let Some(report) = run_example("build-cache", dir.path().join("work"), None) else {
        return;
    };
    assert_eq!(report.actual, report.expected, "{}", report.describe());
    assert_eq!(report.now_passing, Vec::<String>::new());
}

/// Asserts that the example's checks catch a cache that never hits: over the same tierstore.toml
/// with a policy that keeps another prefix, sccache still gets every object (from the cold tier,
/// so its own lines are the same) and the run fails at tierstore's lines of the second build
/// alone, among them its hits and the GETs and bytes it read from the cold tier.
#[test]
fn the_build_cache_example_over_a_cache_that_keeps_nothing_differs_at_tierstores_lines() {
    let dir = scratch("example-build-cache-keeps-nothing");
    let config = keeping_nothing("build-cache", dir.path());
    let Some(report) = run_example("build-cache", dir.path().join("work"), Some(config)) else {
        return;
    };
    assert!(!report.passed());
    let differing = report.differing();
    for line in [
        "build2.tierstore.hits",
        "build2.tierstore.upstream_gets",
        "build2.tierstore.upstream_bytes",
    ] {
        assert!(
            differing.iter().any(|d| d == line),
            "{line} does not differ: {differing:?}"
        );
    }
    // Which other counters of the cold tier move (its HEADs, say) is tierstore's own business;
    // nothing outside tierstore's lines of the second build may.
    let outside: Vec<&String> = differing
        .iter()
        .filter(|d| !d.starts_with("build2.tierstore."))
        .collect();
    assert_eq!(outside, Vec::<&String>::new(), "{}", report.describe());
}
