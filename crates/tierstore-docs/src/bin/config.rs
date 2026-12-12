//! `tierstore-docs-config FILE DIR`, the runner of the TOML blocks of the pages: forwards to
//! [`tierstore_docs::config_block`].

fn main() -> std::process::ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    tierstore_docs::config_block(&args, &mut std::io::stderr()).into()
}
