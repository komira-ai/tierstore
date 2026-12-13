//! `tierstore-docs-cli PAGE EXE`, the check of the command reference written from the help of the
//! program: forwards to [`tierstore_docs::cli::cli_reference`].

fn main() -> std::process::ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    tierstore_docs::cli::cli_reference(&args, &mut std::io::stdout(), &mut std::io::stderr()).into()
}
