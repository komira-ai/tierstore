//! `tierstore-examples-check` as a program: it forwards its command line, the system it runs on,
//! its output and its exit status to `tierstore_examples::installed::main`. The runs of examples
//! are tested in crates/tierstore/tests/examples, which have a `tierstore` to start.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

use std::process::Command;

use tierstore_testkit::dir::TestDir;

const PROGRAM: &str = env!("CARGO_BIN_EXE_tierstore-examples-check");

/// Asserts that a run with no argument is refused with status 2 and the usage.
#[test]
fn a_run_without_its_one_root_is_refused_with_2() {
    let out = Command::new(PROGRAM).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        String::from_utf8(out.stderr).unwrap(),
        "usage: tierstore-examples-check <root>, the root an absolute path\n"
    );
}

/// Asserts that a root with no `tierstore` where this system's release package puts it fails
/// with status 1, naming the path, and writes nothing below the root.
#[test]
fn a_root_without_the_installed_binary_fails_with_1() {
    let root = TestDir::under(env!("CARGO_TARGET_TMPDIR"), "examples-check-empty");
    let out = Command::new(PROGRAM).arg(root.path()).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    let binary = if cfg!(target_os = "macos") {
        "tierstore"
    } else {
        "usr/libexec/tierstore/tierstore"
    };
    assert_eq!(
        String::from_utf8(out.stderr).unwrap(),
        format!(
            "tierstore-examples-check: {}: the release's package did not put tierstore here\n",
            root.path().join(binary).display()
        )
    );
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
}
