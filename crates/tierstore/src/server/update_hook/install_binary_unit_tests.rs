//! The start of the units as they are written: the install step of the Linux template and the
//! program of the Mac job, word for word from the files the package ships, run through the verb
//! over a scratch root. Each start is one with no hook step: only `current` moves between them, as
//! a hostkeeper force or a switch the hook never followed moves it.

use std::cell::RefCell;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::PathBuf;

use super::super::SERVICE_BINARY;
use super::super::machine::testing::{FakeRunner, LIMIT, me, scratch};
use super::tests::{PACKAGES, archive_release, copy, never, point_current_at, ran_from, status};
use super::{Exec, SystemHost, WORD};

/// The template of the archive package's Linux units.
const UNIT: &str = include_str!("../../../../../packaging/hostkeeper/units/tierstore@.service");

/// The archive package's launchd job.
const PLIST: &str = include_str!("../../../../../packaging/hostkeeper/units/tierstore.plist");

/// The words of each `key=` line of the unit's `[Service]` section, its continuation lines
/// joined, with the prefix of the command (`+`, `-` and the like) as its own first word.
fn commands(key: &str) -> Vec<Vec<String>> {
    let joined = UNIT.replace("\\\n", " ");
    joined
        .lines()
        .filter_map(|line| line.strip_prefix(&format!("{key}=")))
        .map(|value| {
            let (prefix, command) = value.split_at(value.find('/').unwrap_or(0));
            let mut words = vec![prefix.to_owned()];
            words.extend(command.split_whitespace().map(str::to_owned));
            words
        })
        .collect()
}

/// The strings of the plist's `ProgramArguments`, in order.
fn program_arguments() -> Vec<String> {
    let (_, after) = PLIST.split_once("<key>ProgramArguments</key>").unwrap();
    let (array, _) = after.split_once("</array>").unwrap();
    array
        .split("<string>")
        .skip(1)
        .map(|item| item.split_once("</string>").unwrap().0.to_owned())
        .collect()
}

/// The verb's words of a command (after the program, `update-hook` and the verb), checked to be
/// the verb's.
fn verb_words(command: &[String]) -> Vec<&str> {
    assert_eq!(&command[1..3], ["update-hook", WORD], "{command:?}");
    command[3..].iter().map(String::as_str).collect()
}

/// Asserts that the template's first start step is the root install step from `current`, and
/// that running its words as they stand puts the binary of the release `current` names at the copy
/// the unit's `ExecStart=` runs: 0.4.0 at one start, and 0.5.0 at the next start after `current`
/// moved to 0.5.0 with no hook step, the old copy replaced. Catches a unit whose restart runs the
/// copy a hook step left, or whose install step names the release some other way than through the
/// release it is run from.
#[test]
fn the_units_install_step_puts_currents_binary_at_the_copy_its_start_runs_at_every_start() {
    let (_guard, root) = scratch("install-verb-unit");
    archive_release(&root, &format!("{PACKAGES}/0.4.0"), "binary of 0.4.0");
    archive_release(&root, &format!("{PACKAGES}/0.5.0"), "binary of 0.5.0");
    let runner = FakeRunner::replying(vec![]);
    let host = SystemHost::new(root.clone(), &runner, LIMIT).with_release_owner(me());
    let pre = commands("ExecStartPre");
    let install = &pre[0];
    assert_eq!(
        install[0], "+",
        "the install step runs as root: {install:?}"
    );
    let program = PathBuf::from(&install[1]);
    assert_eq!(
        program,
        PathBuf::from(format!("{PACKAGES}/current/bin/tierstore"))
    );
    let words = verb_words(&install[1..]);
    let serving = &commands("ExecStart")[0];
    assert_eq!(serving[1], SERVICE_BINARY);
    let own = || -> io::Result<PathBuf> { Ok(program.clone()) };

    for version in ["0.4.0", "0.5.0"] {
        point_current_at(&root, version);
        let started = ran_from(&words, &host, &own, &never);
        assert_eq!(
            (started.status.as_str(), started.err.as_str()),
            (status(0).as_str(), ""),
            "{version}"
        );
        assert_eq!(
            fs::read_to_string(copy(&root)).unwrap(),
            format!("binary of {version}")
        );
    }
    assert!(runner.calls().is_empty());
}

/// Asserts that the Mac job's program, run with its arguments as the plist gives them and as
/// root, puts the binary of the release `current` names at the copy, then hands the program after
/// `--` (the copy, with the configuration the job serves) to be executed as `_tierstore`'s user and
/// primary group, at each start, `current` having moved between them with no hook step; and that
/// a program that cannot be executed ends the job with exit 1, naming it. Catches a job that
/// starts the copy a hook step left, serves as root, or loses its configuration on the way.
#[test]
fn the_jobs_program_puts_currents_binary_in_place_and_executes_the_copy_as_the_account() {
    let (_guard, root) = scratch("install-verb-plist");
    archive_release(&root, &format!("{PACKAGES}/0.4.0"), "binary of 0.4.0");
    archive_release(&root, &format!("{PACKAGES}/0.5.0"), "binary of 0.5.0");
    fs::create_dir_all(root.join("etc")).unwrap();
    fs::write(
        root.join("etc/passwd"),
        "_tierstore:*:271:272::/var/empty:/usr/bin/false\n",
    )
    .unwrap();
    let runner = FakeRunner::replying(vec![]);
    let host = SystemHost::new(root.clone(), &runner, LIMIT)
        .with_release_owner(me())
        .with_hook_user(0);
    let arguments = program_arguments();
    assert_eq!(arguments[0], format!("{PACKAGES}/current/bin/tierstore"));
    let words = verb_words(&arguments);
    let own = || -> io::Result<PathBuf> { Ok(PathBuf::from(&arguments[0])) };

    for version in ["0.4.0", "0.5.0"] {
        point_current_at(&root, version);
        let handed = RefCell::new(Vec::new());
        let exec = |next: Exec| {
            handed.borrow_mut().push(next);
            io::Error::other("no such file")
        };
        let started = ran_from(&words, &host, &own, &exec);
        assert_eq!(started.status, status(1), "{version}");
        assert_eq!(
            started.err,
            format!(
                "tierstore update-hook install-binary: {SERVICE_BINARY} cannot be executed: no \
                 such file\n"
            )
        );
        assert_eq!(
            *handed.borrow(),
            [Exec {
                uid: 271,
                gid: 272,
                program: OsString::from(SERVICE_BINARY),
                args: vec![
                    OsString::from("--config"),
                    OsString::from("/usr/local/tierstore/etc/tierstore.toml"),
                ],
            }]
        );
        assert_eq!(
            fs::read_to_string(copy(&root)).unwrap(),
            format!("binary of {version}")
        );
    }
}
