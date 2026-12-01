//! `tierstore update-hook install-binary [--release <dir>] [--run-as <account> -- <program> <args>...]`:
//! what a start of the service does before it runs, with no hook step.
//!
//! The units of the archive package run [`SERVICE_BINARY`](super::SERVICE_BINARY), a copy of the binary of the release
//! `current` names (hostkeeper keeps the release closed to every user but root). The hook puts
//! that copy in place before it starts an instance, but a start the hook does not drive (a
//! restart after a crash, a boot, a force of hostkeeper) must run the binary `current` names all
//! the same. So the unit template's `ExecStartPre` runs this verb as root, and it puts the
//! binary of a release at [`SERVICE_BINARY`](super::SERVICE_BINARY): the one `--release` names, or, without it, the
//! release whose `bin/tierstore` runs the verb (the unit runs it through `current`, so that is the
//! release `current` names when the start begins; hostkeeper's lint takes a package path in a
//! unit's command only below `current`, never `current` itself as an argument). The link
//! `current`, or a version directory, is resolved to the directory it names, and the binary is checked and copied as the
//! hook copies it ([`Host::install_binary`]: root's, not writable by a group or others, no links,
//! renamed over the old copy so that a running instance keeps what it runs). A release of a native
//! package, with nothing at `bin/tierstore`, has no binary to put. The verb takes no params file,
//! opens no record and takes no lock of the record: the hook holds that lock while `cutover`
//! starts a unit, whose `ExecStartPre` runs this.
//!
//! A job of launchd has no `ExecStartPre`. With `--run-as <account> -- <program> <args>...` the
//! verb, once the binary is in place, looks the account up in the directory service (`dscl`;
//! `etc/passwd` on Linux) and executes the program as that account's user and primary group,
//! dropping the groups of root, in the same process: the pid stays, so launchd's job is the
//! program. It refuses unless it runs as root.
//!
//! Exit status 0: the binary is in place (and nothing else was asked). 1: the reason is on
//! standard error (a refused release, an unreadable link, a missing account, a program that
//! cannot be executed); a start that failed, which the service manager starts again. 2: the
//! command line was refused, with the usage.

use std::ffi::OsString;
use std::io::{self, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::Duration;

use super::args::{InstallBinary, RunAs};
use super::machine::{SystemHost, SystemRunner};
use super::ports::{Host, PortError};

/// The word after the verb that selects this form: `update-hook install-binary`.
pub(super) const WORD: &str = "install-binary";

/// The longest the look-up of an account in the directory service may take.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(10);

/// What the command line looks like, printed after a refusal of it.
const USAGE: &str = "usage: tierstore update-hook install-binary [--release <dir>] \
[--run-as <account> -- <program> [<args>...]]";

/// Whether `args` (the program name and the verb first) ask for this form.
pub(super) fn selected(args: &[OsString]) -> bool {
    args.get(2).is_some_and(|word| word == WORD)
}

/// Why the verb did not do what it was asked.
#[derive(Debug, thiserror::Error)]
enum Refused {
    #[error("--run-as needs a process that runs as root, and this one runs as user {0}")]
    NotRoot(u32),
    #[error("{0}")]
    Host(#[from] PortError),
    #[error("{program} cannot be executed: {error}")]
    Exec { program: String, error: io::Error },
    #[error("the release of this binary cannot be told ({path}): {why}")]
    Own { path: String, why: String },
}

/// The release directory of the binary at `exe`: the directory above its `bin`, as a release of
/// the archive package lays it out (`<release>/bin/tierstore`).
fn release_of(exe: io::Result<PathBuf>) -> Result<PathBuf, Refused> {
    let exe = exe.map_err(|error| Refused::Own {
        path: "this process's program".to_owned(),
        why: error.to_string(),
    })?;
    exe.parent()
        .and_then(Path::parent)
        .filter(|release| !release.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .ok_or_else(|| Refused::Own {
            path: exe.display().to_string(),
            why: "it is not in the bin directory of a release".to_owned(),
        })
}

/// A program to execute as a user and a group, in place of this process.
#[derive(Debug, PartialEq, Eq)]
struct Exec {
    uid: u32,
    gid: u32,
    program: OsString,
    args: Vec<OsString>,
}

impl Exec {
    /// The command that runs the program with the user id and primary group id of the account.
    /// A process that runs as root and sets a user id also drops its supplementary groups.
    fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command.args(&self.args).uid(self.uid).gid(self.gid);
        command
    }

    /// Executes the program in place of this process; only a failure returns.
    fn exec(self) -> io::Error {
        self.command().exec()
    }
}

/// Puts the binary and works out what to execute: nothing when no program was asked for. `own`
/// is the path of the binary that runs the verb, asked only when no `--release` was given.
fn put(
    parsed: InstallBinary,
    host: &SystemHost<'_>,
    own: &dyn Fn() -> io::Result<PathBuf>,
) -> Result<Option<Exec>, Refused> {
    if parsed.run_as.is_some() && host.hook_user() != 0 {
        return Err(Refused::NotRoot(host.hook_user()));
    }
    let named = match parsed.release {
        Some(release) => release,
        None => release_of(own())?,
    };
    let release = host.version_dir(&named)?;
    host.install_binary(&release)?;
    let Some(RunAs {
        account,
        program,
        args,
    }) = parsed.run_as
    else {
        return Ok(None);
    };
    let (uid, gid) = host.account_ids(&account)?;
    Ok(Some(Exec {
        uid,
        gid,
        program,
        args,
    }))
}

/// Runs the verb on `args` (the program name and the verb first) over `host`: what it says goes
/// to `err`. `own` is the path of the binary that runs the verb (`std::env::current_exe`). `exec`
/// executes the program of `--run-as` and returns only when that failed.
fn run(
    args: &[OsString],
    err: &mut dyn Write,
    host: &SystemHost<'_>,
    own: &dyn Fn() -> io::Result<PathBuf>,
    exec: &dyn Fn(Exec) -> io::Error,
) -> ExitCode {
    let parsed = match InstallBinary::parse(args.iter().skip(3).cloned()) {
        Ok(parsed) => parsed,
        Err(usage) => {
            let _ = writeln!(err, "tierstore update-hook {WORD}: {usage}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let failed = match put(parsed, host, own) {
        Ok(None) => return ExitCode::SUCCESS,
        Ok(Some(next)) => {
            let program = next.program.to_string_lossy().into_owned();
            Refused::Exec {
                program,
                error: exec(next),
            }
        }
        Err(refused) => refused,
    };
    let _ = writeln!(err, "tierstore update-hook {WORD}: {failed}");
    ExitCode::from(1)
}

/// The verb as the binary runs it, on this machine.
pub(super) fn main(args: &[OsString], err: &mut dyn Write) -> ExitCode {
    let runner = SystemRunner;
    let host = SystemHost::new(PathBuf::from("/"), &runner, LOOKUP_TIMEOUT);
    #[cfg(target_os = "macos")]
    let host = host.with_directory_service();
    run(args, err, &host, &std::env::current_exe, &Exec::exec)
}

#[cfg(test)]
#[path = "install_binary_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "install_binary_unit_tests.rs"]
mod unit_tests;
