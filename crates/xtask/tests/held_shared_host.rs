//! `src/tierstore_measure/held/shared_host.sh`, the held script of the shared-host measurement
//! (docs/measurements/2026-12-shared-host-plan.md), run with `bash` in a scratch checkout (an empty
//! `src/tierstore_measure/BUCK` and `.buckconfig.local`) with a fake `buck2` that records its arguments and
//! exits with the status the test gives it, on a scratch `PATH` of the tools the script uses. No build runs and
//! no host is touched.
//!
//! Catches:
//! - a dry run (the default) that starts a build, or makes the report folder;
//! - `--run` that starts a build with another target, nonce or report folder than the plan says, or not one per run;
//! - `--run` that goes on after a build failed, or ends with status 0 after one did;
//! - a run that would overwrite a report folder already there, started before it is refused;
//! - a bad command line (unknown argument, missing value, a nonce with other characters, `--runs` 0 or not a
//!   number) or a checkout the build would not reach the farm from, which starts anything.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

use tierstore_testkit::dir::TestDir;

const SCRIPT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../src/tierstore_measure/held/shared_host.sh"
);
const TARGET: &str = "//src/tierstore_measure:shared_host";

/// A tool of the host, found in the directories the system's tools are in (the test reads no environment variable).
fn which(name: &str) -> PathBuf {
    ["/usr/bin", "/bin", "/usr/local/bin"]
        .iter()
        .map(|d| Path::new(d).join(name))
        .find(|p| p.is_file())
        .unwrap_or_else(|| panic!("{name} is not in /usr/bin, /bin or /usr/local/bin"))
}

/// A scratch checkout, a fake `buck2` and the tools the script runs.
struct Rig {
    dir: TestDir,
}

/// What a run of the script did.
struct Run {
    status: i32,
    stdout: String,
    stderr: String,
}

impl Rig {
    fn new(name: &str, buck2_status: i32) -> Self {
        let dir = TestDir::under(env!("CARGO_TARGET_TMPDIR"), name);
        let rig = Self { dir };
        fs::create_dir_all(rig.path("checkout/src/tierstore_measure")).unwrap();
        fs::write(rig.path("checkout/src/tierstore_measure/BUCK"), "").unwrap();
        fs::write(rig.path("checkout/.buckconfig.local"), "").unwrap();
        fs::create_dir_all(rig.path("tools")).unwrap();
        for tool in ["seq", "mkdir"] {
            symlink(which(tool), rig.path("tools").join(tool)).unwrap();
        }
        let fake = rig.buck2();
        fs::write(
            &fake,
            format!(
                "#!{}\necho \"$*\" >> \"{}\"\nexit {buck2_status}\n",
                which("bash").display(),
                rig.calls_file().display()
            ),
        )
        .unwrap();
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
        rig
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    fn buck2(&self) -> PathBuf {
        self.path("buck2")
    }

    fn out(&self) -> PathBuf {
        self.path("reports")
    }

    fn calls_file(&self) -> PathBuf {
        self.path("buck2.calls")
    }

    /// Every command line the fake `buck2` was started with, in order.
    fn calls(&self) -> Vec<String> {
        match fs::read_to_string(self.calls_file()) {
            Ok(text) => text.lines().map(str::to_owned).collect(),
            Err(_) => Vec::new(),
        }
    }

    /// The script with `args`, from the scratch checkout (or `cwd` below the scratch directory).
    fn run_in(&self, cwd: &str, args: &[&str]) -> Run {
        let out = Command::new(which("bash"))
            .arg(SCRIPT)
            .args(args)
            .current_dir(self.path(cwd))
            .env_clear()
            .env("PATH", self.path("tools"))
            .output()
            .unwrap();
        Run {
            status: out.status.code().unwrap(),
            stdout: String::from_utf8(out.stdout).unwrap(),
            stderr: String::from_utf8(out.stderr).unwrap(),
        }
    }

    /// The script with `--buck2 <fake> --out <reports> --nonce t26` and `more`.
    fn run(&self, more: &[&str]) -> Run {
        let buck2 = self.buck2().display().to_string();
        let out = self.out().display().to_string();
        let mut args = vec!["--buck2", &buck2, "--out", &out, "--nonce", "t26"];
        args.extend_from_slice(more);
        self.run_in("checkout", &args)
    }

    /// The command line of the build of run `i`.
    fn build(&self, i: u32) -> String {
        format!(
            "build -c ts_measure.nonce=t26-{i} {TARGET} --out {}/t26-{i}",
            self.out().display()
        )
    }
}

#[test]
fn a_dry_run_starts_nothing_and_names_each_build() {
    let rig = Rig::new("held-dry", 0);
    let run = rig.run(&["--runs", "2"]);
    assert_eq!(run.status, 0, "{}", run.stderr);
    let fake = rig.buck2().display().to_string();
    assert_eq!(
        run.stdout,
        format!(
            "dry run, would start: {fake} {}\ndry run, would start: {fake} {}\n\
             dry run: nothing was built; add --run to start the builds\n",
            rig.build(1),
            rig.build(2)
        )
    );
    assert!(
        rig.calls().is_empty(),
        "a dry run started {:?}",
        rig.calls()
    );
    assert!(!rig.out().exists(), "a dry run made the report folder");
}

#[test]
fn the_default_is_three_runs() {
    let rig = Rig::new("held-default", 0);
    let run = rig.run(&["--run"]);
    assert_eq!(run.status, 0, "{}", run.stderr);
    assert_eq!(rig.calls(), vec![rig.build(1), rig.build(2), rig.build(3)]);
}

#[test]
fn run_starts_one_build_per_run_with_its_own_nonce_and_folder() {
    let rig = Rig::new("held-run", 0);
    let run = rig.run(&["--runs", "2", "--run"]);
    assert_eq!(run.status, 0, "{}", run.stderr);
    assert_eq!(rig.calls(), vec![rig.build(1), rig.build(2)]);
    assert!(rig.out().is_dir(), "the report folder's parent is made");
    assert!(
        run.stdout.ends_with(&format!(
            "done: the reports are in {0}/t26-1 to {0}/t26-2 (shared-host.md and shared-host.json each)\n",
            rig.out().display()
        )),
        "{}",
        run.stdout
    );
}

#[test]
fn run_stops_at_the_first_build_that_fails() {
    let rig = Rig::new("held-fail", 3);
    let run = rig.run(&["--runs", "3", "--run"]);
    assert_eq!(run.status, 3, "{}", run.stdout);
    assert_eq!(rig.calls(), vec![rig.build(1)]);
    assert!(!run.stdout.contains("done:"), "{}", run.stdout);
}

#[test]
fn a_report_folder_already_there_is_refused_before_any_build() {
    let rig = Rig::new("held-there", 0);
    fs::create_dir_all(rig.out().join("t26-2")).unwrap();
    let run = rig.run(&["--runs", "2", "--run"]);
    assert_eq!(run.status, 2);
    assert!(rig.calls().is_empty(), "started {:?}", rig.calls());
    assert_eq!(
        run.stderr,
        format!(
            "{SCRIPT}: {}/t26-2 is already there; choose another --nonce or --out\n",
            rig.out().display()
        )
    );
    assert!(rig.out().join("t26-2").is_dir(), "the folder is kept");
}

#[test]
fn a_bad_command_line_or_checkout_starts_nothing() {
    let rig = Rig::new("held-bad", 0);
    let buck2 = rig.buck2().display().to_string();
    let out = rig.out().display().to_string();
    let usage = format!(
        "usage: {SCRIPT} --buck2 <buck2> --out <dir> --nonce <prefix> [--runs <n>] [--run]\n"
    );
    let cases: Vec<(Vec<&str>, &str, String)> = vec![
        (
            vec![
                "--buck2", &buck2, "--out", &out, "--nonce", "t26", "--oops", "--run",
            ],
            "checkout",
            format!("{SCRIPT}: unknown argument '--oops'\n{usage}"),
        ),
        (
            vec!["--buck2", &buck2, "--out", &out, "--run", "--nonce"],
            "checkout",
            usage.clone(),
        ),
        (
            vec!["--buck2", &buck2, "--out", &out, "--run"],
            "checkout",
            usage.clone(),
        ),
        (
            vec!["--buck2", &buck2, "--out", &out, "--nonce", "a b", "--run"],
            "checkout",
            format!("{SCRIPT}: --nonce takes letters, digits, '.', '_' and '-' only, not 'a b'\n"),
        ),
        (
            vec![
                "--buck2", &buck2, "--out", &out, "--nonce", "t26", "--runs", "0", "--run",
            ],
            "checkout",
            format!("{SCRIPT}: --runs must be at least 1\n"),
        ),
        (
            vec![
                "--buck2", &buck2, "--out", &out, "--nonce", "t26", "--runs", "x", "--run",
            ],
            "checkout",
            format!("{SCRIPT}: --runs takes a whole number, not 'x'\n"),
        ),
        (
            vec!["--buck2", &buck2, "--out", &out, "--nonce", "t26", "--run"],
            "tools",
            format!(
                "{SCRIPT}: run it from the root of the repository (no src/tierstore_measure/BUCK here)\n"
            ),
        ),
    ];
    for (args, cwd, stderr) in cases {
        let run = rig.run_in(cwd, &args);
        assert_eq!(run.status, 2, "{args:?}");
        assert_eq!(run.stderr, stderr, "{args:?}");
    }
    fs::remove_file(rig.path("checkout/.buckconfig.local")).unwrap();
    let run = rig.run(&["--run"]);
    assert_eq!(run.status, 2);
    assert_eq!(
        run.stderr,
        format!("{SCRIPT}: no .buckconfig.local here: the build would not reach the farm\n")
    );
    fs::write(rig.path("checkout/.buckconfig.local"), "").unwrap();
    let missing = rig.path("no-buck2").display().to_string();
    let run = rig.run_in(
        "checkout",
        &[
            "--buck2", &missing, "--out", &out, "--nonce", "t26", "--run",
        ],
    );
    assert_eq!(run.status, 2);
    assert_eq!(
        run.stderr,
        format!("{SCRIPT}: {missing} is not an executable\n")
    );
    assert!(rig.calls().is_empty(), "started {:?}", rig.calls());
    assert!(!rig.out().exists());
}
