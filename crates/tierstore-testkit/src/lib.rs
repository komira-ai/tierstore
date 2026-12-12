//! Helpers for the tests of the workspace's crates: scratch directories, loopback ports, child
//! processes that do not outlive the test, forks run one at a time, an HTTP client, and (on
//! Linux) the open-file limit of a test that holds many descriptors.
//!
//! The modules are `dir`, `files` (Linux), `forks`, `http`, `port` and `reaped`.

pub mod dir;
#[cfg(target_os = "linux")]
pub mod files;
pub mod forks;
pub mod http;
pub mod port;
pub mod reaped;
