//! `tierstore-mac-check`: the release's macOS installer package installed and run on a Mac as a
//! farm Mac runs it (komira-ai/tierstore#643). No job runs it yet: it is to run as a black-box
//! test on a farm Mac before the release is set for the farm's Macs, once a farm Mac job may bind
//! loopback sockets and mount NFS, which it may not today.
//!
//! ```text
//! tierstore-mac-check --disposable-host --pkg <release .pkg> --version <X.Y.Z>
//!     --node-file <the farm's Mac node file> --scratch <dir>
//! ```
//!
//! It changes the machine it runs on as hostkeeper changes a farm Mac: it installs the package,
//! writes `/usr/local/tierstore/etc/tierstore.toml` and its key files, and starts the launchd job
//! `tierstore`, which mounts an NFS file system. So it runs as root, on a machine that is thrown
//! away after it, and refuses to start without `--disposable-host`.
//!
//! What it does, in order ([`check`]):
//!
//! 1. The upstream: a loopback S3 service of its own (`objstore_s3::s3::fake`) with one tree in it,
//!    written as a CAS service writes one ([`crate::tree`]).
//! 2. The install, as hostkeeper's `macos-pkg` installer and the package's manifest do it: the
//!    package expanded into a staging directory's `tree/` (`pkgutil --expand-full`), installed
//!    (`installer -allowUntrusted -pkg ... -target /`, which runs its `postinstall`), its job
//!    enabled (`launchctl enable system/tierstore`); the farm's node file, with its upstream, proxy
//!    id, keys and cache budget made the check's ([`node`]); then the release's `update-hook`
//!    steps of a first install, `prepare`, `cutover`, `verify` and `cleanup`, with the params the
//!    manifest gives them ([`hook`]).
//! 3. The node serves: its mount is listed at the mount point and is tierstore's
//!    (`127.0.0.1:/ on <mount point> (nfs ...)`, and nothing else is mounted there), the mount
//!    point's `trees` is a directory, `/readyz` answers 200, and a tree is prepared and mounted on
//!    the mount-provider socket, listed and read through the mount, and released.
//! 4. A config update, as hostkeeper applies a config package: `config-hook prepare` of the staged
//!    file, the file installed, `cutover` (the hand-over to the next image on the new file),
//!    `verify`, `cleanup`; then the node serves again, and its `/metricz` names the digest of the
//!    new file.
//! 5. The mount taken away (`umount -f`), as 0.3.215 lost it after a config update: the node must
//!    mount it again and answer `/readyz` 200, within [`check::BACK_WITHIN`], and serve.
//! 6. Another file system put on the mount point (a disk image): `/readyz` must answer 503 `not
//!    tierstore's mount: ...` while it is there, within [`check::NOTICED_WITHIN`]; once it is
//!    removed, the mount must come back as in 5, and the node serve.
//!
//! Each line it prints is `PASS <step>: ...` or `FAIL <step>: ...`; it exits 0 when every step
//! passed, 1 when one failed (the first failure ends the run: the steps build on each other), 2
//! when its flags are refused or it is not root. A release whose node loses its mount, or answers
//! `/readyz` 200 with no mount of its own, fails 5 or 6.
//!
//! The machine's programs, the node's sockets and the clock are behind [`Mac`], so the tests run
//! the steps against a model of a Mac and a node (`check_tests.rs`); [`real`] is the Mac.

mod check;
mod hook;
mod listing;
#[cfg(test)]
mod model;
mod node;
mod real;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use clap::Parser;

use crate::tree::Tree;
use tierstore_trees_api::provider::v1::Source;

/// The flags of `tierstore-mac-check`.
#[derive(Debug, Parser)]
#[command(
    name = "tierstore-mac-check",
    about = "Installs the release's macOS package on this Mac as hostkeeper does, applies a config update, and checks the node's NFS mount, /readyz and a tree read through the mount"
)]
pub(crate) struct Args {
    /// This machine is thrown away after the check: the check installs the package, starts the
    /// launchd job and mounts, as on a farm Mac.
    #[arg(long)]
    disposable_host: bool,
    /// The release's signed installer package, `tierstore-<X.Y.Z>-macos-arm64.pkg`.
    #[arg(long)]
    pkg: PathBuf,
    /// The release's version, `<major>.<minor>.<patch>`, which its binary must report.
    #[arg(long)]
    version: String,
    /// The farm's node file of a Mac (`crates/tierstore/tests/live_configs/mac-build-node.toml`).
    #[arg(long)]
    node_file: PathBuf,
    /// A directory of the check's own: the staging directories, the params files, the disk
    /// image. Made when it is not there.
    #[arg(long)]
    scratch: PathBuf,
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

/// The Mac the check runs on, and the node it starts there: everything the check does outside
/// its own memory. Each error is a sentence naming what failed.
pub(crate) trait Mac {
    /// Whether the check runs as root.
    fn is_root(&self) -> bool;
    /// Runs `program` with `args` and waits for it.
    fn run(&mut self, program: &str, args: &[&str]) -> Result<Ran, String>;
    /// Writes `bytes` to the file `path` (made, or replaced) with the mode `mode`, making its
    /// parent directories.
    fn write(&mut self, path: &Path, bytes: &[u8], mode: u32) -> Result<(), String>;
    /// The names in the directory `dir`, sorted.
    fn list(&mut self, dir: &Path) -> Result<Vec<String>, String>;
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
    /// Prepare of `source` with the tree `tree` on the provider's socket `socket`. `Err(None)`
    /// is an answer the agent asks again after (`UNAVAILABLE`, or no answer yet); `Err(Some)` a
    /// refusal that fails a job.
    fn prepare(&mut self, socket: &Path, source: &Source, tree: &str) -> Result<(), Asked>;
    /// Mount of `source`: the directory of its tree.
    fn mount(&mut self, socket: &Path, source: &Source) -> Result<PathBuf, Asked>;
    /// Release of `source`.
    fn release(&mut self, socket: &Path, source: &Source) -> Result<(), Asked>;
    /// Lists every directory below `dir` and reads every file, against `tree`.
    fn read_tree(&mut self, tree: &Tree, dir: &Path) -> Result<(), String>;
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

/// The program: the flags, then the check on this Mac.
pub fn main() -> ExitCode {
    let args = match Args::try_parse() {
        Ok(args) => args,
        Err(refused) => {
            let _ = refused.print();
            return ExitCode::from(2);
        }
    };
    let mut out = std::io::stdout();
    match real::RealMac::start() {
        Ok(mut mac) => run(&args, &mut mac, &mut out),
        Err(why) => {
            let _ = writeln!(out, "FAIL upstream: {why}");
            ExitCode::from(1)
        }
    }
}

/// The check of `args` on `mac`, its lines to `out`: the exit status.
pub(crate) fn run(args: &Args, mac: &mut impl Mac, out: &mut impl Write) -> ExitCode {
    if !args.disposable_host {
        let _ = writeln!(
            out,
            "refused: the check installs the package, starts the launchd job tierstore and mounts on this machine; give --disposable-host on a machine that is thrown away after it"
        );
        return ExitCode::from(2);
    }
    let parts: Vec<&str> = args.version.split('.').collect();
    if parts.len() != 3
        || parts
            .iter()
            .any(|part| part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()))
    {
        let _ = writeln!(
            out,
            "refused: --version {:?} is not <major>.<minor>.<patch>",
            args.version
        );
        return ExitCode::from(2);
    }
    if !mac.is_root() {
        let _ = writeln!(
            out,
            "refused: the check runs as root, as hostkeeper runs the hooks"
        );
        return ExitCode::from(2);
    }
    let farm = match std::fs::read_to_string(&args.node_file) {
        Ok(text) => text,
        Err(why) => {
            let _ = writeln!(out, "refused: {}: {why}", args.node_file.display());
            return ExitCode::from(2);
        }
    };
    let plan = check::Plan {
        pkg: args.pkg.clone(),
        version: args.version.clone(),
        farm,
        scratch: args.scratch.clone(),
    };
    match check::check(&plan, mac, out) {
        Ok(()) => ExitCode::SUCCESS,
        Err(()) => ExitCode::from(1),
    }
}

#[cfg(test)]
#[path = "mac/mac_tests.rs"]
mod tests;
