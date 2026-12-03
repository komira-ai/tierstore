//! `tierstore-bench`: forwards to the library's bench (`tierstore_blackbox::bench_main`).

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    tierstore_blackbox::bench_main()
}

#[cfg(not(target_os = "linux"))]
fn main() -> std::process::ExitCode {
    use std::io::Write as _;
    let _ = writeln!(
        std::io::stderr(),
        "tierstore-bench: Linux only (the samples are read from /proc)"
    );
    std::process::ExitCode::from(2)
}
