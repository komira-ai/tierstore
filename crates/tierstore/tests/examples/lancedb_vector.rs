//! The LanceDB example (examples/lancedb-vector): LanceDB 0.41.0, from Node, on tierstore. CI
//! installs it (Node and npm pinned by version and SHA-256 in ci.yml, every package by the
//! integrity hash in the example's package-lock.json) beside a Node it calls `lancedb-node`; where
//! that is not on `PATH` each test says so on stderr and ends.

use std::path::PathBuf;

use tierstore_examples::Error;
use tierstore_examples::report::Report;
use tierstore_examples::run::{Options, run};

use crate::{examples, logs, scratch, tierstore};

/// The example run with `config` in place of its tierstore.toml, or `None` where LanceDB is not
/// installed.
fn run_example(work: PathBuf, config: Option<PathBuf>) -> Option<Report> {
    let options = Options {
        example: examples().join("lancedb-vector"),
        tierstore: tierstore(),
        work,
        tmp: None,
        config,
    };
    match run(&options) {
        Ok(report) => Some(report),
        Err(Error::ClientMissing { program, source }) => {
            eprintln!("skipped: the client {program} is not installed ({source})");
            None
        }
        Err(other) => panic!("{other}\n{}", logs(&options.work)),
    }
}

/// Asserts the example's report is its expected.txt, line for line: LanceDB's answers are the
/// brute-force ones; the stale writer's commit record is refused with 412 and the first writer's
/// is kept, and LanceDB commits the stale writer's rows as the next version; and each of the two
/// query runs, LanceDB's caches off, is 513 hits of tierstore's cache with no GET, HEAD or byte
/// to the cold tier.
#[test]
fn the_lancedb_vector_example_gives_its_expected_output() {
    let dir = scratch("example-lancedb-vector");
    let Some(report) = run_example(dir.path().join("work"), None) else {
        return;
    };
    assert_eq!(report.actual, report.expected, "{}", report.describe());
    assert_eq!(report.now_passing, Vec::<String>::new());
}

/// Asserts that the example's checks catch a cache that never hits: over the same tierstore.toml
/// with every policy of the table keeping nothing, LanceDB still gets every answer right and its
/// commits are judged the same (so its own lines are the same), and the run fails at tierstore's
/// lines of the two query runs alone: their hits, and the GETs and bytes they read from the cold
/// tier.
#[test]
fn the_lancedb_vector_example_over_a_cache_that_keeps_nothing_differs_at_tierstores_lines() {
    let dir = scratch("example-lancedb-vector-keeps-nothing");
    let text = std::fs::read_to_string(examples().join("lancedb-vector/tierstore.toml")).unwrap();
    assert!(text.contains("cache  = true"), "the example keeps a prefix");
    let keeps_nothing = format!(
        "{}\n[[policy]]\nprefix = \"elsewhere/\"\ncache  = true\n",
        text.replace("cache  = true", "cache  = false")
    );
    let config = dir.path().join("keeps-nothing.toml");
    std::fs::write(&config, keeps_nothing).unwrap();
    let Some(report) = run_example(dir.path().join("work"), Some(config)) else {
        return;
    };
    assert!(!report.passed());
    let differing = report.differing();
    for run in ["query1", "query2"] {
        for line in ["hits", "upstream_gets", "upstream_bytes"] {
            let line = format!("{run}.tierstore.{line}");
            assert!(
                differing.contains(&line),
                "{line} does not differ: {differing:?}"
            );
        }
    }
    let outside: Vec<&String> = differing
        .iter()
        .filter(|d| !d.starts_with("query1.tierstore.") && !d.starts_with("query2.tierstore."))
        .collect();
    assert_eq!(outside, Vec::<&String>::new(), "{}", report.describe());
}
