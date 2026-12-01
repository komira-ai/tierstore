//! The verb `install-binary`: the command line to the exit status, the copy of the binary of the
//! release `current` names, and the program of `--run-as`, over a scratch root.

use std::cell::{Cell, RefCell};
use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use super::super::SERVICE_BINARY;
use super::super::machine::testing::{FakeRunner, LIMIT, me, scratch};
use super::{Exec, SystemHost, USAGE, WORD, main, run, selected};

/// The packages of a host, as hostkeeper names them.
pub(super) const PACKAGES: &str = "/var/lib/hostkeeper/packages/tierstore";

pub(super) fn mode(path: &Path, bits: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(bits)).unwrap();
}

/// `absolute` under `root`.
pub(super) fn at(root: &Path, absolute: &str) -> PathBuf {
    root.join(absolute.trim_start_matches('/'))
}

/// The copy the units run, under `root`.
pub(super) fn copy(root: &Path) -> PathBuf {
    at(root, SERVICE_BINARY)
}

/// The words after the program name: `update-hook install-binary` and then `words`.
fn args(words: &[&str]) -> Vec<OsString> {
    ["tierstore", "update-hook", WORD]
        .iter()
        .chain(words)
        .map(OsString::from)
        .collect()
}

pub(super) fn status(code: u8) -> String {
    format!("{:?}", ExitCode::from(code))
}

/// What the verb said and how it ended.
pub(super) struct Ran {
    pub(super) status: String,
    pub(super) err: String,
}

/// Runs the verb over `host`, whose `--run-as` program is handed to `exec`, as the binary in the
/// release `current` names.
fn ran(words: &[&str], host: &SystemHost<'_>, exec: &dyn Fn(Exec) -> io::Error) -> Ran {
    ran_from(
        words,
        host,
        &|| Ok(PathBuf::from(format!("{PACKAGES}/current/bin/tierstore"))),
        exec,
    )
}

/// Runs the verb over `host` as the binary `own` names.
pub(super) fn ran_from(
    words: &[&str],
    host: &SystemHost<'_>,
    own: &dyn Fn() -> io::Result<PathBuf>,
    exec: &dyn Fn(Exec) -> io::Error,
) -> Ran {
    let mut err = Vec::new();
    let status = run(&args(words), &mut err, host, own, exec);
    Ran {
        status: format!("{status:?}"),
        err: String::from_utf8(err).unwrap(),
    }
}

/// A program that must not be executed.
pub(super) fn never(_: Exec) -> io::Error {
    panic!("a program was executed")
}

/// A release of the archive package at `release` under `root`, whose `bin/tierstore` holds
/// `bytes`, with the packages closed to every user but root as hostkeeper closes them.
pub(super) fn archive_release(root: &Path, release: &str, bytes: &str) {
    let bin = at(root, release).join("bin");
    fs::create_dir_all(&bin).unwrap();
    mode(&bin, 0o755);
    fs::write(bin.join("tierstore"), bytes).unwrap();
    mode(&bin.join("tierstore"), 0o755);
    for dir in [
        "var/lib/hostkeeper/packages",
        "var/lib/hostkeeper/packages/tierstore",
    ] {
        mode(&root.join(dir), 0o700);
    }
    mode(&at(root, release), 0o700);
}

/// Points the link `current` of the packages at the directory `version` (a name beside it).
pub(super) fn point_current_at(root: &Path, version: &str) {
    let current = at(root, PACKAGES).join("current");
    let _ = fs::remove_file(&current);
    symlink(version, current).unwrap();
}

fn current() -> String {
    format!("{PACKAGES}/current")
}

/// Asserts that, with `current` pointing at 0.4.0 and then at 0.5.0, the verb puts the binary of
/// the release `current` names at the copy each time, as a file of mode 0755 with nothing beside
/// it but its directory's own, and that the exit status is 0 and nothing is said. Catches a
/// restart that runs the binary of a release the link no longer names.
#[test]
fn the_copy_becomes_the_binary_of_the_release_current_names() {
    let (_guard, root) = scratch("install-verb-current");
    archive_release(&root, &format!("{PACKAGES}/0.4.0"), "binary of 0.4.0");
    archive_release(&root, &format!("{PACKAGES}/0.5.0"), "binary of 0.5.0");
    let runner = FakeRunner::replying(vec![]);
    let host = SystemHost::new(root.clone(), &runner, LIMIT).with_release_owner(me());
    let release = current();

    point_current_at(&root, "0.4.0");
    let first = ran(&["--release", &release], &host, &never);
    assert_eq!(
        (first.status.as_str(), first.err.as_str()),
        (status(0).as_str(), "")
    );
    assert_eq!(fs::read_to_string(copy(&root)).unwrap(), "binary of 0.4.0");

    point_current_at(&root, "0.5.0");
    let second = ran(&["--release", &release], &host, &never);
    assert_eq!(
        (second.status.as_str(), second.err.as_str()),
        (status(0).as_str(), "")
    );
    assert_eq!(fs::read_to_string(copy(&root)).unwrap(), "binary of 0.5.0");
    let names: Vec<_> = fs::read_dir(copy(&root).parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, [OsString::from("tierstore")]);
    assert!(runner.calls().is_empty());
}

/// Asserts that a release of a native package, with nothing at `bin/`, puts nothing: exit 0, no
/// copy and no directory made for one. Catches an install that fails every start of a node run
/// from the Debian or RPM package.
#[test]
fn a_release_of_a_native_package_puts_nothing() {
    let (_guard, root) = scratch("install-verb-native");
    let tree = at(&root, &format!("{PACKAGES}/0.5.0")).join("tree/usr/libexec/tierstore");
    fs::create_dir_all(&tree).unwrap();
    fs::write(tree.join("tierstore"), "native").unwrap();
    point_current_at(&root, "0.5.0");
    let runner = FakeRunner::replying(vec![]);
    let host = SystemHost::new(root.clone(), &runner, LIMIT).with_release_owner(me());
    let done = ran(&["--release", &current()], &host, &never);
    assert_eq!(
        (done.status.as_str(), done.err.as_str()),
        (status(0).as_str(), "")
    );
    assert!(!root.join("usr").exists());
}

/// Asserts that a release binary that others can write, and one that is a link, are refused with
/// exit 1 and the reason on standard error, and that the copy there before is kept. Catches an
/// install of a binary that someone other than root could have replaced.
#[test]
fn a_release_binary_that_is_not_root_s_alone_is_refused_and_the_old_copy_kept() {
    let (_guard, root) = scratch("install-verb-refused");
    archive_release(&root, &format!("{PACKAGES}/0.4.0"), "binary of 0.4.0");
    archive_release(&root, &format!("{PACKAGES}/0.5.0"), "binary of 0.5.0");
    let runner = FakeRunner::replying(vec![]);
    let host = SystemHost::new(root.clone(), &runner, LIMIT).with_release_owner(me());
    point_current_at(&root, "0.4.0");
    assert_eq!(
        ran(&["--release", &current()], &host, &never).status,
        status(0)
    );
    point_current_at(&root, "0.5.0");
    let release = format!("{PACKAGES}/0.5.0");
    let binary = at(&root, &release).join("bin/tierstore");
    let prefix = format!(
        "tierstore update-hook install-binary: host: the binary of {release} cannot be put at {SERVICE_BINARY}"
    );

    mode(&binary, 0o757);
    let writable = ran(&["--release", &current()], &host, &never);
    assert_eq!(writable.status, status(1));
    assert_eq!(
        writable.err,
        format!(
            "{prefix}: {} can be written by a group or others\n",
            binary.display()
        )
    );
    mode(&binary, 0o755);

    fs::remove_file(&binary).unwrap();
    symlink(at(&root, PACKAGES).join("0.4.0/bin/tierstore"), &binary).unwrap();
    let linked = ran(&["--release", &current()], &host, &never);
    assert_eq!(linked.status, status(1));
    assert!(
        linked
            .err
            .starts_with(&format!("{prefix}: {}: ", binary.display())),
        "{}",
        linked.err
    );
    assert_eq!(fs::read_to_string(copy(&root)).unwrap(), "binary of 0.4.0");
}

/// Asserts that a release path that is not there is refused with exit 1 and the reason, and
/// nothing is put.
#[test]
fn a_release_that_cannot_be_read_is_refused() {
    let (_guard, root) = scratch("install-verb-absent");
    let runner = FakeRunner::replying(vec![]);
    let host = SystemHost::new(root.clone(), &runner, LIMIT).with_release_owner(me());
    let done = ran(&["--release", &current()], &host, &never);
    assert_eq!(done.status, status(1));
    assert_eq!(
        done.err,
        format!(
            "tierstore update-hook install-binary: host: the release {PACKAGES}/current cannot be read: No such file or directory (os error 2)\n"
        )
    );
    assert!(!root.join("usr").exists());
}

/// Asserts that a command line the form refuses is exit 2, with the reason and the usage on
/// standard error in these exact words, and that nothing is put or executed.
#[test]
fn a_command_line_the_verb_does_not_take_is_a_usage_error() {
    let (_guard, root) = scratch("install-verb-usage");
    let runner = FakeRunner::replying(vec![]);
    let host = SystemHost::new(root.clone(), &runner, LIMIT).with_release_owner(me());
    for (words, reason) in [
        (vec!["--release"], "--release needs a directory"),
        (
            vec!["--release", "/c", "--run-as", "_tierstore"],
            "--run-as <account> needs `-- <program> [<args>...]` after it",
        ),
        (
            vec!["--release", "/c", "--bogus"],
            "unexpected argument \"--bogus\"",
        ),
    ] {
        let done = ran(&words, &host, &never);
        assert_eq!(done.status, status(2), "{words:?}");
        assert_eq!(
            done.err,
            format!("tierstore update-hook install-binary: {reason}\n{USAGE}\n"),
            "{words:?}"
        );
    }
    assert_eq!(
        USAGE,
        "usage: tierstore update-hook install-binary [--release <dir>] [--run-as <account> -- <program> [<args>...]]"
    );
    assert!(!root.join("usr").exists());
}

/// Asserts that `--run-as` of a process that does not run as root is refused with exit 1 in
/// these exact words before the binary is put or anything is executed.
#[test]
fn run_as_is_refused_unless_the_process_runs_as_root() {
    let (_guard, root) = scratch("install-verb-not-root");
    archive_release(&root, &format!("{PACKAGES}/0.5.0"), "binary of 0.5.0");
    point_current_at(&root, "0.5.0");
    let runner = FakeRunner::replying(vec![]);
    let host = SystemHost::new(root.clone(), &runner, LIMIT)
        .with_release_owner(me())
        .with_hook_user(501);
    let done = ran(
        &[
            "--release",
            &current(),
            "--run-as",
            "_tierstore",
            "--",
            "/p",
        ],
        &host,
        &never,
    );
    assert_eq!(done.status, status(1));
    assert_eq!(
        done.err,
        "tierstore update-hook install-binary: --run-as needs a process that runs as root, and this one runs as user 501\n"
    );
    assert!(!root.join("usr").exists());
}

/// Asserts that, as root, `--run-as` puts the binary and then hands the program to `exec` with
/// the account's user id and primary group id from the password file under the root, the
/// program as given and every argument after the `--`; and that a program that cannot be
/// executed is exit 1 naming it and the cause. Catches a job that runs as the wrong user, or
/// whose arguments are lost or reordered.
#[test]
fn run_as_executes_the_program_as_the_account_s_user_and_group() {
    let (_guard, root) = scratch("install-verb-run-as");
    archive_release(&root, &format!("{PACKAGES}/0.5.0"), "binary of 0.5.0");
    point_current_at(&root, "0.5.0");
    fs::create_dir_all(root.join("etc")).unwrap();
    fs::write(
        root.join("etc/passwd"),
        "svc:x:301:302::/var/empty:/usr/bin/false\n",
    )
    .unwrap();
    let runner = FakeRunner::replying(vec![]);
    let host = SystemHost::new(root.clone(), &runner, LIMIT)
        .with_release_owner(me())
        .with_hook_user(0);
    let handed = RefCell::new(Vec::new());
    let exec = |next: Exec| {
        handed.borrow_mut().push(next);
        io::Error::other("boom")
    };
    let done = ran(
        &[
            "--release",
            &current(),
            "--run-as",
            "svc",
            "--",
            SERVICE_BINARY,
            "--config",
            "/etc/t.toml",
        ],
        &host,
        &exec,
    );
    assert_eq!(done.status, status(1));
    assert_eq!(
        done.err,
        format!(
            "tierstore update-hook install-binary: {SERVICE_BINARY} cannot be executed: boom\n"
        )
    );
    assert_eq!(
        *handed.borrow(),
        [Exec {
            uid: 301,
            gid: 302,
            program: OsString::from(SERVICE_BINARY),
            args: vec![OsString::from("--config"), OsString::from("/etc/t.toml")],
        }]
    );
    assert_eq!(fs::read_to_string(copy(&root)).unwrap(), "binary of 0.5.0");
}

/// Asserts that an account that is not in the password file is exit 1, naming the file and the
/// account, after the binary is in place and with nothing executed.
#[test]
fn run_as_an_account_that_is_not_there_is_refused() {
    let (_guard, root) = scratch("install-verb-no-account");
    archive_release(&root, &format!("{PACKAGES}/0.5.0"), "binary of 0.5.0");
    point_current_at(&root, "0.5.0");
    fs::create_dir_all(root.join("etc")).unwrap();
    fs::write(
        root.join("etc/passwd"),
        "svc:x:301:302::/var/empty:/usr/bin/false\n",
    )
    .unwrap();
    let runner = FakeRunner::replying(vec![]);
    let host = SystemHost::new(root.clone(), &runner, LIMIT)
        .with_release_owner(me())
        .with_hook_user(0);
    let executed = Cell::new(false);
    let exec = |_: Exec| {
        executed.set(true);
        io::Error::other("unreachable")
    };
    let done = ran(
        &["--release", &current(), "--run-as", "ghost", "--", "/p"],
        &host,
        &exec,
    );
    assert_eq!(done.status, status(1));
    assert_eq!(
        done.err,
        format!(
            "tierstore update-hook install-binary: host: {} has no account ghost\n",
            root.join("etc/passwd").display()
        )
    );
    assert!(!executed.get());
    assert_eq!(fs::read_to_string(copy(&root)).unwrap(), "binary of 0.5.0");
}

/// Asserts that the command a program becomes names the program and its arguments, and runs them
/// with the user and group ids it was given: here the process's own, so that it can start
/// without being root, and its exit status is the program's.
#[test]
fn the_command_runs_the_program_with_its_arguments_as_the_ids_it_was_given() {
    let next = Exec {
        uid: me(),
        gid: rustix::process::getegid().as_raw(),
        program: OsString::from("/bin/sh"),
        args: vec![OsString::from("-c"), OsString::from("exit 7")],
    };
    let command = next.command();
    assert_eq!(command.get_program(), "/bin/sh");
    assert_eq!(command.get_args().collect::<Vec<_>>(), ["-c", "exit 7"]);
    let mut command = next.command();
    assert_eq!(command.status().unwrap().code(), Some(7));
}

/// Asserts that the verb is selected by its word after `update-hook` and by no other, and that
/// the binary's entry answers it (a usage error here: an argument it does not take) before it
/// reads a params file.
#[test]
fn the_entry_answers_the_word_and_a_usage_error_is_exit_2() {
    assert!(selected(&args(&[])));
    assert!(!selected(&args(&[])[..2]));
    assert!(!selected(
        &["tierstore", "update-hook", "restore"].map(OsString::from)
    ));
    let mut err = Vec::new();
    let through_verb = main(&args(&["--bogus"]), &mut err);
    assert_eq!(format!("{through_verb:?}"), status(2));
    assert_eq!(
        String::from_utf8(err).unwrap(),
        format!("tierstore update-hook install-binary: unexpected argument \"--bogus\"\n{USAGE}\n")
    );
    let through_entry = super::super::main(&args(&["--bogus"]));
    assert_eq!(format!("{through_entry:?}"), status(2));
}

/// Asserts that the verb on this machine reads the release it is given from the real file system
/// and refuses one that is not there (a path in a scratch directory that was never made), with
/// exit 1 and no write.
#[test]
fn the_verb_on_this_machine_refuses_a_release_that_is_not_there() {
    let (_guard, root) = scratch("install-verb-system");
    let absent = root.join("current");
    let mut err = Vec::new();
    let done = main(&args(&["--release", absent.to_str().unwrap()]), &mut err);
    assert_eq!(format!("{done:?}"), status(1));
    assert_eq!(
        String::from_utf8(err).unwrap(),
        format!(
            "tierstore update-hook install-binary: host: the release {} cannot be read: No such file or directory (os error 2)\n",
            absent.display()
        )
    );
}

/// Asserts that, without `--release`, the verb puts the binary of the release it runs from: run
/// through the link `current` (as the unit runs it, and as a Mac names the program it was started
/// by), the release `current` names; run from a version directory (as Linux names the program of a
/// process, with the link resolved), that version. Catches a start with no `--release` that puts
/// nothing, or the binary of another release.
#[test]
fn without_release_the_verb_puts_the_binary_of_the_release_it_runs_from() {
    let (_guard, root) = scratch("install-verb-own");
    archive_release(&root, &format!("{PACKAGES}/0.4.0"), "binary of 0.4.0");
    archive_release(&root, &format!("{PACKAGES}/0.5.0"), "binary of 0.5.0");
    let runner = FakeRunner::replying(vec![]);
    let host = SystemHost::new(root.clone(), &runner, LIMIT).with_release_owner(me());
    point_current_at(&root, "0.5.0");
    let through_link = ran(&[], &host, &never);
    assert_eq!(
        (through_link.status.as_str(), through_link.err.as_str()),
        (status(0).as_str(), "")
    );
    assert_eq!(fs::read_to_string(copy(&root)).unwrap(), "binary of 0.5.0");
    let version = || Ok(PathBuf::from(format!("{PACKAGES}/0.4.0/bin/tierstore")));
    let resolved = ran_from(&[], &host, &version, &never);
    assert_eq!(
        (resolved.status.as_str(), resolved.err.as_str()),
        (status(0).as_str(), "")
    );
    assert_eq!(fs::read_to_string(copy(&root)).unwrap(), "binary of 0.4.0");
}

/// Asserts that, without `--release`, a program path that cannot be found, or that is not in the
/// `bin` directory of a release, is refused with exit 1 in these exact words, and nothing is put.
#[test]
fn without_release_a_program_that_names_no_release_is_refused() {
    let (_guard, root) = scratch("install-verb-own-refused");
    let runner = FakeRunner::replying(vec![]);
    let host = SystemHost::new(root.clone(), &runner, LIMIT).with_release_owner(me());
    let gone = || Err(io::Error::other("no such program"));
    let unfound = ran_from(&[], &host, &gone, &never);
    assert_eq!(unfound.status, status(1));
    assert_eq!(
        unfound.err,
        "tierstore update-hook install-binary: the release of this binary cannot be told (this \
         process's program): no such program\n"
    );
    let top = || Ok(PathBuf::from("/tierstore"));
    let loose = ran_from(&[], &host, &top, &never);
    assert_eq!(loose.status, status(1));
    assert_eq!(
        loose.err,
        "tierstore update-hook install-binary: the release of this binary cannot be told \
         (/tierstore): it is not in the bin directory of a release\n"
    );
    assert!(!root.join("usr").exists());
}
