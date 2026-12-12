//! The runner of the TOML blocks and the test of the example files, on files written in a scratch
//! directory of the test: a file that loads, one with a key this release does not know, one the
//! loader refuses, one that is not there, and the arguments each program refuses.

use std::ffi::OsString;
use std::path::Path;
use std::process::Command;

use tierstore_docs::{EXPECTED, config_block, examples, verdict};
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

/// Asserts the verdict of each kind of file: `exit 0` alone for a file it knows all of, `exit 0`
/// and one line for each warning, `exit 2` and the refusal, each line ending in a newline.
#[test]
fn the_verdict_is_the_status_and_what_a_start_prints() {
    assert_eq!(verdict(GOOD), "exit 0\n");
    assert_eq!(
        verdict(&with_server_key("new_knob = 1")),
        format!("exit 0\n{NEW_KNOB}\n")
    );
    assert_eq!(
        verdict(&with_server_key("secret_access_key = \"x\"")),
        format!("exit 2\n{SECRET}\n")
    );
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

/// Asserts that examples whose expected files hold their verdicts pass with nothing printed,
/// those of a file that loads and of one the loader refuses alike.
#[test]
fn examples_that_match_their_expected_files_pass() {
    let dir = scratch("examples-pass");
    let good = write(dir.path(), "good/tierstore.toml", GOOD);
    write(dir.path(), &format!("good/{EXPECTED}"), "exit 0\n");
    let refused = write(
        dir.path(),
        "refused/tierstore.toml",
        &with_server_key("secret_access_key = \"x\""),
    );
    write(
        dir.path(),
        &format!("refused/{EXPECTED}"),
        &format!("exit 2\n{SECRET}\n"),
    );
    assert_eq!(ran(examples, &[good, refused]), (0, String::new()));
}

/// Asserts that an example file given a key this release does not know, while its expected file
/// says it loads cleanly, fails the test with both texts; an example after it is still checked.
#[test]
fn a_bad_key_in_an_example_file_fails_the_examples() {
    let dir = scratch("examples-bad-key");
    let bad = write(
        dir.path(),
        "bad/tierstore.toml",
        &with_server_key("new_knob = 1"),
    );
    write(dir.path(), &format!("bad/{EXPECTED}"), "exit 0\n");
    let good = write(dir.path(), "good/tierstore.toml", GOOD);
    write(dir.path(), &format!("good/{EXPECTED}"), "exit 0\n");
    let bad_path = Path::new(&bad).display().to_string();
    let expected_path = dir.path().join("bad").join(EXPECTED);
    assert_eq!(
        ran(examples, &[bad, good]),
        (
            1,
            format!(
                "{bad_path}: the loader says\nexit 0\n{NEW_KNOB}\nand {} holds\nexit 0\n",
                expected_path.display()
            )
        )
    );
}

/// Asserts that an example whose `tierstore.toml` or expected file is not there fails the test
/// and says which file, and that no file at all is a usage error.
#[test]
fn a_missing_example_or_expected_file_fails_the_examples() {
    let dir = scratch("examples-missing");
    let no_expected = write(dir.path(), "lone/tierstore.toml", GOOD);
    let (status, said) = ran(examples, &[no_expected]);
    assert_eq!(status, 1);
    let expected = dir.path().join("lone").join(EXPECTED);
    assert!(
        said.starts_with(&format!("cannot read {}: ", expected.display())),
        "{said}"
    );
    let no_file = dir.path().join("none").join("tierstore.toml");
    write(dir.path(), &format!("none/{EXPECTED}"), "exit 0\n");
    let (status, said) = ran(examples, &[no_file.clone().into_os_string()]);
    assert_eq!(status, 1);
    assert!(
        said.starts_with(&format!("cannot read {}: ", no_file.display())),
        "{said}"
    );
    assert_eq!(
        ran(examples, &[]),
        (2, "usage: tierstore-docs-examples FILE...\n".to_owned())
    );
}

/// Asserts that each binary forwards to its function: the runner's status and stderr for a
/// warned block, and the examples' status for a matching example, as processes.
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
    let good = write(dir.path(), "good/tierstore.toml", GOOD);
    write(dir.path(), &format!("good/{EXPECTED}"), "exit 0\n");
    let out = Command::new(env!("CARGO_BIN_EXE_tierstore-docs-examples"))
        .arg(good)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(out.stderr, b"");
}
