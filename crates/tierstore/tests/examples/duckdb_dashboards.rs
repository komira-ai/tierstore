//! The DuckDB example (examples/duckdb-dashboards): DuckDB 2.0.1 and its httpfs extension over
//! tierstore. CI installs both (their version and SHA-256 pinned in ci.yml); where `duckdb` is
//! not on `PATH` each test says so on stderr and ends.

use crate::{keeping_nothing, run_example, scratch};

/// Asserts the example's report is its expected.txt, line for line: both passes give the local
/// run's results, tierstore answers all 171 reads of each from the cache with no miss and no GET,
/// HEAD or byte to the cold tier while the six listings of a pass still go there, the store lists
/// the eight files, and the rewrite of the last day replaces its object, with no write refused,
/// so that the third pass gives the refreshed local run's results through tierstore.
#[test]
fn the_duckdb_example_gives_its_expected_output() {
    let dir = scratch("example-duckdb-dashboards");
    let Some(report) = run_example("duckdb-dashboards", dir.path().join("work"), None) else {
        return;
    };
    assert_eq!(report.actual, report.expected, "{}", report.describe());
    assert_eq!(report.now_passing, Vec::<String>::new());
}

/// Asserts that the example's checks catch a cache that never hits: over the same tierstore.toml
/// with a policy that keeps another prefix, DuckDB still gets the local run's results (from the
/// cold tier, so the lines of the results are the same) and the run fails at tierstore's lines of
/// the two passes alone, among them the hits of both and the GETs and bytes the second read from
/// the cold tier.
#[test]
fn the_duckdb_example_over_a_cache_that_keeps_nothing_differs_at_tierstores_lines() {
    let dir = scratch("example-duckdb-dashboards-keeps-nothing");
    let config = keeping_nothing("duckdb-dashboards", dir.path());
    let work = dir.path().join("work");
    let Some(report) = run_example("duckdb-dashboards", work, Some(config)) else {
        return;
    };
    assert!(!report.passed());
    let differing = report.differing();
    for line in [
        "pass1.tierstore.hits",
        "pass1.tierstore.upstream_gets",
        "pass2.tierstore.hits",
        "pass2.tierstore.upstream_gets",
        "pass2.tierstore.upstream_bytes",
    ] {
        assert!(
            differing.iter().any(|d| d == line),
            "{line} does not differ: {differing:?}"
        );
    }
    // Which other counters of the cold tier move (its HEADs, say) is tierstore's own business;
    // nothing outside tierstore's lines of the two passes may.
    let outside: Vec<&String> = differing
        .iter()
        .filter(|d| !d.starts_with("pass1.tierstore.") && !d.starts_with("pass2.tierstore."))
        .collect();
    assert_eq!(outside, Vec::<&String>::new(), "{}", report.describe());
}
