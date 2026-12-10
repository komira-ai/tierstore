//! `deb-unzstd`: forwards to the rewrite of a Debian package's `data.tar.zst`
//! (`tierstore_blackbox::deb_unzstd_main`).

use std::process::ExitCode;

fn main() -> ExitCode {
    ExitCode::from(tierstore_blackbox::deb_unzstd_main(
        std::env::args_os(),
        &mut std::io::stderr(),
    ))
}
