//! The commands of an example: each run in the work directory with an environment the runner
//! builds, never the caller's.
//!
//! The environment of a command is `PATH` (the directories the run names first, then the caller's,
//! or the system's default search path when the caller has none, so that the client and the tools
//! it calls are found), `HOME` (`${work}/home`), `TMPDIR` (the
//! run's temporary directory, `${work}/tmp` unless the caller names another) and `LC_ALL=C`, then
//! the example's `[env]`, then its step's `env`. So a setting of the caller's (an `AWS_PROFILE`, a
//! configuration file in its home directory) reaches no client.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};

use crate::error::{Error, invalid_at, io_at};
use crate::spec::{Client, Command, SPEC_FILE, expand};

/// The step name of the closing commands, in errors and in their log's name.
pub const CLEANUP: &str = "cleanup";

/// What the commands of a run share.
pub struct Runner<'a> {
    /// The work directory: every command runs in it.
    pub work: &'a Path,
    /// The directory of the example, for errors that name its spec.
    pub example: &'a Path,
    /// The values `${name}` stands for.
    pub vars: &'a BTreeMap<String, String>,
    /// The environment of every command: the runner's own and the example's `[env]`, expanded.
    pub env: BTreeMap<String, OsString>,
    /// The directory of the logs, one for each step.
    pub logs: PathBuf,
}

impl<'a> Runner<'a> {
    /// The runner of the commands of an example whose `[env]` is `env`, with `path` as their
    /// `PATH` ([`command_path`]) and `tmp` as their `TMPDIR`.
    ///
    /// # Errors
    /// A value of `env` names an unknown value of the run.
    pub fn new(
        work: &'a Path,
        tmp: &Path,
        example: &'a Path,
        vars: &'a BTreeMap<String, String>,
        path: OsString,
        env: &BTreeMap<String, String>,
    ) -> Result<Self, Error> {
        let mut base = BTreeMap::new();
        base.insert("PATH".to_owned(), path);
        base.insert("HOME".to_owned(), work.join("home").into_os_string());
        base.insert("TMPDIR".to_owned(), tmp.as_os_str().to_owned());
        base.insert("LC_ALL".to_owned(), OsString::from("C"));
        let logs = work.join("logs");
        let mut runner = Self {
            work,
            example,
            vars,
            env: base,
            logs,
        };
        runner.env = runner.with(env)?;
        Ok(runner)
    }

    /// The environment of the runner with `more` on top, expanded.
    ///
    /// # Errors
    /// A value names an unknown value of the run.
    pub fn with(
        &self,
        more: &BTreeMap<String, String>,
    ) -> Result<BTreeMap<String, OsString>, Error> {
        let mut env = self.env.clone();
        for (name, value) in more {
            let value =
                expand(value, self.vars).map_err(invalid_at(&self.example.join(SPEC_FILE)))?;
            env.insert(name.clone(), OsString::from(value));
        }
        Ok(env)
    }

    /// Runs `command` of `step` with `env`. Its standard error, and its standard output unless it
    /// names a file of its own, are added to the step's log.
    ///
    /// # Errors
    /// An argument names an unknown value, the program cannot be started, a file cannot be
    /// opened, or the command ends with a status other than 0.
    pub fn run(
        &self,
        step: &str,
        command: &Command,
        env: &BTreeMap<String, OsString>,
    ) -> Result<(), Error> {
        let spec = self.example.join(SPEC_FILE);
        let argv: Vec<String> = command
            .argv
            .iter()
            .map(|word| expand(word, self.vars))
            .collect::<Result<_, _>>()
            .map_err(invalid_at(&spec))?;
        let log = self.logs.join(format!("{step}.log"));
        let errors = append(&log)?;
        let out = match &command.stdout {
            Some(file) => {
                let path = self.work.join(file);
                File::create(&path).map_err(io_at(&path))?
            }
            None => append(&log)?,
        };
        // Every argv has a program (`Example::check`).
        let program = &argv[0];
        let status = Process::new(program)
            .args(&argv[1..])
            .env_clear()
            .envs(env)
            .current_dir(self.work)
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(errors)
            .status()
            .map_err(|source| Error::Spawn {
                step: step.to_owned(),
                program: program.clone(),
                source,
            })?;
        if status.success() {
            return Ok(());
        }
        Err(Error::Command {
            step: step.to_owned(),
            command: argv.join(" "),
            status: status.to_string(),
            log,
        })
    }

    /// Checks that the client is installed and prints the version the example pins, run as a
    /// command is but with the runner's environment alone.
    ///
    /// # Errors
    /// The client cannot be started, or prints another first line.
    pub fn check_client(&self, client: &Client) -> Result<(), Error> {
        let output = Process::new(&client.program)
            .args(&client.version_args)
            .env_clear()
            .envs(&self.env)
            .current_dir(self.work)
            .stdin(Stdio::null())
            .output()
            .map_err(|source| Error::ClientMissing {
                program: client.program.clone(),
                source,
            })?;
        let text = String::from_utf8_lossy(&output.stdout);
        let found = text.lines().next().unwrap_or_default().trim();
        if found == client.version {
            return Ok(());
        }
        Err(Error::ClientVersion {
            program: client.program.clone(),
            expected: client.version.clone(),
            found: found.to_owned(),
        })
    }

    /// Runs the closing commands, each whatever the one before did; a failure is written to the
    /// log of the closing commands and does not end the run.
    pub fn cleanup(&self, commands: &[Command]) {
        let log = self.logs.join(format!("{CLEANUP}.log"));
        for command in commands {
            if let Err(error) = self.run(CLEANUP, command, &self.env) {
                let line = format!("{error}\n");
                let _ = append(&log).and_then(|mut file| {
                    use std::io::Write as _;
                    file.write_all(line.as_bytes()).map_err(io_at(&log))
                });
            }
        }
    }
}

/// The `PATH` of the commands: the directories `first`, then `caller` (the runner's own `PATH`)
/// as it is. With `first` empty it is `caller`.
///
/// # Errors
/// A directory of `first` holds the separator of a `PATH` (`:`), so no `PATH` can name it.
pub fn command_path(first: &[PathBuf], caller: Option<OsString>) -> Result<OsString, Error> {
    let mut parts: Vec<OsString> = Vec::new();
    for dir in first {
        if std::env::join_paths([dir]).is_err() {
            return Err(Error::Invalid {
                file: dir.clone(),
                why: "a directory to search first holds the separator of a PATH".to_owned(),
            });
        }
        parts.push(dir.clone().into_os_string());
    }
    parts.extend(caller.filter(|caller| !caller.is_empty()));
    let mut path = OsString::new();
    for (i, part) in parts.iter().enumerate() {
        if i > 0 {
            path.push(":");
        }
        path.push(part);
    }
    Ok(path)
}

/// The directory of the program `program` as a command run in `work` with the search path `path`
/// starts it: for a name with a `/`, the directory of that path (taken from `work` when it is
/// relative; whether the file is there is not looked at, and `/` has none); for a bare name, the
/// first directory of `path` (each taken from `work` when it is relative, an empty one being
/// `work` itself, and no `path` being one empty directory) that holds a file of that name with an
/// execute bit, and `None` when no directory holds one. The runner gives it as `${client_dir}`,
/// so that a command can name a file the client's installation keeps beside it (DuckDB's httpfs
/// extension, in examples/duckdb-dashboards).
#[must_use]
pub fn program_dir(program: &str, path: Option<&OsStr>, work: &Path) -> Option<PathBuf> {
    if program.contains('/') {
        return work.join(program).parent().map(Path::to_path_buf);
    }
    let dirs = std::env::split_paths(path.unwrap_or_default());
    dirs.map(|dir| work.join(dir)).find(|dir| {
        let found = std::fs::metadata(dir.join(program));
        found.is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    })
}

/// The search path a program with no `PATH` gets from the system, as `execvp` searches it then
/// (macOS's `_PATH_DEFPATH`; glibc's default holds the same two directories).
pub const DEFAULT_PATH: &str = "/usr/bin:/bin";

/// The runner's search path from its `PATH`, `var`: that value as it is, or [`DEFAULT_PATH`] when
/// it is unset or empty. A farm Mac's job is started with no `PATH`; a command given only the
/// directories searched first would then not find the system's own tools (`make` in
/// examples/build-cache), which the system would find for the runner itself.
#[must_use]
pub fn runner_path(var: Option<OsString>) -> OsString {
    var.filter(|path| !path.is_empty())
        .unwrap_or_else(|| OsString::from(DEFAULT_PATH))
}

/// The search path of the runner ([`runner_path`]), which the commands are given so that they
/// find the client and the system's tools.
#[expect(
    clippy::disallowed_methods,
    reason = "PATH is where the system looks for the example's client and its tools; it configures nothing of the runner, and is all of the caller's environment a command gets"
)]
pub(crate) fn search_path() -> OsString {
    runner_path(std::env::var_os("PATH"))
}

/// `path` opened to add to its end, made if it is not there.
fn append(path: &Path) -> Result<File, Error> {
    let opened = OpenOptions::new().create(true).append(true).open(path);
    opened.map_err(io_at(path))
}
