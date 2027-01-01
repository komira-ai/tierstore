//! `release mac-check-args` end to end: the verb is run as a process, and its exit status, output
//! file and words are read. This holds its dispatch from `release`, the flags clap checks, that a
//! refused flag ends 2 naming the flag and writes nothing, and that the good input prints and
//! appends the one `args=` line. The line itself is tested beside the verb.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

use std::path::Path;
use std::process::{Command, Output};

use sha2::{Digest, Sha256};
use tierstore_testkit::dir::TestDir;

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

fn run(dist: &Path, loopback: &str) -> Output {
    run_check(dist, "mac", loopback)
}

fn run_check(dist: &Path, check: &str, loopback: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_xtask"))
        .args(["release", "mac-check-args", "--check", check, "--dist"])
        .arg(dist)
        .args(["--repository", "example/tierstore", "--tag", "v0.4.0"])
        .args(["--commit", COMMIT])
        .args(["--macos-properties", "arch=arm64"])
        .args(["--loopback-properties", loopback])
        .args(["--mount-properties", "mount=true"])
        .arg("--output")
        .arg(dist.join("output.txt"))
        .output()
        .expect("run xtask")
}

fn dist(name: &str) -> TestDir {
    let dir = TestDir::under(env!("CARGO_TARGET_TMPDIR"), name);
    let mut sums = String::new();
    for file in [
        format!("tierstore-{COMMIT}-macos-arm64.tar.gz"),
        format!("tierstore-mac-check-{COMMIT}-macos-arm64.tar.gz"),
        "tierstore_0.4.0_amd64.deb".to_owned(),
    ] {
        let bytes = format!("bytes of {file}");
        std::fs::write(dir.path().join(&file), &bytes).expect("file");
        sums.push_str(&format!(
            "{}  {file}\n",
            hex::encode(Sha256::digest(&bytes))
        ));
    }
    std::fs::write(dir.path().join("SHA256SUMS"), sums).expect("sums");
    dir
}

#[test]
fn the_good_input_prints_the_args_line_and_appends_it_to_the_output() {
    // Asserts exit 0, the line printed once and written to the output file, naming the target
    // and the loopback property set it was given.
    let dir = dist("cli-mac-check-args-good");
    let out = run(dir.path(), "loopback=true");
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        said.starts_with("args=test //crates/tierstore-blackbox:released_macos_arm64 -c "),
        "{said}"
    );
    assert!(
        said.ends_with(
            " -c buildrules_re.macos_loopback_properties=loopback=true -c buildrules_re.macos_mount_properties=mount=true\n"
        ),
        "{said}"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("output.txt")).expect("output"),
        said
    );
}

#[test]
fn an_empty_property_set_ends_2_naming_the_flag_and_writes_nothing() {
    // Asserts exit status 2 with the message naming the flag, and no output file: an unset
    // repository variable fails the job instead of letting Buck2 skip the test.
    let dir = dist("cli-mac-check-args-empty");
    let out = run(dir.path(), "");
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "xtask: --loopback-properties is empty\n"
    );
    assert!(!dir.path().join("output.txt").exists());
}

#[test]
fn a_missing_flag_is_a_usage_error() {
    // Asserts that a run without the flags the verb needs is refused by clap with exit status
    // 2, naming a flag it lacks.
    let dir = dist("cli-mac-check-args-usage");
    let out = Command::new(env!("CARGO_BIN_EXE_xtask"))
        .args(["release", "mac-check-args", "--dist"])
        .arg(dir.path())
        .output()
        .expect("run xtask");
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("--repository"),
        "{out:?}"
    );
}

#[test]
fn the_examples_check_names_its_two_targets_and_another_check_is_a_usage_error() {
    // Asserts that `--check examples` exits 0 naming the two targets of the examples and ending
    // with the loopback property set (no mount properties), and that a check the verb does not
    // know is refused by clap with exit status 2, naming the value.
    let dir = dist("cli-mac-check-args-examples");
    let out = run_check(dir.path(), "examples", "loopback=true");
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        said.starts_with(
            "args=test //crates/tierstore-blackbox:examples_linux_x86_64 //crates/tierstore-blackbox:examples_macos_arm64 -c blackbox.tierstore_deb_url="
        ),
        "{said}"
    );
    assert!(
        said.ends_with(" -c buildrules_re.macos_loopback_properties=loopback=true\n"),
        "{said}"
    );
    let out = run_check(dir.path(), "windows", "loopback=true");
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("'windows'"),
        "{out:?}"
    );
}

#[test]
fn the_linux_check_prints_its_target_the_debian_package_and_each_waiting_target() {
    // Asserts that `--check linux` exits 0, prints the `args=` line of the suite (its one run
    // target and the release's .deb as the candidate `tierstore`, no property) and then one
    // `waiting:` line for each target the farm cannot run yet, and appends the `args=` line alone
    // to the output file.
    let dir = dist("cli-mac-check-args-linux");
    let out = run_check(dir.path(), "linux", "");
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    let lines: Vec<&str> = said.lines().collect();
    assert_eq!(
        lines.len(),
        1 + xtask::release::mac_check_args::LINUX_WAITING.len(),
        "{said}"
    );
    assert!(
        lines[0].starts_with(
            "args=test //crates/tierstore-blackbox:released -c blackbox.tierstore_url=https://github.com/example/tierstore/releases/download/v0.4.0/tierstore_0.4.0_amd64.deb -c blackbox.tierstore_sha256="
        ),
        "{said}"
    );
    assert!(!lines[0].contains("buildrules_re."), "{said}");
    let fuse = "is not run: the farm passes no /dev/fuse to a job yet";
    assert_eq!(
        lines[1..],
        [
            format!("waiting: //crates/tierstore-blackbox:contract {fuse}"),
            format!("waiting: //crates/tierstore-blackbox:fuse_during_update_released {fuse}"),
            format!("waiting: //crates/tierstore-blackbox:mojo_mounts {fuse}"),
            format!("waiting: //crates/tierstore-blackbox:mojo_switch {fuse}"),
            format!("waiting: //crates/tierstore-blackbox:switch {fuse}"),
        ]
    );
    let written = std::fs::read_to_string(dir.path().join("output.txt")).expect("output");
    assert_eq!(written, format!("{}\n", lines[0]));
}
