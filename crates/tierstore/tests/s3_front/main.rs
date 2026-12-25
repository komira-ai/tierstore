//! The S3 front of the tiering proxy and its binary: an S3 client against the server over
//! loopback, requests signed by hand, the drain, and the `tierstore` process.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]
#![allow(
    clippy::disallowed_macros,
    reason = "an integration test says on standard error why it skipped (AGENTS.md T12)"
)]

mod binary;
mod cache_node;
mod chunked;
mod client;
mod cold_node;
mod combined_node;
mod config_file;
mod conformance;
mod copy;
mod dir_hot_lock;
mod drain;
mod files;
mod handed;
mod handoff;
mod handoff_keys;
mod handoff_process;
mod idle;
mod if_match;
mod keys;
mod listeners;
mod marks_if_match;
mod marks_put;
#[cfg(target_os = "linux")]
mod notify;
mod object_store_client;
mod process_metrics;
mod raw;
mod roles;
mod run;
mod sdk;
mod signer;
mod stalled;
mod start_check;
mod start_turn;
mod support;
mod unit_precheck;
mod upstream_full;
