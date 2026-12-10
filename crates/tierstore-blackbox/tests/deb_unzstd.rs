//! `deb-unzstd` as a program: it forwards its command line, its errors and its exit status to
//! `tierstore_blackbox::deb_unzstd_main`, whose rewrite is tested in src/deb_tests.rs.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

use std::process::Command;

use tierstore_testkit::dir::TestDir;

const PROGRAM: &str = env!("CARGO_BIN_EXE_deb-unzstd");

/// Asserts that a run without its two paths is refused with status 2 and the usage.
#[test]
fn a_run_without_its_two_paths_is_refused_with_2() {
    let out = Command::new(PROGRAM).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        String::from_utf8(out.stderr).unwrap(),
        "usage: deb-unzstd <in.deb> <out.deb>\n"
    );
}

/// Asserts that a file that is not a package fails with status 1, naming it, and that the output
/// file it made holds nothing.
#[test]
fn a_file_that_is_not_a_package_fails_with_1() {
    let dir = TestDir::under(env!("CARGO_TARGET_TMPDIR"), "deb-unzstd-not-ar");
    let input = dir.path().join("in.deb");
    std::fs::write(&input, b"not an archive").unwrap();
    let output = dir.path().join("out.deb");
    let out = Command::new(PROGRAM)
        .arg(&input)
        .arg(&output)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        String::from_utf8(out.stderr).unwrap(),
        format!(
            "deb-unzstd: {}: it is not an ar archive (a .deb starts with `!<arch>`)\n",
            input.display()
        )
    );
    assert_eq!(std::fs::metadata(&output).unwrap().len(), 0);
}
