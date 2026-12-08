//! `tierstore-examples-check`: forwards to the check of a clean install, every example of
//! `examples/` run against the `tierstore` a release's package put below a root
//! (`tierstore_examples::installed::main`).

use std::process::ExitCode;

fn main() -> ExitCode {
    let (mut out, mut err) = (std::io::stdout(), std::io::stderr());
    ExitCode::from(tierstore_examples::installed::main(
        std::env::args_os(),
        std::env::consts::OS,
        &mut out,
        &mut err,
    ))
}
