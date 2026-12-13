//! `tierstore-docs-node`, the `tierstore` binary under another name: the node the tests of the
//! cookbook start (`tests/cookbook.rs`), since a test starts only its own package's binaries. The
//! same call as `crates/tierstore-node`'s `main`, whose binary the build's runs start.

fn main() -> std::process::ExitCode {
    tierstore::server::cli::main(std::env::args_os().collect())
}
