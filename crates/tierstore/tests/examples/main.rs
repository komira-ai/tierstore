//! The runner of `examples/` (crates/tierstore-examples) and its examples, run against this
//! crate's `tierstore` binary.
//!
//! - `build_cache`: the compiler-cache example as it is, and over a cache that keeps nothing.
//! - `duckdb_dashboards`: the DuckDB example as it is, and over a cache that keeps nothing.
//! - `lancedb_vector`: the LanceDB example as it is, and over a cache that keeps nothing.
//! - `runner`: the runner over small examples of the tests' own, whose client is the `tierstore`
//!   binary itself (`--version` answers 0, an unknown flag 2): every kind of check, a report that
//!   differs, an expected failure that passes, and each way a run ends with an error.
//! - `parts`: the spec, the placeholders, the metrics page and the report, as functions.
//! - `pages`: every example's page shows its files, and what the page check refuses.
//! - `installed`: the check of a clean install, every example run against the `tierstore` a
//!   package put below a root, and the examples compiled into it.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]
#![allow(
    clippy::disallowed_macros,
    reason = "an integration test says on standard error why it skipped (AGENTS.md T12)"
)]

mod build_cache;
mod duckdb_dashboards;
mod installed;
mod lancedb_vector;
mod pages;
mod parts;
mod runner;

use std::path::{Path, PathBuf};

use tierstore_examples::Error;
use tierstore_examples::report::Report;
use tierstore_examples::run::{Options, run};
use tierstore_testkit::dir::TestDir;

/// This crate's `tierstore` binary.
pub fn tierstore() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_tierstore"))
}

/// The repository's `examples/`.
pub fn examples() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples")
}

/// A scratch directory of the test.
pub fn scratch(name: &str) -> TestDir {
    TestDir::under(env!("CARGO_TARGET_TMPDIR"), name)
}

/// Every log of the run in `work`, each after its name, for the message of a failed run: the
/// steps', tierstore's and any the client writes there.
fn logs(work: &Path) -> String {
    let mut text = String::new();
    let mut paths: Vec<PathBuf> = std::fs::read_dir(work.join("logs"))
        .map(|dir| dir.filter_map(|e| e.ok().map(|e| e.path())).collect())
        .unwrap_or_default();
    paths.sort();
    for path in paths {
        let log = std::fs::read_to_string(&path).unwrap_or_default();
        text.push_str(&format!("--- {}\n{log}", path.display()));
    }
    text
}

/// The example `examples/<name>` run in `work` with `config` in place of its tierstore.toml, or
/// `None` where its client is not installed (CI installs each, pinned in ci.yml), which the test
/// says on stderr.
pub fn run_example(name: &str, work: PathBuf, config: Option<PathBuf>) -> Option<Report> {
    // sccache binds a Unix socket under TMPDIR at its start: a directory under the system's
    // temporary directory keeps that path short enough, as the work directory may not.
    let tmp = TestDir::under(std::env::temp_dir(), "example-tmp");
    let options = Options {
        example: examples().join(name),
        tierstore: tierstore(),
        work,
        tmp: Some(tmp.path().to_path_buf()),
        config,
        path_before: Vec::new(),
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

/// The tierstore.toml of `examples/<name>` with its policies, the end of the file, replaced by
/// one that keeps a prefix no key of the example is under, written into `dir`.
pub fn keeping_nothing(name: &str, dir: &Path) -> PathBuf {
    let text = std::fs::read_to_string(examples().join(name).join("tierstore.toml")).unwrap();
    let at = text.find("[[policy]]").expect("the example has a policy");
    let keeps_nothing = format!(
        "{}[[policy]]\nprefix = \"elsewhere/\"\ncache  = true\n",
        &text[..at]
    );
    let config = dir.join("keeps-nothing.toml");
    std::fs::write(&config, keeps_nothing).unwrap();
    config
}
