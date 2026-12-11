//! A Unix socket bound at a path of 105 bytes: Linux's `sun_path` holds 108 bytes and binds it;
//! macOS's holds 104 and refuses it. Kept on this branch only long enough to show that beta.yml's
//! `beta-macos-arm64` fails on such a test while every Linux check passes; the next commit
//! reverts it.

#![allow(
    clippy::expect_used,
    reason = "an integration test: a failed expect is the failure it reports"
)]

use std::os::unix::net::UnixListener;
use std::path::PathBuf;

use tierstore_testkit::dir::TestDir;

/// The length of the socket's path, in bytes.
const LEN: usize = 105;

#[test]
fn a_socket_path_of_105_bytes_binds() {
    let dir = TestDir::under(env!("CARGO_TARGET_TMPDIR"), "sun-path");
    let prefix = dir.path().as_os_str().len() + 1;
    assert!(
        prefix < LEN,
        "the directory {} is too long",
        dir.path().display()
    );
    let socket: PathBuf = dir.path().join("s".repeat(LEN - prefix));
    assert_eq!(socket.as_os_str().len(), LEN);
    let listener = UnixListener::bind(&socket).expect("bind a socket at a path of 105 bytes");
    drop(listener);
}
