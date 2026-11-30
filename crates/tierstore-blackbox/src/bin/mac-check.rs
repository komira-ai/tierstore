//! `tierstore-mac-check`: forwards to the library's check of the release's macOS package on a Mac
//! (`tierstore_blackbox::mac_check_main`).

fn main() -> std::process::ExitCode {
    tierstore_blackbox::mac_check_main()
}
