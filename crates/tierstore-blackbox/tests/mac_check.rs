//! `tierstore-mac-check` as a program: its flags refused, and a machine it is not told it may
//! change refused, before it installs or starts anything.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

use std::process::Command;

const PROGRAM: &str = env!("CARGO_BIN_EXE_tierstore-mac-check");

/// Asserts that a run with no flags is refused with status 2 and clap's words.
#[test]
fn no_flags_are_refused_with_2() {
    let out = Command::new(PROGRAM).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    let said = String::from_utf8(out.stderr).unwrap();
    assert!(said.contains("--pkg"), "{said}");
}

/// Asserts that a run with every flag but `--disposable-host` is refused with status 2 and the
/// line that says why, after the program started its upstream.
#[test]
fn a_machine_not_given_as_disposable_is_refused_with_2() {
    let out = Command::new(PROGRAM)
        .args([
            "--pkg",
            "/nonexistent/tierstore-0.3.230-macos-arm64.pkg",
            "--version",
            "0.3.230",
            "--node-file",
            "/nonexistent/mac-build-node.toml",
            "--scratch",
            "/nonexistent/scratch",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "refused: the check installs the package, starts the launchd job tierstore and mounts on this machine; give --disposable-host on a machine that is thrown away after it\n"
    );
}
