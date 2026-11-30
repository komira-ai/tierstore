//! The program's flags and its refusals, and its exit status by the check's result.

use std::path::PathBuf;

use tierstore_testkit::dir::TestDir;

use super::*;
use crate::mac::model::Model;

/// The farm's Mac node file.
const FARM: &str = include_str!("../../../tierstore/tests/live_configs/mac-build-node.toml");

fn args(node_file: PathBuf) -> Args {
    Args {
        disposable_host: true,
        pkg: PathBuf::from("/dist/tierstore-0.3.230-macos-arm64.pkg"),
        version: "0.3.230".to_owned(),
        node_file,
        scratch: PathBuf::from("/scratch"),
    }
}

/// The status and the lines of a run of `args` on `mac`.
fn ran(args: &Args, mac: &mut Model) -> (ExitCode, String) {
    let mut out = Vec::new();
    let status = run(args, mac, &mut out);
    (status, String::from_utf8(out).unwrap())
}

fn farm_file(dir: &TestDir) -> PathBuf {
    let path = dir.path().join("mac-build-node.toml");
    std::fs::write(&path, FARM).unwrap();
    path
}

/// Asserts that a release that keeps its mount exits 0 with every step passed, and 0.3.215's
/// behaviour exits 1 with its failure last.
#[test]
fn the_status_is_the_checks() {
    let dir = TestDir::under(std::env::temp_dir(), "mac-check-status");
    let args = args(farm_file(&dir));
    let (status, out) = ran(&args, &mut Model::healthy());
    assert_eq!(status, ExitCode::SUCCESS);
    assert_eq!(out.lines().count(), 9);
    assert!(out.lines().all(|line| line.starts_with("PASS ")), "{out}");
    let (status, out) = ran(&args, &mut Model::release_0_3_215());
    assert_eq!(status, ExitCode::from(1));
    assert!(
        out.lines()
            .last()
            .unwrap()
            .starts_with("FAIL mount taken away: "),
        "{out}"
    );
}

/// Asserts that the check refuses, with exit 2, its exact line and nothing run: a machine not
/// said to be thrown away, a version that is not three numbers, a user who is not root, and a
/// node file that cannot be read.
#[test]
fn the_check_refuses_what_it_must_not_run_on() {
    let dir = TestDir::under(std::env::temp_dir(), "mac-check-refuse");
    let file = farm_file(&dir);
    let refused = |args: &Args, mac: &mut Model| {
        let (status, out) = ran(args, mac);
        assert_eq!(status, ExitCode::from(2));
        assert!(mac.ran_of("/usr/sbin/installer").is_empty());
        out
    };
    let kept = Args {
        disposable_host: false,
        ..args(file.clone())
    };
    assert_eq!(
        refused(&kept, &mut Model::healthy()),
        "refused: the check installs the package, starts the launchd job tierstore and mounts on this machine; give --disposable-host on a machine that is thrown away after it\n"
    );
    for version in ["0.3", "0.3.230.1", "0..230", "v0.3.230", "0.3.2a"] {
        let bad = Args {
            version: version.to_owned(),
            ..args(file.clone())
        };
        assert_eq!(
            refused(&bad, &mut Model::healthy()),
            format!("refused: --version {version:?} is not <major>.<minor>.<patch>\n")
        );
    }
    let mut user = Model::healthy();
    user.root = false;
    assert_eq!(
        refused(&args(file), &mut user),
        "refused: the check runs as root, as hostkeeper runs the hooks\n"
    );
    let none = dir.path().join("none.toml");
    let out = refused(&args(none.clone()), &mut Model::healthy());
    assert!(
        out.starts_with(&format!("refused: {}: ", none.display())),
        "{out}"
    );
}

/// Asserts that a program counts as having succeeded only when it exited 0: not another status, and
/// not a signal.
#[test]
fn a_program_is_ok_only_when_it_exits_0() {
    let ran = |code| Ran {
        code,
        ..Ran::default()
    };
    assert!(ran(Some(0)).ok());
    assert!(!ran(Some(1)).ok());
    assert!(!ran(None).ok());
}
