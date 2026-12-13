//! The runner of the TOML blocks and the test of the example files, on files written in a scratch
//! directory of the test: a file that loads, one with a key this release does not know, one the
//! loader refuses, one that is not there, and the arguments each program refuses. The test of the
//! example files runs each `check.sh` with a stand-in for the shell, the runner's own binary,
//! which prints its usage for the one argument `check.sh` and exits 2; the real shell and the real
//! `tierstore` run in the build's `doc_examples` target (crates/tierstore/BUCK).

use std::ffi::OsString;
use std::path::Path;
use std::process::Command;

use tierstore_docs::{CHECK, EXPECTED, config_block, examples};
use tierstore_testkit::dir::TestDir;

/// A storage node's file over two directories, of keys this release knows. The key file it
/// names is not there, and is not read.
const GOOD: &str = r#"[[interface]]
type   = "s3"
params = { addresses = ["127.0.0.1:9000"] }

[server]
proxy_id        = "tierstore-1"
bucket          = "tierstore"
access_key_file = "/etc/tierstore/access.key"

[hot_store]
kind   = "dir"
path   = "/srv/tierstore/hot"
budget = "1GiB"

[cold_store]
kind = "dir"
path = "/srv/tierstore/cold"
"#;

/// The warning a start prints for the key `server.new_knob`.
const NEW_KNOB: &str =
    "tierstore: config key server.new_knob is not known to this release and is ignored";

/// The refusal a start prints for a secret written in `[server]`.
const SECRET: &str = "tierstore: server.secret_access_key: a secret is never in the file; give the \
                      path of the file that holds it (a key whose name ends in _file)";

/// [`GOOD`] with `line` added to `[server]`.
fn with_server_key(line: &str) -> String {
    GOOD.replacen("[server]\n", &format!("[server]\n{line}\n"), 1)
}

/// A scratch directory of this test.
fn scratch(name: &str) -> TestDir {
    TestDir::under(env!("CARGO_TARGET_TMPDIR"), name)
}

/// `text` written to `name` in `dir`, and its path.
fn write(dir: &Path, name: &str, text: &str) -> OsString {
    let path = dir.join(name);
    let parent = path.parent().unwrap_or(dir);
    std::fs::create_dir_all(parent)
        .unwrap_or_else(|why| panic!("cannot make {}: {why}", parent.display()));
    std::fs::write(&path, text)
        .unwrap_or_else(|why| panic!("cannot write {}: {why}", path.display()));
    path.into_os_string()
}

/// What `run` wrote and the status it gave, for `args`.
fn ran(run: fn(&[OsString], &mut dyn std::io::Write) -> u8, args: &[OsString]) -> (u8, String) {
    let mut out = Vec::new();
    let status = run(args, &mut out);
    let said = String::from_utf8(out).unwrap_or_else(|why| panic!("not UTF-8: {why}"));
    (status, said)
}

/// Asserts that the runner exits 0 and prints nothing for a block that loads, exits 1 with the
/// warning for a block with a key this release would ignore, and exits 2 with the refusal for a
/// block the loader refuses; the block's directory is not read.
#[test]
fn the_runner_passes_a_good_block_and_fails_a_warned_or_refused_one() {
    let dir = scratch("runner");
    let block_dir = dir.path().join("b1").into_os_string();
    let good = write(dir.path(), "good.toml", GOOD);
    let warned = write(dir.path(), "warned.toml", &with_server_key("new_knob = 1"));
    let refused = write(
        dir.path(),
        "refused.toml",
        &with_server_key("secret_access_key = \"x\""),
    );
    assert_eq!(
        ran(config_block, &[good, block_dir.clone()]),
        (0, String::new())
    );
    assert_eq!(
        ran(config_block, &[warned, block_dir.clone()]),
        (1, format!("{NEW_KNOB}\n"))
    );
    assert_eq!(
        ran(config_block, &[refused, block_dir]),
        (2, format!("{SECRET}\n"))
    );
}

/// Asserts that the runner refuses arguments that are not a file and a directory, and a file it
/// cannot read, each with status 2 and its message.
#[test]
fn the_runner_refuses_bad_arguments_and_a_missing_file() {
    let dir = scratch("runner-bad");
    let usage = "usage: tierstore-docs-config FILE DIR\n".to_owned();
    assert_eq!(ran(config_block, &[]), (2, usage.clone()));
    let one = write(dir.path(), "one.toml", GOOD);
    assert_eq!(ran(config_block, &[one]), (2, usage));
    let missing = dir.path().join("missing.toml");
    let (status, said) = ran(
        config_block,
        &[missing.clone().into_os_string(), OsString::from("d")],
    );
    assert_eq!(status, 2);
    assert!(
        said.starts_with(&format!("cannot read {}: ", missing.display())),
        "{said}"
    );
}

/// What the stand-in shell prints for `check.sh`, and then its status, as the test of the example
/// files writes them.
const STAND_IN_SAID: &str = "usage: tierstore-docs-config FILE DIR\nexit status: 2\n";

/// The flags of the test of the example files: the stand-in shell, and a `tierstore` that the
/// stand-in never runs.
fn flags() -> Vec<OsString> {
    vec![
        OsString::from("--sh"),
        OsString::from(env!("CARGO_BIN_EXE_tierstore-docs-config")),
        OsString::from("--tierstore"),
        OsString::from(env!("CARGO_BIN_EXE_tierstore-docs-examples")),
    ]
}

/// An example directory `name` in `dir`: a `tierstore.toml`, its `check.sh`, and the expected
/// file [`EXPECTED`] when there is one; the path of its `check.sh`.
fn example(dir: &Path, name: &str, expected: Option<&str>) -> OsString {
    write(dir, &format!("{name}/tierstore.toml"), GOOD);
    if let Some(expected) = expected {
        write(dir, &format!("{name}/{EXPECTED}"), expected);
    }
    write(
        dir,
        &format!("{name}/{CHECK}"),
        "tierstore --config tierstore.toml --check-config\n",
    )
}

/// What the test of the example files writes and the status it gives, for `checks` after the
/// flags, with its runs under `scratch`.
fn ran_examples(flags: &[OsString], checks: &[OsString], scratch: &Path) -> (u8, String) {
    let args: Vec<OsString> = flags.iter().chain(checks).cloned().collect();
    let mut out = Vec::new();
    let status = examples(&args, scratch, &mut out);
    (
        status,
        String::from_utf8(out).unwrap_or_else(|why| panic!("not UTF-8: {why}")),
    )
}

/// The work directory of the run of the example at `index` under `scratch`.
fn work(scratch: &Path, index: usize) -> std::path::PathBuf {
    scratch.join(format!(
        "tierstore-docs-example.{}.{index}",
        std::process::id()
    ))
}

/// Asserts that examples whose expected files hold what their scripts print and then the status
/// pass with nothing printed, that a directory beside the files of an example is not copied and
/// fails nothing, and that the work directory of each run is removed after it.
#[test]
fn examples_that_match_their_expected_files_pass() {
    let dir = scratch("examples-pass");
    let runs = scratch("examples-pass-runs");
    let one = example(dir.path(), "one", Some(STAND_IN_SAID));
    let two = example(dir.path(), "two", Some(STAND_IN_SAID));
    write(dir.path(), "two/notes/readme.md", "# Notes\n");
    assert_eq!(
        ran_examples(&flags(), &[one, two], runs.path()),
        (0, String::new())
    );
    assert!(!work(runs.path(), 0).exists());
    assert!(!work(runs.path(), 1).exists());
}

/// Asserts that an example whose script prints something other than its expected file fails the
/// test with both texts, and that an example after it is still checked.
#[test]
fn an_example_that_prints_other_than_its_expected_file_fails() {
    let dir = scratch("examples-differ");
    let runs = scratch("examples-differ-runs");
    let bad = example(dir.path(), "bad", Some("exit status: 0\n"));
    let good = example(dir.path(), "good", Some(STAND_IN_SAID));
    let (status, said) = ran_examples(&flags(), &[bad.clone(), good], runs.path());
    assert_eq!(status, 1);
    assert_eq!(
        said,
        format!(
            "{}: it prints\n{STAND_IN_SAID}and {} holds\nexit status: 0\n",
            Path::new(&bad).display(),
            dir.path().join("bad").join(EXPECTED).display()
        )
    );
}

/// Asserts that an example without its expected file fails the test, naming the file, whatever its
/// script would print.
#[test]
fn an_example_without_its_expected_file_fails() {
    let dir = scratch("examples-no-expected");
    let runs = scratch("examples-no-expected-runs");
    let lone = example(dir.path(), "lone", None);
    let (status, said) = ran_examples(&flags(), &[lone], runs.path());
    assert_eq!(status, 1);
    let expected = dir.path().join("lone").join(EXPECTED);
    assert!(
        said.starts_with(&format!("cannot read {}: ", expected.display())),
        "{said}"
    );
}

/// Asserts that an example fails, naming what could not be done, when its shell is not there and
/// when the directory its run needs cannot be made.
#[test]
fn an_example_that_cannot_run_fails() {
    let dir = scratch("examples-cannot-run");
    let runs = scratch("examples-cannot-run-runs");
    let check = example(dir.path(), "one", Some(STAND_IN_SAID));
    let missing = dir.path().join("no-shell");
    let mut no_shell = flags();
    no_shell[1] = missing.clone().into_os_string();
    let (status, said) = ran_examples(&no_shell, std::slice::from_ref(&check), runs.path());
    assert_eq!(status, 1);
    assert!(
        said.starts_with(&format!("cannot run {}: ", missing.display())),
        "{said}"
    );
    assert!(!work(runs.path(), 0).exists());

    let file = Path::new(&write(dir.path(), "a-file", "not a directory\n")).to_owned();
    let (status, said) = ran_examples(&flags(), &[check], &file);
    assert_eq!(status, 1);
    assert!(
        said.starts_with(&format!("cannot make {}: ", work(&file, 0).display())),
        "{said}"
    );
}

/// Asserts that the test of the example files refuses, with its usage and status 2, no
/// arguments, flags out of order or misnamed, and flags with no script.
#[test]
fn the_examples_refuse_bad_flags() {
    let dir = scratch("examples-flags");
    let usage =
        "usage: tierstore-docs-examples --sh SH --tierstore TIERSTORE CHECK...\n".to_owned();
    let check = example(dir.path(), "one", Some(STAND_IN_SAID));
    let mut swapped = flags();
    swapped.swap(0, 2);
    let mut misnamed = flags();
    misnamed[2] = OsString::from("--node");
    for bad in [
        vec![],
        swapped,
        misnamed,
        vec![OsString::from("--sh"), OsString::from("sh")],
    ] {
        assert_eq!(
            ran_examples(&bad, std::slice::from_ref(&check), dir.path()),
            (2, usage.clone()),
            "{bad:?}"
        );
    }
    assert_eq!(ran_examples(&flags(), &[], dir.path()), (2, usage));
}

/// Asserts that each binary forwards to its function: the runner's status and stderr for a
/// warned block, and the examples' status and stderr for a matching example, as processes.
#[test]
fn the_binaries_forward_their_arguments_and_status() {
    let dir = scratch("binaries");
    let warned = write(dir.path(), "warned.toml", &with_server_key("new_knob = 1"));
    let out = Command::new(env!("CARGO_BIN_EXE_tierstore-docs-config"))
        .args([warned, dir.path().as_os_str().to_owned()])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        String::from_utf8(out.stderr).unwrap(),
        format!("{NEW_KNOB}\n")
    );
    let good = example(dir.path(), "good", Some(STAND_IN_SAID));
    // The binary takes the system's directory for temporary files as its scratch: here, the test's.
    let runs = scratch("binaries-runs");
    let out = Command::new(env!("CARGO_BIN_EXE_tierstore-docs-examples"))
        .args(flags())
        .arg(good)
        .env("TMPDIR", runs.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8(out.stderr).unwrap(), "");
    let refused = Command::new(env!("CARGO_BIN_EXE_tierstore-docs-examples"))
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(2));
}
