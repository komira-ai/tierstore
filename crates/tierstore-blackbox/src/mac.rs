//! `tierstore-mac-check`: the release's macOS build started and checked on a Mac as the black-box
//! test of a farm Mac runs it (komira-ai/tierstore#643), before the release is set for the farm's
//! Macs. It is the driver of `//crates/tierstore-blackbox:released_macos_arm64`: buildrules'
//! runner puts the release's macOS tarball (`tierstore`) and this program's own archive
//! (`tierstore-mac-check/tierstore-mac-check`) onto a fresh root in the job's directory and runs
//!
//! ```text
//! tierstore-mac-check <root>
//! ```
//!
//! as the job's account, a fresh account that is not root, with loopback, Unix sockets and mounts
//! below the job's directory (`access = ["loopback", "mount"]`) and nothing else of the machine.
//!
//! What it does, in order ([`check`]):
//!
//! 1. The upstream: a loopback S3 service of its own (`objstore_s3::s3::fake`) with one tree in it,
//!    written as a CAS service writes one ([`crate::tree`]).
//! 2. The start: the farm's Mac node file (compiled in, `tests/live_configs/mac-build-node.toml`
//!    of the `tierstore` crate) with every path it names moved below `<root>/n` and its upstream,
//!    proxy id, accounts and cache budget made the check's ([`node`]), its key files written, and
//!    `<root>/tierstore --config <file>` started directly, as the launchd job starts it on a farm
//!    Mac; the node must print its start line, mount its NFS export at its mount point and answer
//!    `/readyz` 200.
//! 3. The node serves: its mount is listed at the mount point and is tierstore's
//!    (`127.0.0.1:/ on <mount point> (nfs ...)`, and nothing else is mounted there), the mount
//!    point's `trees` is a directory, `/readyz` answers 200, and a tree is prepared and mounted on
//!    the mount-provider socket, listed and read through the mount, and released.
//! 4. A config update, as `tierstore config-hook cutover` applies one to the process on a Mac: the
//!    new file at the node's `--config` path, then `SIGUSR2` (the hand-over to the next image of
//!    the program); the node must go on running and its `/metricz` name the digest of the new file;
//!    then it serves again.
//! 5. A config update under load: twenty trees mounted and read by eight readers through an
//!    upstream that holds each answer, then `SIGUSR2`; tierstore's mount must be listed and no
//!    read fail at every look until each reader read every tree again; then it serves.
//! 6. The mount taken away (`umount -f`) while readers read, as 0.3.215 lost it after a config
//!    update, and its mount point held by a file: `/readyz` must say `not mounted: ...` within
//!    [`check::NOTICED_WITHIN`] and stay not 200; once the directory is back the node must mount
//!    it again and answer `/readyz` 200, within [`check::BACK_WITHIN`], the readers read again,
//!    and the node serve.
//! 7. Another file system put on the mount point (the `trees` directory of the node's own NFS
//!    export, `127.0.0.1:/trees`, mounted with `mount_nfs` on the port the node records in its
//!    runtime directory: a farm Mac job may mount an NFS export of the loopback address below its
//!    directory, and may not make a disk image): `/readyz` must answer 503 `not tierstore's
//!    mount: ...` while it is there, within [`check::NOTICED_WITHIN`]; once it is unmounted, the
//!    mount must come back as in 6, and the node serve.
//! 8. The mount taken away (`umount -f`) while the node holds more than 10240 descriptors, the
//!    number from which macOS refuses to start a program with one (the check holds 10,400 idle
//!    connections to its S3 front, and `/metricz`'s `process_open_fds` must count more than
//!    10240): the node must mount it again and answer `/readyz` 200 within
//!    [`check::BACK_WITHIN`], and a tree be read through it, while they are held.
//! 9. The stop: `SIGTERM`; the node must end with status 0 within [`check::STOP_WITHIN`] and
//!    leave nothing mounted at its mount point.
//! 10. A start whose mount cannot be made: a second node whose mount point is a directory of
//!     root's; it must print its start line, answer `/readyz` 503 `not mounted: <point> (<why>)`
//!     at each of three minutes of looks with the process still running, and stop with status 0.
//!
//! Steps 5, 6 and 10 are in `mac/lifecycle.rs`, step 8 in `mac/descriptors.rs`. Step 8 is
//! skipped, with a line that says why, where the check's limit of descriptors leaves no room for
//! the connections it holds, as on a farm Mac, which holds each job to its share of the host's
//! open-file table.
//!
//! Each line it prints is `PASS <step>: ...` or `FAIL <step>: ...`, or `SKIP <step>: <why>` for
//! step 8 skipped; the first failure ends the run (the steps build on each other), followed by the
//! last lines of the node's standard error (`LOG ...`: a farm job leaves no file to read), and the
//! node is stopped. It exits 0 when every step passed or was skipped, 1 when one failed, 2 when
//! its argument is refused or it runs as root (the farm's account is not, and a root run would
//! check another thing).
//!
//! The machine's programs, the node's process and sockets, and the clock are behind [`Mac`], so the
//! tests run the steps against a model of a Mac and a node (`check_tests.rs`); [`real`] is the Mac.
//!
//! The program has a second mode, `tierstore-mac-check update [--case <name>]... <root>`: the
//! update of tierstore on a Mac, as hostkeeper's daemon does it, checked from outside
//! (komira-ai/tierstore#643; [`update`]). It runs as root on a Mac whose own tierstore is not in
//! service, installs the previous release through its `.pkg`, boots the `tierstore` job in, and
//! runs the candidate release's update-hook steps as launchd jobs of the system domain.

mod check;
mod listing;
#[cfg(test)]
mod model;
mod node;
mod real;
mod update;

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use clap::Parser;

use crate::tree::Tree;
use tierstore_trees_api::provider::v1::Source;

/// The farm's Mac node file, as the `tierstore` crate commits it.
pub(crate) const FARM: &str =
    include_str!("../../tierstore/tests/live_configs/mac-build-node.toml");

/// The flags of `tierstore-mac-check`.
#[derive(Debug, Parser)]
#[command(
    name = "tierstore-mac-check",
    about = "Starts the release's macOS tierstore below <root> as this account, applies a config update, and checks the node's NFS mount, /readyz and a tree read through the mount. With `update` as its first argument it is the update check instead (`tierstore-mac-check update --help`)"
)]
pub(crate) struct Args {
    /// The root the black-box runner put the packages onto: the release's `tierstore` is
    /// `<root>/tierstore`, and the node's files go below `<root>/n`.
    root: PathBuf,
}

/// What one program the check ran said.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Ran {
    /// Its exit status; `None` when a signal ended it.
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl Ran {
    /// Whether it exited 0.
    pub(crate) fn ok(&self) -> bool {
        self.code == Some(0)
    }
}

/// How the node's process ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Exit {
    /// It exited with this status.
    Code(i32),
    /// This signal ended it.
    Signal(i32),
}

impl std::fmt::Display for Exit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Code(code) => write!(f, "exited {code}"),
            Self::Signal(signal) => write!(f, "ended by signal {signal}"),
        }
    }
}

/// A signal the check sends the node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Signal {
    /// The hand-over to the next image of the program, on the new file (a config update).
    Usr2,
    /// Stop.
    Term,
    /// Stop now: the end of a run that failed, when `SIGTERM` was not enough.
    Kill,
}

/// The node's start line and where it serves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Started {
    /// The first line of its standard output with a `listen=` word.
    pub line: String,
    /// That word's address: the S3 front (`/readyz`, `/metricz`).
    pub front: String,
    /// The process id of the node: the check starts it once, and nothing starts it again.
    pub pid: u32,
}

/// What the readers of [`Mac::start_readers`] read so far: one pass of a reader is every tree it
/// was given read once, listed and every byte checked.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Reads {
    /// Per reader, the passes it ended.
    pub passes: Vec<u64>,
    /// Per reader, the passes it ended since its last one that failed.
    pub clean: Vec<u64>,
    /// The passes that failed, of every reader.
    pub failed: u64,
    /// What the first pass that failed met.
    pub first_failure: Option<String>,
}

impl Reads {
    /// Whether every reader ended at least `more` passes since `before` and its last one was
    /// whole: with `more` at least 2, the last began after `before` was taken.
    pub(crate) fn again_since(&self, before: &Self, more: u64) -> bool {
        !self.passes.is_empty()
            && self.passes.iter().enumerate().all(|(n, passes)| {
                let was = before.passes.get(n).copied().unwrap_or(0);
                *passes >= was + more && self.clean.get(n).is_some_and(|clean| *clean > 0)
            })
    }

    /// The passes every reader ended, in all.
    pub(crate) fn total(&self) -> u64 {
        self.passes.iter().sum()
    }
}

/// The Mac the check runs on, and the node it starts there: everything the check does outside
/// its own memory. Each error is a sentence naming what failed.
pub(crate) trait Mac {
    /// The effective user and group of the check.
    fn ids(&self) -> (u32, u32);
    /// Runs `program` with `args` and waits for it.
    fn run(&mut self, program: &str, args: &[&str]) -> Result<Ran, String>;
    /// Writes `bytes` to the file `path` (made, or replaced) with the mode `mode`, making its
    /// parent directories.
    fn write(&mut self, path: &Path, bytes: &[u8], mode: u32) -> Result<(), String>;
    /// Makes the directory `dir` and its parents.
    fn make_dir(&mut self, dir: &Path) -> Result<(), String>;
    /// Whether `path` is a directory (followed through a link).
    fn is_dir(&mut self, path: &Path) -> bool;
    /// `path` with its links resolved, or `path` when it cannot be resolved.
    fn resolve(&mut self, path: &Path) -> PathBuf;
    /// The loopback address of the upstream, `127.0.0.1:<port>`.
    fn upstream(&self) -> String;
    /// Stores `bytes` at `key` of `bucket` in the upstream.
    fn put(&mut self, bucket: &str, key: &str, bytes: &[u8]) -> Result<(), String>;
    /// `GET <path>` of the HTTP service at `address`: the status and the body.
    fn get(&mut self, address: &str, path: &str) -> Result<(u16, String), String>;
    /// Starts the node, `program` with `args`, its standard output and error copied to
    /// `<logs>/tierstore.out` and `.err`: its start line, waited for at most `within`.
    fn start(
        &mut self,
        program: &Path,
        args: &[&str],
        logs: &Path,
        within: Duration,
    ) -> Result<Started, String>;
    /// Sends `signal` to the node.
    fn signal(&mut self, signal: Signal) -> Result<(), String>;
    /// How the node ended, or `None` while it runs.
    fn ended(&mut self) -> Option<Exit>;
    /// The last `lines` lines of the file `path`; none when it cannot be read.
    fn tail(&mut self, path: &Path, lines: usize) -> Vec<String>;
    /// Prepare of `source` with the tree `tree` on the provider's socket `socket`.
    /// [`Asked::Again`] is an answer the agent asks again after (`UNAVAILABLE`, or no answer yet);
    /// [`Asked::Refused`] a refusal that fails a job.
    fn prepare(&mut self, socket: &Path, source: &Source, tree: &str) -> Result<(), Asked>;
    /// Mount of `source`: the directory of its tree.
    fn mount(&mut self, socket: &Path, source: &Source) -> Result<PathBuf, Asked>;
    /// Release of `source`: [`Asked::Again`] and [`Asked::Refused`] as for a Prepare.
    fn release(&mut self, socket: &Path, source: &Source) -> Result<(), Asked>;
    /// Lists every directory below `dir` and reads every file, against `tree`.
    fn read_tree(&mut self, tree: &Tree, dir: &Path) -> Result<(), String>;
    /// From now on the upstream holds each of its answers `delay` before it gives it (zero: none):
    /// every fill of the node is slow.
    fn slow_upstream(&mut self, delay: Duration);
    /// Starts `readers` readers, each of which reads every tree of `trees` (a tree and the
    /// directory it is mounted at) again and again, as [`Mac::read_tree`] reads one, until
    /// [`Mac::stop_readers`]; readers started before are stopped.
    fn start_readers(&mut self, trees: &[(Tree, PathBuf)], readers: usize);
    /// What the readers read so far; nothing when none were started.
    fn reads(&mut self) -> Reads;
    /// Stops the readers, each at the end of the pass it is in (none is waited for: a read of a
    /// mount whose server does not answer may never end): what they read.
    fn stop_readers(&mut self) -> Reads;
    /// Opens `count` connections to the TCP service at `address` and holds them, idle, until
    /// [`Mac::let_go_connections`]: each at a descriptor of the check's numbered 10240 or more, so
    /// that the descriptors the check starts its own programs with stay below it. Connections
    /// held before are let go first.
    fn hold_connections(&mut self, address: &str, count: usize) -> Result<(), String>;
    /// Closes the connections [`Mac::hold_connections`] holds.
    fn let_go_connections(&mut self);
    /// The most descriptors the check may hold: its soft limit, which it raised as far as its
    /// hard limit lets it when it began; `None` when there is no limit.
    fn descriptors(&self) -> Option<u64>;
    /// The time since the check began.
    fn now(&self) -> Duration;
    /// Waits `span`.
    fn pause(&mut self, span: Duration);
}

/// Why a call on the provider's socket did not succeed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Asked {
    /// Not now: `UNAVAILABLE`, or no answer within the call's bound. The agent asks again.
    Again(String),
    /// A refusal that fails a job.
    Refused(String),
}

impl std::fmt::Display for Asked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Again(why) => write!(f, "not now ({why})"),
            Self::Refused(why) => write!(f, "refused ({why})"),
        }
    }
}

/// What the command line asks for.
#[derive(Debug)]
pub(crate) enum Mode {
    /// The check of the release's build, started below the root as the job's account.
    Check(Args),
    /// The update check, as root on a whole Mac.
    Update(update::UpdateArgs),
}

/// The mode `argv` (the program's name, then its arguments) asks for: `update` as the first
/// argument is the update check, and anything else is the check of the release.
///
/// # Errors
/// What clap refuses: the text it prints, and that is status 2.
pub(crate) fn parse(argv: &[OsString]) -> Result<Mode, clap::Error> {
    if argv.get(1).is_some_and(|first| first == "update") {
        let name = OsString::from("tierstore-mac-check update");
        let rest = std::iter::once(name).chain(argv[2..].iter().cloned());
        update::UpdateArgs::try_parse_from(rest).map(Mode::Update)
    } else {
        Args::try_parse_from(argv).map(Mode::Check)
    }
}

/// The program: the arguments, then the check on this Mac.
pub fn main() -> ExitCode {
    let argv: Vec<OsString> = std::env::args_os().collect();
    let mode = match parse(&argv) {
        Ok(mode) => mode,
        Err(refused) => {
            let _ = refused.print();
            return ExitCode::from(2);
        }
    };
    let mut out = std::io::stdout();
    match real::RealMac::start() {
        Ok(mut mac) => match mode {
            Mode::Check(args) => run(&args, &mut mac, &mut out),
            Mode::Update(args) => update::run(&args, &mut mac, &mut out),
        },
        Err(why) => {
            let _ = writeln!(out, "FAIL upstream: {why}");
            ExitCode::from(1)
        }
    }
}

/// The check of `args` on `mac`, its lines to `out`: the exit status.
pub(crate) fn run(args: &Args, mac: &mut impl Mac, out: &mut impl Write) -> ExitCode {
    if !args.root.is_absolute() {
        let _ = writeln!(
            out,
            "refused: the root {} is not an absolute path",
            args.root.display()
        );
        return ExitCode::from(2);
    }
    if mac.ids().0 == 0 {
        let _ = writeln!(
            out,
            "refused: the check runs as the black-box job's account, which is not root"
        );
        return ExitCode::from(2);
    }
    match check::check(&args.root, FARM, mac, out) {
        Ok(()) => ExitCode::SUCCESS,
        Err(()) => ExitCode::from(1),
    }
}

#[cfg(test)]
#[path = "mac/mac_tests.rs"]
mod tests;
