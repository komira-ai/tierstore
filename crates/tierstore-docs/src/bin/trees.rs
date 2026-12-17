//! `tierstore-docs-trees NODE PAGE FILE FOLDERS`, the test of the page of trees: forwards to
//! [`tierstore_docs::trees()`], in the scratch directory the build gives it (`TMPDIR`).

fn main() -> std::process::ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    tierstore_docs::trees(&args, &std::env::temp_dir(), &mut std::io::stderr()).into()
}
