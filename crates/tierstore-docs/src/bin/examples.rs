//! `tierstore-docs-examples FILE...`, the test of the example files: forwards to
//! [`tierstore_docs::examples`].

fn main() -> std::process::ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    tierstore_docs::examples(&args, &mut std::io::stderr()).into()
}
