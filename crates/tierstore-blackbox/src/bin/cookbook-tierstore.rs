//! The `tierstore` binary under another name, for the cookbook test: the same call as the
//! `tierstore` crate's `src/main.rs`.

fn main() -> std::process::ExitCode {
    tierstore::server::cli::main(std::env::args_os().collect())
}
