//! The verbs of the `tierstore` binary as a process: what its help names, what its command-line
//! table holds, what it does with a verb it does not have, and what `gc legacy` leaves of its
//! working directory when the node file names no cache directory.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

use std::path::Path;
use std::process::{Command, Stdio};

use tierstore_testkit::dir::TestDir;

const BIN: &str = env!("CARGO_BIN_EXE_tierstore");

/// Runs the binary with `args` and no standard input to its end: its exit status, stdout and
/// stderr.
fn run(args: &[&str]) -> (Option<i32>, String, String) {
    let out = Command::new(BIN)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// Asserts that the binary has no `mcp` verb: `tierstore --help` names none, the command-line
/// table the reference is made from (`tierstore::server::cli::commands`) has no `tierstore mcp`
/// beside the verbs it does have, and `tierstore mcp`, alone or as the server entry an MCP client
/// had (`mcp stdio --socket <socket>`), is refused as a start is refused an argument it does not
/// take: status 2, nothing on stdout, nothing served. Catches the verb, or an answer by its name,
/// brought back.
#[test]
fn no_mcp_verb_remains() {
    let (code, help, err) = run(&["--help"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(help.contains("--config"), "{help}");
    assert!(!help.contains("mcp"), "{help}");
    let names: Vec<String> = tierstore::server::cli::commands()
        .iter()
        .map(|command| command.get_bin_name().unwrap_or_default().to_owned())
        .collect();
    assert!(names.iter().any(|name| name == "tierstore gc"), "{names:?}");
    assert!(names.iter().all(|name| !name.contains("mcp")), "{names:?}");
    for args in [&["mcp"][..], &["mcp", "stdio", "--socket", "provider.sock"]] {
        let (code, out, err) = run(args);
        assert_eq!((code, out.as_str()), (Some(2), ""), "{args:?}: {err}");
    }
}

/// Asserts the node's own verb `command-helper` as a process: it reads requests on its standard
/// input, runs each command and answers on one line what the command printed and how it exited,
/// passes over a line that is not a request, and exits 0 when its input ends. Catches a binary
/// whose verb is missing (the node's runner of the mount's commands starts this program with it,
/// and a start of the node in its place would serve a second time).
#[test]
fn the_command_helper_answers_each_request_and_ends_with_its_input() {
    use std::io::Write as _;
    let mut helper = Command::new(BIN)
        .arg("command-helper")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let requests = concat!(
        "not a request\n",
        r#"run {"argv":["/bin/echo","hello"],"limit_ms":3600000}"#,
        "\n",
    );
    helper
        .stdin
        .take()
        .unwrap()
        .write_all(requests.as_bytes())
        .unwrap();
    let out = helper.wait_with_output().unwrap();
    let (stdout, stderr) = (
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    assert_eq!(
        stdout,
        "ran {\"ran\":{\"success\":true,\"stdout\":\"hello\\n\",\"stderr\":\"\",\"timed_out\":false}}\n"
    );
}

/// Asserts `gc legacy` as a process run in a scratch working directory, on a node file (outside
/// that directory) whose `local_cache.path` is empty or only spaces: each run, a dry run and then
/// `--apply`, is status 2 with the message of a file that names no cache directory and nothing on
/// stdout, and the working directory is still empty afterwards (no `.lock` taken there, no `obj`,
/// `.stage` or `extents-v1` read or made). Catches a path that names nothing taken as the working
/// directory.
#[test]
fn gc_legacy_refuses_an_empty_cache_path_and_leaves_the_working_directory_empty() {
    let dir = TestDir::under(env!("CARGO_TARGET_TMPDIR"), "gc-legacy-empty-path");
    let work = dir.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let config = dir.path().join("node.toml");
    let no_path = "tierstore gc legacy: local_cache.path: the file names no cache directory, whose \
                   legacy layout the verb removes\n";
    for path in ["", "   "] {
        std::fs::write(&config, format!("[local_cache]\npath = {path:?}\n")).unwrap();
        for apply in [false, true] {
            let (code, out, err) = run_in(&work, &config, apply);
            assert_eq!(
                (code, out.as_str(), err.as_str()),
                (Some(2), "", no_path),
                "{path:?} apply {apply}"
            );
            let left: Vec<_> = std::fs::read_dir(&work).unwrap().collect();
            assert!(left.is_empty(), "{path:?} apply {apply}: {left:?}");
        }
    }
}

/// Runs `tierstore gc legacy --config <config>` (and `--apply` with `apply`) in the working
/// directory `work`, with no standard input: its exit status, stdout and stderr.
fn run_in(work: &Path, config: &Path, apply: bool) -> (Option<i32>, String, String) {
    let mut command = Command::new(BIN);
    command.args(["gc", "legacy", "--config"]).arg(config);
    if apply {
        command.arg("--apply");
    }
    let out = command
        .current_dir(work)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}
