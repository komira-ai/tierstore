//! The help the command reference of the site is written from (`crates/tierstore/docs.toml`'s
//! `[api] cli`): the build runs buildrules' cli_reference on the `tierstore` binary, which finds
//! the commands from the `Commands:` block of each help, runs each `--help` twice and refuses a
//! help that is not the same both times or holds what would tie the page to the machine
//! (buildrules' tools/docs/README.md, "cli_reference"). These tests run the binary as it does, so
//! that a help it would refuse, or a verb it would not find, fails here first.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

use std::path::Path;
use std::process::{Command, Output, Stdio};

use tierstore_testkit::dir::TestDir;

const BIN: &str = env!("CARGO_BIN_EXE_tierstore");

/// The shortest run of hex digits cli_reference refuses: a SHA-1 in hex.
const HEX_RUN: usize = 40;

/// `tierstore <words> --help` run in `dir` as cli_reference runs it: an environment of `LC_ALL=C`
/// and `NO_COLOR=1` alone, and no standard input.
fn help(words: &[String], dir: &Path) -> Output {
    Command::new(BIN)
        .args(words)
        .arg("--help")
        .env_clear()
        .env("LC_ALL", "C")
        .env("NO_COLOR", "1")
        .current_dir(dir)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

/// The commands `help` lists, read as cli_reference reads clap's `Commands:` block: it starts at a
/// line that is exactly `Commands:` and ends at the next line that does not start with a space; a
/// line of two spaces and a name starts a command, whose name runs to the first space or comma; a
/// line of three spaces or more continues a description, and a blank line is passed over; clap's
/// own `help` is left out. Any other line in the block fails the test, as cli_reference refuses it.
fn listed(help: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut lines = help.lines().skip_while(|line| *line != "Commands:").skip(1);
    for line in lines.by_ref() {
        if line.trim().is_empty() || line.starts_with("   ") {
            continue;
        }
        let Some(rest) = line.strip_prefix("  ") else {
            assert!(
                !line.starts_with(' '),
                "a line of one space: {line:?}\n{help}"
            );
            break;
        };
        let name = rest.split([' ', ',']).next().unwrap();
        assert!(
            !name.is_empty(),
            "a line of three spaces read as two: {line:?}"
        );
        names.push(name.to_owned());
    }
    names.retain(|name| name != "help");
    names
}

/// Every command cli_reference finds, as the words after `tierstore` (none for the program
/// itself): the program first, then each command its help lists and theirs, depth first in the
/// order listed.
fn discovered(dir: &Path) -> Vec<Vec<String>> {
    fn visit(words: Vec<String>, dir: &Path, all: &mut Vec<Vec<String>>) {
        let run = help(&words, dir);
        assert_eq!(run.status.code(), Some(0), "{words:?}");
        let text = String::from_utf8(run.stdout).unwrap();
        all.push(words.clone());
        for name in listed(&text) {
            let mut deeper = words.clone();
            deeper.push(name);
            visit(deeper, dir, all);
        }
    }
    let mut all = Vec::new();
    visit(Vec::new(), dir, &mut all);
    all
}

/// Where the first absolute path of `text` starts, as cli_reference finds one: a `/` that starts
/// a word (at the start, or after a space, a tab, a newline, `=`, a quote, a backtick or an opening
/// bracket) and that a letter, a digit, `_` or `.` follows.
fn absolute_path(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    (0..bytes.len().saturating_sub(1)).find(|&i| {
        let next = bytes[i + 1];
        bytes[i] == b'/'
            && (next.is_ascii_alphanumeric() || next == b'_' || next == b'.')
            && (i == 0 || b" \t\n=\"'`([<{".contains(&bytes[i - 1]))
    })
}

/// Where the first run of [`HEX_RUN`] hex digits or more of `text` starts.
fn hex_run(text: &str) -> Option<usize> {
    let mut run = 0;
    text.bytes().enumerate().find_map(|(i, b)| {
        run = if b.is_ascii_hexdigit() { run + 1 } else { 0 };
        (run == HEX_RUN).then(|| i + 1 - HEX_RUN)
    })
}

/// Asserts that the commands the build's command reference finds from the help of `tierstore`
/// are these, in this order, written here by hand: the start, and each verb clap parses with its
/// subcommands. Catches a verb that is not on the page (missing from the `Commands:` block of
/// `tierstore --help`, or a subcommand its help does not list), and a verb added to the binary
/// and not here, so that a change of the page is a change of this list.
#[test]
fn cli_reference_lists_every_subcommand() {
    let dir = TestDir::under(env!("CARGO_TARGET_TMPDIR"), "cli-reference-discovery");
    let found: Vec<String> = discovered(&dir)
        .iter()
        .map(|words| words.join(" "))
        .collect();
    assert_eq!(
        found,
        [
            "",
            "format-epoch",
            "entries",
            "entries ls",
            "entries show",
            "attachments",
            "gc",
            "gc legacy",
            "stub-backfill",
            "tree",
            "tree put",
            "tree delete",
            "tree gc",
            "mount",
            "unmount",
            "outbox",
            "outbox list",
            "outbox drop",
            "outbox claim",
            "outbox renew",
            "outbox release",
            "outbox lost",
        ]
    );
}

/// Asserts, for every command the reference finds, what cli_reference holds a help to: run twice,
/// each time in a directory of its own, it exits 0 both times with the same bytes on stdout and
/// nothing on stderr, and its help is not empty, is UTF-8, and holds no escape byte, no run of 40
/// hex digits and no absolute path. Catches a help that would make the build of the site fail
/// (the reference is refused, and the site is not written): a time, a directory or a path of the
/// machine, a commit, or a colour in the help. It also holds no rustdoc link (`](`), which clap
/// copies from a doc comment and the page would show as written.
#[test]
fn help_text_is_stable_two_runs() {
    let dir = TestDir::under(env!("CARGO_TARGET_TMPDIR"), "cli-reference-stable");
    let commands = discovered(&dir);
    assert!(commands.len() > 1, "{commands:?}");
    for (n, words) in commands.iter().enumerate() {
        let runs: Vec<Output> = ["a", "b"]
            .iter()
            .map(|run| {
                let own = dir.join(format!("{n}-{run}"));
                std::fs::create_dir(&own).unwrap();
                help(words, &own)
            })
            .collect();
        let (first, second) = (&runs[0], &runs[1]);
        let text = String::from_utf8(first.stdout.clone()).unwrap();
        assert_eq!(first.status.code(), Some(0), "{words:?}");
        assert_eq!(first.status, second.status, "{words:?}");
        assert_eq!(first.stdout, second.stdout, "{words:?}");
        assert_eq!(
            (first.stderr.as_slice(), second.stderr.as_slice()),
            (&[][..], &[][..]),
            "{words:?}"
        );
        assert!(!text.is_empty(), "{words:?}");
        assert!(!text.contains("]("), "{words:?}: a rustdoc link\n{text}");
        assert!(
            !text.contains('\u{1b}'),
            "{words:?}: an escape byte\n{text}"
        );
        assert_eq!(
            hex_run(&text),
            None,
            "{words:?}: a run of hex digits\n{text}"
        );
        let path = absolute_path(&text).map(|at| {
            &text[at..text[at..]
                .find(char::is_whitespace)
                .map_or(text.len(), |end| at + end)]
        });
        assert_eq!(path, None, "{words:?}: an absolute path\n{text}");
    }
}

/// Asserts the readings above on helps written here: a `Commands:` block of clap's layout with a
/// wrapped description, an alias and clap's `help`, read as its two commands; a help with no block,
/// read as none; and the paths and runs of hex digits cli_reference refuses beside the ones it
/// lets through. Catches a reading that would let a help through that cli_reference refuses.
#[test]
fn the_readings_are_cli_references() {
    let help = "Usage: demo <COMMAND>\n\nCommands:\n  remote  Manage the remotes, which\n          \
                may be many\n\n  serve, s  Serve\n  help    Print help\n\nOptions:\n  -h, --help  Print help\n";
    assert_eq!(listed(help), ["remote", "serve"]);
    assert_eq!(
        listed("Usage: demo\n\nOptions:\n  -h  Print help\n"),
        Vec::<String>::new()
    );
    for (text, path) in [
        ("/etc/x", Some(0)),
        ("[default: /etc/x]", Some(10)),
        ("--dir=/tmp", Some(6)),
        ("`/usr/local`", Some(1)),
        ("a/b and/or https://host/x / end", None),
        ("trailing /", None),
    ] {
        assert_eq!(absolute_path(text), path, "{text}");
    }
    let hex = "0123456789abcdef".repeat(3);
    assert_eq!(hex_run(&format!("id {}", &hex[..HEX_RUN])), Some(3));
    assert_eq!(hex_run(&format!("id {}", &hex[..HEX_RUN - 1])), None);
}
