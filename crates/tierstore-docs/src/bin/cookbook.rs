//! `tierstore-docs-cookbook NODE PAGE DIR`, the test of one example of the cookbook: forwards to
//! [`tierstore_docs::cookbook()`], in the scratch directory the build gives it (`TMPDIR`).

fn main() -> std::process::ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    tierstore_docs::cookbook(&args, &std::env::temp_dir(), &mut std::io::stderr()).into()
}
