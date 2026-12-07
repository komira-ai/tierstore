//! The program's argument and its refusals, and its exit status by the check's result.

use std::path::PathBuf;

use super::*;
use crate::mac::model::{Model, ROOT};

fn args(root: &str) -> Args {
    Args::try_parse_from(["tierstore-mac-check", root]).unwrap()
}

/// The status and the lines of a run of `args` on `mac`.
fn ran(args: &Args, mac: &mut Model) -> (ExitCode, String) {
    let mut out = Vec::new();
    let status = run(args, mac, &mut out);
    (status, String::from_utf8(out).unwrap())
}

/// Asserts that a release that keeps its mount exits 0 with every step passed, and that a release
/// whose Mac binary cannot mount exits 1 with the start's failure and the node's log.
#[test]
fn the_status_is_the_checks() {
    let (status, out) = ran(&args(ROOT), &mut Model::healthy());
    assert_eq!(status, ExitCode::SUCCESS);
    assert_eq!(out.lines().count(), super::check::tests::ALL.len());
    assert!(out.lines().all(|line| line.starts_with("PASS ")), "{out}");
    let (status, out) = ran(&args(ROOT), &mut Model::cannot_mount());
    assert_eq!(status, ExitCode::from(1));
    let lines: Vec<&str> = out.lines().collect();
    assert!(lines[1].starts_with("FAIL start: "), "{out}");
    assert!(lines[2].starts_with("LOG "), "{out}");
}

/// Asserts that the check takes its one argument, the root, and refuses with exit 2, its exact
/// line and nothing started: a root that is not absolute, and a run as root.
#[test]
fn the_check_refuses_what_it_must_not_run_on() {
    assert_eq!(args(ROOT).root, PathBuf::from(ROOT));
    assert!(Args::try_parse_from(["tierstore-mac-check"]).is_err());
    assert!(Args::try_parse_from(["tierstore-mac-check", ROOT, "/other"]).is_err());
    let mut mac = Model::healthy();
    let (status, out) = ran(&args("blackbox-root"), &mut mac);
    assert_eq!(status, ExitCode::from(2));
    assert_eq!(
        out,
        "refused: the root blackbox-root is not an absolute path\n"
    );
    assert_eq!(mac.started(), None);
    let mut mac = Model::healthy();
    mac.ids = (0, 0);
    let (status, out) = ran(&args(ROOT), &mut mac);
    assert_eq!(status, ExitCode::from(2));
    assert_eq!(
        out,
        "refused: the check runs as the black-box job's account, which is not root\n"
    );
    assert_eq!(mac.started(), None);
}

/// Asserts that a program counts as having succeeded only when it exited 0: not another status, and
/// not a signal; and how the node's end is said.
#[test]
fn a_program_is_ok_only_when_it_exits_0() {
    let ran = |code| Ran {
        code,
        ..Ran::default()
    };
    assert!(ran(Some(0)).ok());
    assert!(!ran(Some(1)).ok());
    assert!(!ran(None).ok());
    assert_eq!(Exit::Code(3).to_string(), "exited 3");
    assert_eq!(Exit::Signal(9).to_string(), "ended by signal 9");
}

/// Asserts that `update` as the first argument selects the update check, whose flags are its own,
/// that any other first argument is the check of the release with its one root, and that what
/// clap refuses is refused in either mode: no root, and a case that is none.
#[test]
fn the_first_argument_picks_the_mode() {
    let argv = |words: &[&str]| -> Vec<OsString> {
        words.iter().map(|word| OsString::from(*word)).collect()
    };
    let mode = parse(&argv(&["tierstore-mac-check", ROOT])).unwrap();
    assert!(
        matches!(&mode, Mode::Check(given) if given.root.as_path() == std::path::Path::new(ROOT))
    );
    let mode = parse(&argv(&[
        "tierstore-mac-check",
        "update",
        "--case",
        "switched",
        ROOT,
    ]))
    .unwrap();
    assert!(
        matches!(&mode, Mode::Update(given) if given.root.as_path() == std::path::Path::new(ROOT) && given.cases.len() == 1)
    );
    assert!(parse(&argv(&["tierstore-mac-check"])).is_err());
    assert!(parse(&argv(&["tierstore-mac-check", "update"])).is_err());
    let nope = argv(&["tierstore-mac-check", "update", "--case", "nope", ROOT]);
    assert!(parse(&nope).is_err());
}
