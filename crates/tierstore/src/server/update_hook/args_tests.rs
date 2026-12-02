//! The command line of the hook.

use std::ffi::OsString;
use std::path::Path;

use super::args::{InstallBinary, RunAs};
use super::{ArgsError, Invocation, Step};

fn parse(words: &[&str]) -> Result<Invocation, ArgsError> {
    Invocation::parse(words.iter().map(OsString::from))
}

fn install(words: &[&str]) -> Result<InstallBinary, ArgsError> {
    InstallBinary::parse(words.iter().map(OsString::from))
}

/// Asserts that every step is read from its own word and printed as it, that the steps are the
/// seven of the contract in order, and that a word that is none of them is named in the refusal.
/// It would catch a step added to the enum and not to the parser, which hostkeeper would then see
/// as `unknown step`.
#[test]
fn every_step_is_read_from_its_word() {
    let words: Vec<&str> = Step::ALL.iter().map(|step| step.name()).collect();
    assert_eq!(
        words,
        [
            "prepare",
            "cutover",
            "verify",
            "rollback",
            "cleanup",
            "uninstall",
            "restore"
        ]
    );
    for step in Step::ALL {
        assert_eq!(step.name().parse::<Step>().unwrap(), step);
        assert_eq!(step.to_string(), step.name());
    }
    assert_eq!(
        "cutover!".parse::<Step>(),
        Err(ArgsError::UnknownStep("cutover!".to_owned()))
    );
    assert_eq!(
        "Prepare".parse::<Step>(),
        Err(ArgsError::UnknownStep("Prepare".to_owned()))
    );
}

/// Asserts that `prepare` takes the staged release and the params file in either order, and that
/// the artifact is the staged release as given.
#[test]
fn prepare_takes_the_staged_release_and_the_params_file() {
    let prepare = parse(&["prepare", "/releases/new", "--params", "/p.toml"]).unwrap();
    assert_eq!(prepare.step, Step::Prepare);
    assert_eq!(
        prepare.artifact.as_deref(),
        Some(Path::new("/releases/new"))
    );
    assert_eq!(prepare.params, Path::new("/p.toml"));
    let flag_first = parse(&["prepare", "--params", "/p.toml", "/releases/new"]).unwrap();
    assert_eq!(flag_first, prepare);
}

/// Asserts that every step but `prepare`, the boot step `restore` included, takes the params
/// file and no artifact. It would catch a boot step that needs no params file when hostkeeper
/// always writes one, or an artifact taken by a step that has none.
#[test]
fn the_other_steps_take_only_the_params_file() {
    for step in Step::ALL.into_iter().filter(|step| *step != Step::Prepare) {
        let invocation = parse(&[step.name(), "--params", "/p.toml"]).unwrap();
        assert_eq!(invocation.step, step);
        assert_eq!(invocation.artifact, None);
        assert_eq!(invocation.params, Path::new("/p.toml"));
    }
}

/// Asserts each refusal of a command line, with its words. It would catch a hook that runs a
/// step on a command line hostkeeper did not mean, such as a second artifact, an artifact on a
/// step that has none, or `--params` given twice.
#[test]
fn a_wrong_command_line_is_refused() {
    let cases: [(&[&str], ArgsError, &str); 10] = [
        (&[], ArgsError::MissingStep, "no step given"),
        (
            &["bounce", "--params", "p"],
            ArgsError::UnknownStep("bounce".into()),
            "unknown step \"bounce\"",
        ),
        (
            &["prepare", "--params", "p"],
            ArgsError::MissingArtifact,
            "prepare needs the staged release directory",
        ),
        (
            &["prepare", "/a", "/b", "--params", "p"],
            ArgsError::Unexpected("/b".into()),
            "unexpected argument \"/b\"",
        ),
        (
            &["verify", "/a", "--params", "p"],
            ArgsError::Unexpected("/a".into()),
            "unexpected argument \"/a\"",
        ),
        (
            &["verify", "--params"],
            ArgsError::MissingParamsFile,
            "--params needs a file",
        ),
        (
            &["verify", "--params", "a", "--params", "b"],
            ArgsError::DuplicateParams,
            "--params given twice",
        ),
        (
            &["verify"],
            ArgsError::MissingParams,
            "--params <file> is required",
        ),
        (
            &["restore"],
            ArgsError::MissingParams,
            "--params <file> is required",
        ),
        (
            &["prepare", "/a"],
            ArgsError::MissingParams,
            "--params <file> is required",
        ),
    ];
    for (words, why, text) in cases {
        let got = parse(words);
        assert_eq!(got, Err(why), "{words:?}");
        assert_eq!(got.unwrap_err().to_string(), text, "{words:?}");
    }
}

/// Asserts that `install-binary` with only `--release` names the release directory and asks for no
/// program, and that with no argument it names no release (the verb's own is used) and no program.
#[test]
fn install_binary_takes_the_release_directory() {
    let parsed = install(&["--release", "/packages/tierstore/current"]).unwrap();
    assert_eq!(
        parsed.release.as_deref(),
        Some(Path::new("/packages/tierstore/current"))
    );
    assert_eq!(parsed.run_as, None);
    let own = install(&[]).unwrap();
    assert_eq!((own.release, own.run_as), (None, None));
}

/// Asserts that `--run-as <account> -- <program> <args>...` names the account, the program and
/// every word after the `--` as the program's arguments, flags of the program (even `--release`
/// and a second `--`) included, in either order of the two flags.
#[test]
fn install_binary_run_as_takes_the_program_and_all_it_is_given() {
    let expected = RunAs {
        account: "_tierstore".to_owned(),
        program: OsString::from("/usr/local/libexec/tierstore/tierstore"),
        args: ["--config", "/etc/t.toml", "--release", "--"]
            .map(OsString::from)
            .to_vec(),
    };
    let release_first = install(&[
        "--release",
        "/cur",
        "--run-as",
        "_tierstore",
        "--",
        "/usr/local/libexec/tierstore/tierstore",
        "--config",
        "/etc/t.toml",
        "--release",
        "--",
    ])
    .unwrap();
    assert_eq!(release_first.release.as_deref(), Some(Path::new("/cur")));
    assert_eq!(release_first.run_as, Some(expected.clone()));
    let release_last = install(&[
        "--run-as",
        "_tierstore",
        "--release",
        "/cur",
        "--",
        "/usr/local/libexec/tierstore/tierstore",
        "--config",
        "/etc/t.toml",
        "--release",
        "--",
    ])
    .unwrap();
    assert_eq!(release_last, release_first);
}

/// Asserts the refusals of the command line of `install-binary` and their exact words: a
/// `--release` with no directory or given twice, a `--run-as` with no account,
/// given twice, or with no `--` and program after it, a `--` that follows no `--run-as`, and
/// any other argument.
#[test]
fn install_binary_refuses_a_command_line_that_is_not_its_form() {
    let refused = |words: &[&str]| install(words).unwrap_err();
    let cases: [(&[&str], &str); 7] = [
        (&["--release"], "--release needs a directory"),
        (
            &["--release", "/a", "--release", "/b"],
            "--release given twice",
        ),
        (
            &["--release", "/a", "--run-as"],
            "--run-as needs an account",
        ),
        (
            &["--release", "/a", "--run-as", "x", "--run-as", "y"],
            "--run-as given twice",
        ),
        (
            &["--release", "/a", "--run-as", "x"],
            "--run-as <account> needs `-- <program> [<args>...]` after it",
        ),
        (
            &["--release", "/a", "--run-as", "x", "--"],
            "--run-as <account> needs `-- <program> [<args>...]` after it",
        ),
        (&["--release", "/a", "--"], "unexpected argument \"--\""),
    ];
    for (words, message) in cases {
        assert_eq!(refused(words).to_string(), message, "{words:?}");
    }
    assert_eq!(
        refused(&["--release", "/a", "--bogus"]),
        ArgsError::Unexpected(OsString::from("--bogus"))
    );
    assert_eq!(
        refused(&["--release", "/a", "/b"]).to_string(),
        "unexpected argument \"/b\""
    );
}
