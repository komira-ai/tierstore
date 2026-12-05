//! `tierstore-mac-check` as a program: its argument refused before it starts anything, and a root
//! with no release's binary failing the start with the line that says why.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

use std::process::Command;

use tierstore_testkit::dir::TestDir;

const PROGRAM: &str = env!("CARGO_BIN_EXE_tierstore-mac-check");

/// Asserts that a run with no argument, or with two, is refused with status 2 and clap's words.
#[test]
fn a_run_without_its_one_root_is_refused_with_2() {
    let out = Command::new(PROGRAM).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    let said = String::from_utf8(out.stderr).unwrap();
    assert!(said.contains("<ROOT>"), "{said}");
    let out = Command::new(PROGRAM).args(["/a", "/b"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
}

/// Asserts that a root that is not absolute is refused with status 2 and the line that says why,
/// after the program started its upstream.
#[test]
fn a_root_that_is_not_absolute_is_refused_with_2() {
    let out = Command::new(PROGRAM).arg("blackbox-root").output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "refused: the root blackbox-root is not an absolute path\n"
    );
}

/// Asserts that a root without the release's binary fails the start with status 1, naming the
/// program that could not be started, after the upstream passed and the node's files were
/// written below the root; and that the log of a node that never ran says it has nothing. (Run
/// as an account that is not root, as every test runner and farm job is.)
#[test]
fn a_root_without_the_release_fails_its_start() {
    let dir = TestDir::under(std::env::temp_dir(), "mac-check-program");
    let root = dir.path();
    let out = Command::new(PROGRAM).arg(root).output().unwrap();
    let said = String::from_utf8(out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(1), "{said}");
    let lines: Vec<&str> = said.lines().collect();
    assert_eq!(lines.len(), 3, "{said}");
    assert!(lines[0].starts_with("PASS upstream: 127.0.0.1:"), "{said}");
    assert!(
        lines[1].starts_with(&format!(
            "FAIL start: {}/tierstore could not be started: ",
            root.display()
        )),
        "{said}"
    );
    assert_eq!(
        lines[2],
        format!("LOG {}/n/log/tierstore.err: nothing", root.display())
    );
    assert!(root.join("n/etc/tierstore.toml").is_file());
    assert!(root.join("n/mnt").is_dir());
}

/// Asserts that `update` as the first argument is the update check: it takes the one root as the
/// check does, refuses none with status 2 and clap's words, refuses a root that is not absolute with
/// status 2 and its line, and refuses a root with none of its inputs below it (or an account that
/// is not root) with status 2 and one line that says it is refused.
#[test]
fn the_update_mode_refuses_what_it_must_not_run_on() {
    let out = Command::new(PROGRAM).arg("update").output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    let said = String::from_utf8(out.stderr).unwrap();
    assert!(said.contains("<ROOT>"), "{said}");

    let out = Command::new(PROGRAM)
        .args(["update", "blackbox-root"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "refused: the root blackbox-root is not an absolute path\n"
    );

    let dir = TestDir::under(std::env::temp_dir(), "mac-update-program");
    let out = Command::new(PROGRAM)
        .arg("update")
        .arg(dir.path())
        .output()
        .unwrap();
    let said = String::from_utf8(out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(2), "{said}");
    assert_eq!(said.lines().count(), 1, "{said}");
    assert!(said.starts_with("refused: "), "{said}");
}
