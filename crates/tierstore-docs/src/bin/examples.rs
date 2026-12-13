//! `tierstore-docs-examples --sh SH --tierstore TIERSTORE CHECK...`, the test of the example files:
//! forwards to [`tierstore_docs::examples`], with the system's directory for temporary files as
//! the scratch directory of the runs.

fn main() -> std::process::ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    tierstore_docs::examples(&args, &std::env::temp_dir(), &mut std::io::stderr()).into()
}
