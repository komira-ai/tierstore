//! The `tierstore` node with the `server` feature on (Cargo.toml says why this crate exists): forwards
//! to the entry point of `crates/tierstore`, with its global allocator (`tierstore::server::heap`).

tierstore::global_allocator!();

fn main() -> std::process::ExitCode {
    tierstore::server::cli::main(std::env::args_os().collect())
}
