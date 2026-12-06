//! The `tierstore` binary: its flags and its start are in `tierstore::server::cli`, which also
//! installs the stderr subscriber; its global allocator is `tierstore::server::heap`'s.

tierstore::global_allocator!();

fn main() -> std::process::ExitCode {
    tierstore::server::cli::main(std::env::args_os().collect())
}
