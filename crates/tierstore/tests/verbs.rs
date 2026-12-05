//! The verbs of the `tierstore` binary as a process: what its help names, what its command-line
//! table holds, and what it does with a verb it does not have.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

use std::process::{Command, Stdio};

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
