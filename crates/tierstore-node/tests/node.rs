//! The `tierstore-node` binary of this crate, from outside: it is the node's entry point.

#![allow(
    clippy::unwrap_used,
    reason = "an integration test: a failed unwrap is the failure it reports"
)]

use std::process::Command;

/// Asserts that the binary answers `--version` with `tierstore` and a version, and exits 0, and
/// that a start without a configuration file is refused with status 2.
#[test]
fn the_binary_is_the_node_entry_point() {
    let ran = Command::new(env!("CARGO_BIN_EXE_tierstore-node"))
        .arg("--version")
        .output()
        .unwrap();
    assert_eq!(ran.status.code(), Some(0));
    let said = String::from_utf8(ran.stdout).unwrap();
    assert!(said.starts_with("tierstore "), "{said}");

    let bare = Command::new(env!("CARGO_BIN_EXE_tierstore-node"))
        .output()
        .unwrap();
    assert_eq!(bare.status.code(), Some(2));
}
