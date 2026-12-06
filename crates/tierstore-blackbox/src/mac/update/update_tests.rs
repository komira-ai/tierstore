//! The update check's flags, the inputs they name, what it refuses to run on, and its status.

use super::*;
use crate::mac::update::model::{
    CANDIDATE, CANDIDATE_PKG, Hook, MANIFEST, Model, PREVIOUS, PREVIOUS_PKG, ROOT, V0_3_203,
    V0_3_244,
};
use crate::mac::update::plist::step_plist;

fn args(argv: &[&str]) -> UpdateArgs {
    let argv = std::iter::once("tierstore-mac-check update").chain(argv.iter().copied());
    UpdateArgs::try_parse_from(argv).unwrap()
}

/// The status and the lines of a run of `args` on `host`.
fn ran(args: &UpdateArgs, host: &mut Model) -> (ExitCode, String) {
    let mut out = Vec::new();
    let status = run(args, host, &mut out);
    (status, String::from_utf8(out).unwrap())
}

/// Asserts the flags: the root is the one argument, the cases and the three inputs have none by
/// default and take what is given, and a missing root, a case that is none, and a second argument
/// are refused.
#[test]
fn the_flags_name_the_root_the_cases_and_the_inputs() {
    let given = args(&[ROOT]);
    assert_eq!(given.root, PathBuf::from(ROOT));
    assert!(given.cases.is_empty());
    assert_eq!(
        (given.previous_pkg, given.candidate_pkg, given.manifest),
        (None, None, None)
    );

    let given = args(&[
        "--case",
        "two-process",
        "--case",
        "switched",
        "--previous-pkg",
        "/a/previous.pkg",
        "--candidate-pkg",
        "/a/candidate.pkg",
        "--manifest",
        "/a/manifest.json",
        ROOT,
    ]);
    assert_eq!(given.cases, [Case::TwoProcess, Case::Switched]);
    assert_eq!(given.previous_pkg, Some(PathBuf::from("/a/previous.pkg")));
    assert_eq!(given.candidate_pkg, Some(PathBuf::from("/a/candidate.pkg")));
    assert_eq!(given.manifest, Some(PathBuf::from("/a/manifest.json")));

    let name = "tierstore-mac-check update";
    assert!(UpdateArgs::try_parse_from([name]).is_err());
    assert!(UpdateArgs::try_parse_from([name, "--case", "nope", ROOT]).is_err());
    assert!(UpdateArgs::try_parse_from([name, ROOT, "/other"]).is_err());
}

/// Asserts that an input is the file the flag names, or else the file of the same name below the
/// root's `update` directory.
#[test]
fn an_input_is_its_flag_or_the_file_below_the_root() {
    assert_eq!(
        input(None, Path::new(ROOT), "previous.pkg"),
        PathBuf::from(PREVIOUS_PKG)
    );
    let given = PathBuf::from("/elsewhere/x.pkg");
    assert_eq!(input(Some(&given), Path::new(ROOT), "previous.pkg"), given);
}

/// Asserts that the inputs of a root with no flag are the three files below it, the manifest as
/// parsed, and every case in order; and that the flags change each of them.
#[test]
fn the_inputs_are_read_from_the_flags_or_the_root() {
    let mut model = Model::fixed();
    let read = Inputs::read(&args(&[ROOT]), &mut model).unwrap();
    assert_eq!(read.previous, PathBuf::from(PREVIOUS_PKG));
    assert_eq!(read.candidate, PathBuf::from(CANDIDATE_PKG));
    assert_eq!(read.manifest, Manifest::parse(V0_3_244).unwrap());
    assert_eq!(read.cases, Case::ALL);

    let mut model = Model::fixed();
    model.add_pkg("/x/before.pkg", PREVIOUS);
    model.add_pkg("/x/after.pkg", CANDIDATE);
    model.files.insert(
        PathBuf::from("/x/hook.json"),
        (V0_3_203.as_bytes().to_vec(), 0o644),
    );
    let given = args(&[
        "--case",
        "forced-rollback",
        "--previous-pkg",
        "/x/before.pkg",
        "--candidate-pkg",
        "/x/after.pkg",
        "--manifest",
        "/x/hook.json",
        ROOT,
    ]);
    let read = Inputs::read(&given, &mut model).unwrap();
    assert_eq!(read.previous, PathBuf::from("/x/before.pkg"));
    assert_eq!(read.candidate, PathBuf::from("/x/after.pkg"));
    assert_eq!(read.manifest, Manifest::parse(V0_3_203).unwrap());
    assert_eq!(read.cases, [Case::ForcedRollback]);
}

/// Asserts that each thing the check must not run on is refused with status 2, its exact line and
/// nothing installed: a root that is not absolute, an account that is not root, a package or the
/// manifest that is not there, a manifest that is not UTF-8, not JSON, or has no hook command, a
/// `launchctl` that cannot say whether `tierstore` is loaded, a `tierstore` that is loaded, a
/// `tierstore-fs` that is loaded, and each file a node leaves (which the check would remove).
#[test]
fn what_the_check_must_not_run_on_is_refused() {
    let refused = |mut model: Model, argv: &[&str], said: &str| {
        let (status, out) = ran(&args(argv), &mut model);
        assert_eq!(status, ExitCode::from(2), "{said}");
        assert_eq!(out, format!("refused: {said}\n"));
        assert!(model.ran_of(INSTALLER).is_empty(), "{said}");
    };
    refused(
        Model::fixed(),
        &["blackbox-root"],
        "the root blackbox-root is not an absolute path",
    );
    let mut model = Model::fixed();
    model.ids = (502, 20);
    refused(
        model,
        &[ROOT],
        "the update check runs as root, as hostkeeper's daemon does; this account is uid 502",
    );
    for path in [PREVIOUS_PKG, CANDIDATE_PKG, MANIFEST] {
        let mut model = Model::fixed();
        model.files.remove(Path::new(path));
        refused(
            model,
            &[ROOT],
            &format!("{path}: No such file or directory (os error 2)"),
        );
    }
    let mut model = Model::fixed();
    model
        .files
        .insert(PathBuf::from(MANIFEST), (vec![0xff, 0xfe], 0o644));
    refused(
        model,
        &[ROOT],
        &format!(
            "{MANIFEST} is not a hostkeeper manifest: invalid utf-8 sequence of 1 bytes from index 0"
        ),
    );
    for (text, why) in [
        ("oops", "not a JSON value at byte 0"),
        ("{}", "hook.command is missing"),
    ] {
        let mut model = Model::fixed();
        model.set_manifest(text);
        refused(
            model,
            &[ROOT],
            &format!("{MANIFEST} is not a hostkeeper manifest: {why}"),
        );
    }
    let mut model = Model::fixed();
    model.fail("/bin/launchctl print", "boom\n");
    refused(
        model,
        &[ROOT],
        "/bin/launchctl print system/tierstore exited Some(1): boom",
    );

    let mut model = Model::fixed();
    model.boot();
    let (status, out) = ran(&args(&[ROOT]), &mut model);
    assert_eq!(status, ExitCode::from(2));
    assert_eq!(
        out,
        "refused: system/tierstore is loaded: this check installs tierstore and takes its job, so it runs only on a Mac whose tierstore is not in service\n"
    );
    // Refused before anything is installed: the model's own boot of the node runs no command.
    assert!(model.ran_of(INSTALLER).is_empty());

    let mut model = Model::fixed();
    let plist = step_plist(
        FS_LABEL,
        &["/usr/bin/false".to_owned()],
        Path::new("/dev/null"),
        Path::new("/dev/null"),
    );
    model
        .write(Path::new(FS_PLIST), plist.as_bytes(), 0o644)
        .unwrap();
    model
        .run(launchctl::LAUNCHCTL, &["bootstrap", "system", FS_PLIST])
        .unwrap();
    refused(
        model,
        &[ROOT],
        "system/tierstore-fs is loaded: this check boots it out, so it runs only on a Mac whose tierstore is not in service",
    );

    for path in [
        "/var/lib/tierstore-hook",
        FS_PLIST,
        NODE_FILE,
        "/usr/local/tierstore/cache/build-cas",
        OUT_LOG,
        ERR_LOG,
        "/usr/local/tierstore/etc/access.key",
        "/usr/local/tierstore/etc/daemons.key",
        "/usr/local/tierstore/etc/upstream.key",
    ] {
        let mut model = Model::fixed();
        model.write(Path::new(path), b"x", 0o600).unwrap();
        refused(
            model,
            &[ROOT],
            &format!(
                "{path} is there: it is a node's, or was left by a run of this check that did not end, and this check removes it, so it runs only on a Mac where it is not"
            ),
        );
    }
}

/// Asserts that cases run in the order they are named, one after the other from a clean Mac, and
/// that a run whose cases all passed exits 0.
#[test]
fn the_cases_run_in_the_order_named_and_pass_with_status_0() {
    let mut model = Model::fixed();
    let argv = ["--case", "two-process", "--case", "switched", ROOT];
    let (status, out) = ran(&args(&argv), &mut model);
    assert_eq!(status, ExitCode::SUCCESS);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 19, "{out}");
    assert!(lines.iter().all(|line| line.starts_with("PASS ")), "{out}");
    assert!(lines[0].starts_with("PASS two-process/setup: "), "{out}");
    assert!(lines[5].starts_with("PASS two-process/teardown: "), "{out}");
    assert!(lines[6].starts_with("PASS switched/setup: "), "{out}");
    assert!(lines[18].starts_with("PASS switched/teardown: "), "{out}");
}

/// Asserts that a run in which a case failed exits 1 and still runs the case after it: the failed
/// case's lines (its failure, the node's log, its teardown) come first, then the next case's.
#[test]
fn a_failed_case_makes_the_status_1_and_the_next_case_still_runs() {
    let mut model = Model::new(Hook::BootsFsJob);
    model.set_manifest(V0_3_203);
    let argv = ["--case", "switched", "--case", "two-process", ROOT];
    let (status, out) = ran(&args(&argv), &mut model);
    assert_eq!(status, ExitCode::from(1));
    let lines: Vec<&str> = out.lines().collect();
    let at = |prefix: &str| {
        lines
            .iter()
            .position(|line| line.starts_with(prefix))
            .unwrap()
    };
    assert!(at("FAIL switched/cutover: ") < at("PASS switched/teardown: "));
    assert!(at("PASS switched/teardown: ") < at("PASS two-process/setup: "));
    assert!(
        lines
            .last()
            .unwrap()
            .starts_with("PASS two-process/teardown: ")
    );
    assert!(
        !lines
            .iter()
            .any(|line| line.starts_with("FAIL two-process/")),
        "{out}"
    );
}
