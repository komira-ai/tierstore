//! The `tierstore-blackbox` program, from outside: its flags and exit statuses, and its report of
//! a case whose node does not start (this crate's `fake-s3` given as the node, which refuses
//! `--config`).

#![cfg(target_os = "linux")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

mod support;

use std::path::Path;
use std::process::{Command, Output, Stdio};

use tierstore_testkit::dir::TestDir;
use tierstore_testkit::forks::one_at_a_time;

/// What `Command::output` returns, with the fork and exec of the child run one at a time with
/// those of the other tests of this binary (the three tests are threads of one process). A child
/// forked while another test has a file it just copied open for writing holds that descriptor
/// until it execs, and the exec of the copy then fails with `ETXTBSY`. The child is waited for
/// outside the lock.
fn run(command: &mut Command) -> Output {
    let child = one_at_a_time(|| {
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    });
    child.wait_with_output().unwrap()
}

fn driver(scratch: &Path, flags: &[&str]) -> Output {
    let mut command = Command::new(support::DRIVER);
    command
        .arg("--tierstore")
        .arg(support::FAKE_S3)
        .arg("--fake-s3")
        .arg(support::FAKE_S3)
        .arg("--scratch")
        .arg(scratch)
        // The cases run where the test runs: a host that cannot make a namespace runs them too.
        .arg("--in-namespace")
        .args(flags);
    run(&mut command)
}

/// Asserts that a case whose node ends before its start line is reported FAIL with the reason,
/// that the driver exits 1, and that the case's directory has the logs of both programs; that a
/// case whose directory is there already is not run over it; that the cases whose nodes set
/// `trees.max_placements` (T2, T3) and `disk-full`, which reads the size of its small disk, fail
/// the same way; and that a small disk that is not there fails `disk-full`.
#[test]
fn a_case_whose_node_does_not_start_fails_with_the_reason() {
    let temp = std::env::temp_dir();
    let (dir, _) = TestDir::for_socket(
        &[temp.as_path(), Path::new(support::SCRATCH)],
        "driver",
        "upstream-errors/provider.sock",
    );
    let ran = driver(dir.path(), &["--case", "t1-cycles"]);
    assert_eq!(ran.status.code(), Some(1));
    let report = String::from_utf8(ran.stdout).unwrap();
    assert_eq!(
        report,
        "FAIL t1-cycles: the rig did not start: tierstore ended before it printed its start line (exit status: 2); see tierstore.err: error: unexpected argument '--config' found (saw: )\n"
    );
    let logs = dir.path().join("t1-cycles/logs");
    let refused = std::fs::read_to_string(logs.join("tierstore.err")).unwrap();
    assert!(refused.contains("--config"), "{refused}");
    assert!(logs.join("fake-s3.out").is_file());

    let again = driver(dir.path(), &["--case", "t1-cycles"]);
    let report = String::from_utf8(again.stdout).unwrap();
    assert!(
        report.starts_with(&format!(
            "FAIL t1-cycles: the rig did not start: {}: ",
            dir.path().join("t1-cycles").display()
        )),
        "{report}"
    );

    let small = dir.path().join("small");
    std::fs::create_dir(&small).unwrap();
    let full = driver(
        dir.path(),
        &[
            "--case",
            "disk-full",
            "--case",
            "node-file",
            "--case",
            "release-burst",
            "--case",
            "t2-placements",
            "--case",
            "t3-stall",
            "--small-disk",
            small.to_str().unwrap(),
        ],
    );
    let report = String::from_utf8(full.stdout).unwrap();
    let lines: Vec<&str> = report.lines().collect();
    assert_eq!(lines.len(), 5, "{report}");
    let order = [
        "node-file",
        "t2-placements",
        "release-burst",
        "t3-stall",
        "disk-full",
    ];
    for (line, case) in lines.iter().zip(order) {
        assert!(
            line.starts_with(&format!(
                "FAIL {case}: the rig did not start: tierstore ended"
            )),
            "{report}"
        );
    }

    let gone = dir.path().join("gone");
    let no_size = driver(
        dir.path(),
        &[
            "--case",
            "disk-full",
            "--small-disk",
            gone.to_str().unwrap(),
        ],
    );
    let report = String::from_utf8(no_size.stdout).unwrap();
    assert!(
        report.starts_with("FAIL disk-full: the rig did not start: "),
        "{report}"
    );
}

/// Asserts the exit statuses of flags the driver refuses: 2 for a missing path and for
/// `disk-full` without a small disk (naming the flag), and 0 for `--help`.
#[test]
fn flags_the_driver_refuses_exit_2() {
    let missing = run(&mut Command::new(support::DRIVER));
    assert_eq!(missing.status.code(), Some(2));
    let dir = TestDir::under(std::env::temp_dir(), "driver-flags");
    let no_size = driver(dir.path(), &[]);
    assert_eq!(no_size.status.code(), Some(2));
    assert_eq!(
        String::from_utf8(no_size.stderr).unwrap(),
        "tierstore-blackbox: the case disk-full needs --small-disk, a file system of its own that it fills; give one, or name the other cases with --case\n"
    );
    let help = run(Command::new(support::DRIVER).arg("--help"));
    assert_eq!(help.status.code(), Some(0));
    assert!(
        String::from_utf8(help.stdout)
            .unwrap()
            .contains("--small-disk")
    );
}

/// Asserts the driver as the stand-in job (`--stand-in-job` first, then the job's five
/// arguments): it does the job and prints what it saw, exiting 0, whatever the case flags; and
/// arguments it cannot read exit 2, naming what is wrong.
#[test]
fn the_driver_runs_as_the_stand_in_job_when_its_flag_comes_first() {
    let dir = TestDir::under(std::env::temp_dir(), "driver-job");
    std::fs::create_dir_all(dir.path().join("tree")).unwrap();
    std::fs::write(dir.path().join("tree/f"), b"bytes").unwrap();
    std::fs::create_dir(dir.path().join("put")).unwrap();
    let sha256 = tierstore::TreeDigest::of(b"bytes").to_string();
    let job = run(Command::new(support::DRIVER)
        .arg("--stand-in-job")
        .arg(dir.path().join("tree"))
        .arg("f")
        .arg(&sha256)
        .arg(dir.path().join("put"))
        .arg("out"));
    assert_eq!(job.status.code(), Some(0));
    let said = String::from_utf8(job.stdout).unwrap();
    let lines: Vec<&str> = said.lines().collect();
    assert_eq!(lines.len(), 5, "{said}");
    assert_eq!(lines[2], "read ok");
    assert_eq!(lines[4], "commit ok");
    assert!(dir.path().join("put/out").is_file());

    let refused = run(Command::new(support::DRIVER).args(["--stand-in-job", "a"]));
    assert_eq!(refused.status.code(), Some(2));
    assert_eq!(
        String::from_utf8(refused.stderr).unwrap(),
        "tierstore-blackbox: --stand-in-job takes a tree, a file, its sha256, a put directory and a name; got 1 arguments\n"
    );
}

/// Asserts that a binary named by a flag that is not there is refused before any case runs: the
/// driver exits 2, names the flag and the path on standard error, reports no case and makes no
/// case's directory; and that `--tierstore-from` without `--tierstore-to` exits 2 naming the
/// missing flag. Catches a driver that starts a case on a binary that is not there.
#[test]
fn a_missing_binary_is_refused_by_name_and_no_case_runs() {
    let dir = TestDir::under(std::env::temp_dir(), "driver-missing-binary");
    let gone = dir.path().join("gone");
    let gone = gone.to_str().unwrap();
    let refused = driver(
        dir.path(),
        &[
            "--case",
            "switch",
            "--tierstore-from",
            support::FAKE_S3,
            "--tierstore-to",
            gone,
        ],
    );
    assert_eq!(refused.status.code(), Some(2));
    assert_eq!(String::from_utf8(refused.stdout).unwrap(), "");
    assert_eq!(
        String::from_utf8(refused.stderr).unwrap(),
        format!(
            "tierstore-blackbox: --tierstore-to {gone}: No such file or directory (os error 2)\n"
        )
    );
    assert!(!dir.path().join("switch").exists());

    let half = driver(dir.path(), &["--case", "switch", "--tierstore-from", gone]);
    assert_eq!(half.status.code(), Some(2));
    let said = String::from_utf8(half.stderr).unwrap();
    assert!(said.contains("--tierstore-to"), "{said}");
}

/// Asserts that with `--tierstore-from` and `--tierstore-to` the case `switch` starts its first
/// unit, `tierstore-a`, with `--tierstore-from`, and the other cases keep `--tierstore`: here
/// `--tierstore` is `fake-s3`, which refuses `--config`, so `t1-cycles` fails with that reason,
/// and `--tierstore-from` is a file that cannot be executed, which `tierstore-a` cannot start.
/// Catches a driver that runs the switch on `--tierstore` when the pair is given, or runs the
/// other cases on the pair.
#[test]
fn the_switch_starts_its_first_unit_with_the_from_binary() {
    let temp = std::env::temp_dir();
    let (dir, _) = TestDir::for_socket(
        &[temp.as_path(), Path::new(support::SCRATCH)],
        "driver-pair",
        "switch/notify-a.sock",
    );
    let plain = dir.path().join("plain");
    std::fs::write(&plain, b"not a program").unwrap();
    let ran = driver(
        dir.path(),
        &[
            "--case",
            "switch",
            "--case",
            "t1-cycles",
            "--tierstore-from",
            plain.to_str().unwrap(),
            "--tierstore-to",
            support::FAKE_S3,
        ],
    );
    assert_eq!(ran.status.code(), Some(1));
    let report = String::from_utf8(ran.stdout).unwrap();
    let lines: Vec<&str> = report.lines().collect();
    assert_eq!(lines.len(), 2, "{report}");
    assert_eq!(
        lines[0],
        "FAIL t1-cycles: the rig did not start: tierstore ended before it printed its start line (exit status: 2); see tierstore.err: error: unexpected argument '--config' found (saw: )"
    );
    assert!(
        lines[1]
            .starts_with("FAIL switch: the rig did not start: tierstore-a could not be started: "),
        "{report}"
    );
}

/// The driver and `fake-s3` copied into `<dir>/<bin>`, beside each other as a `blackbox_test`'s
/// driver has them (only the driver when `fake` is false): the driver's path. Each call is given
/// a `bin` no earlier call used: a file that has been run may still be the executable image of a
/// process that is not gone, and opening it for writing fails with `ETXTBSY`. The copies are made
/// while no other test forks, so that no child holds their write descriptors when they are run.
fn bundled(dir: &Path, bin: &str, fake: bool) -> std::path::PathBuf {
    let bin = dir.join(bin);
    one_at_a_time(|| {
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::copy(support::DRIVER, bin.join("tierstore-blackbox")).unwrap();
        if fake {
            std::fs::copy(support::FAKE_S3, bin.join("fake-s3")).unwrap();
        }
    });
    bin.join("tierstore-blackbox")
}

/// Asserts that a driver given only a root runs the case with no mount, `start-without-fs`, with
/// the package's binary under the root (here `fake-s3`, which refuses `--config`, so the case
/// fails with that reason and the driver exits 1), the `fake-s3` beside the driver as the
/// upstream (its log is in the case's directory under the root's scratch directory); that a
/// driver with no `fake-s3` beside it fails the case naming that; and that a root where the
/// scratch directory cannot be made exits 1, naming it. Each driver is a copy at a path of its
/// own, and the copies and the forks of the three tests of this binary run one at a time, so no
/// copy is written while it or a child of another test holds it open.
#[test]
fn a_root_runs_the_case_with_no_mount_with_the_programs_it_finds() {
    let temp = std::env::temp_dir();
    let (dir, _) = TestDir::for_socket(
        &[temp.as_path(), Path::new(support::SCRATCH)],
        "driver-root",
        "var/tmp/tierstore-blackbox/start-without-fs/provider.sock",
    );
    let binary = dir.path().join("usr/libexec/tierstore");
    std::fs::create_dir_all(&binary).unwrap();
    one_at_a_time(|| std::fs::copy(support::FAKE_S3, binary.join("tierstore")).unwrap());
    let ran = run(Command::new(bundled(dir.path(), "bin", true)).arg(dir.path()));
    assert_eq!(ran.status.code(), Some(1));
    assert_eq!(
        String::from_utf8(ran.stdout).unwrap(),
        "FAIL start-without-fs: the rig did not start: tierstore ended before it printed its start line (exit status: 2); see tierstore.err: error: unexpected argument '--config' found (saw: )\n"
    );
    let case = dir
        .path()
        .join("var/tmp/tierstore-blackbox/start-without-fs");
    let upstream = std::fs::read_to_string(case.join("logs/fake-s3.out")).unwrap();
    assert!(
        upstream.starts_with("fake-s3 listen=127.0.0.1:"),
        "{upstream}"
    );
    std::fs::remove_dir_all(&case).unwrap();

    let lone = run(Command::new(bundled(dir.path(), "lone", false)).arg(dir.path()));
    assert_eq!(lone.status.code(), Some(1));
    let report = String::from_utf8(lone.stdout).unwrap();
    assert!(
        report.starts_with(
            "FAIL start-without-fs: the rig did not start: fake-s3 could not be started: "
        ),
        "{report}"
    );

    let file = dir.path().join("a-file");
    std::fs::write(&file, b"x").unwrap();
    let blocked = run(Command::new(bundled(dir.path(), "blocked", true)).arg(&file));
    assert_eq!(blocked.status.code(), Some(1));
    let said = String::from_utf8(blocked.stderr).unwrap();
    assert!(
        said.starts_with(&format!(
            "tierstore-blackbox: {}: ",
            file.join("var/tmp/tierstore-blackbox").display()
        )),
        "{said}"
    );
}

/// Asserts that a run of a case that mounts, outside the namespaces of its own and as an
/// ordinary user, runs no case itself: it runs again under `unshare` (which a host may refuse,
/// or which may be missing), and here, with programs that are not there, that run fails too, so
/// the driver fails whatever the host allows, and no case is reported as passed. Catches a
/// driver that runs the mounting cases where they cannot mount.
#[test]
fn a_mounting_case_outside_its_namespaces_is_run_again_and_not_here() {
    let temp = std::env::temp_dir();
    let (dir, _) = TestDir::for_socket(
        &[temp.as_path(), Path::new(support::SCRATCH)],
        "driver-namespace",
        "provider.sock",
    );
    let missing = dir.path().join("missing");
    let out = run(Command::new(support::DRIVER)
        .arg("--tierstore")
        .arg(&missing)
        .arg("--fake-s3")
        .arg(&missing)
        .arg("--scratch")
        .arg(dir.path())
        .args(["--case", "restart"]));
    assert!(!out.status.success(), "{out:?}");
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(!said.contains("PASS"), "{said}");
}
