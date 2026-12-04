//! `tierstore-mac-check update`: the update of tierstore on a Mac, as hostkeeper's daemon does it,
//! checked from outside (komira-ai/tierstore#643; the update hook's defects of 0.3.203, 0.3.212
//! and 0.3.224). It is a second mode of the program of the Mac check ([`super`]):
//!
//! ```text
//! tierstore-mac-check update [--case <name>]... [--previous-pkg <path>] [--candidate-pkg <path>] \
//!     [--manifest <path>] <root>
//! ```
//!
//! The check plays hostkeeper on a whole Mac, as root, on a Mac whose own tierstore is not in
//! service. The previous release is installed through its own `.pkg` (`installer -pkg ... -target
//! /`), the node file and its keys are written at the paths a farm Mac has, and the job
//! `tierstore` is booted in with `launchctl bootstrap system`. The candidate release's hook then
//! runs its steps, `prepare`, `cutover`, `verify`, `cleanup` (and `rollback` after a step that
//! failed or deferred), with the command, the params and the bounds of the candidate's manifest
//! ([`steps`]). Each step is a transient job of the system domain, as the daemon runs one, so that
//! the step has launchd's privacy grants (no Full Disk Access of its own) and no others, and the
//! hook meets the Mac as it meets it in production.
//!
//! Real launchd, the real installer and the real kernel NFS client are the third parties; nothing
//! of ours but tierstore runs. While each step runs, an observer ([`watch`]) asks `/readyz` and
//! reads a file of a tree through the mount at every look, so a job that reads through the mount
//! sees no gap.
//!
//! Every case ([`cases`]) starts from a clean Mac (the previous release, a fresh node file) and
//! ends with a teardown: the jobs booted out and the files of the node and of the check removed;
//! the installed package, the account `_tierstore` and the directories the package made stay. Its
//! lines are `PASS <case>/<step>: ...` or `FAIL <case>/<step>: ...`; a failure ends the case,
//! followed by the last lines of the node's standard error (`LOG ...`), and the next case runs. The
//! status is 0 when every case passed, 1 when a case failed, and 2 when the check is refused: a
//! root that is not absolute, a run that is not root, an input that is not there or is no
//! manifest, a `tierstore` or `tierstore-fs` job already loaded in the system domain, or a file of
//! a node (its file, keys, cache, logs, the old layout's plist, the hook's state) already on the
//! Mac, which the check would remove ([`setup::node_paths`]).
//!
//! The machine is behind [`Host`], so the tests run the cases against a model of a Mac with launchd,
//! an installer and a node (`model.rs`), which is each of the releases the incidents name by a
//! switch; [`real`] is the Mac.

mod cases;
mod json;
mod launchctl;
mod manifest;
#[cfg(test)]
mod model;
mod node;
mod plist;
mod real;
mod run;
mod setup;
mod steps;
mod watch;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;

use super::{Asked, Ran};
use crate::tree::Tree;
use cases::Case;
use launchctl::Printed;
use manifest::Manifest;
use tierstore_trees_api::provider::v1::Source;

/// The job of the package, and its plist.
pub(crate) const LABEL: &str = "tierstore";
pub(crate) const MAIN_PLIST: &str = "/Library/LaunchDaemons/tierstore.plist";

/// The job of the two-process layout, and the plist the check lays down for it where a case needs
/// one.
pub(crate) const FS_LABEL: &str = "tierstore-fs";
pub(crate) const FS_PLIST: &str = "/Library/LaunchDaemons/tierstore-fs.plist";

/// The node file, which the package does not install, and the node's standard error.
pub(crate) const NODE_FILE: &str = "/usr/local/tierstore/etc/tierstore.toml";
pub(crate) const ERR_LOG: &str = "/usr/local/tierstore/log/tierstore.err.log";
pub(crate) const OUT_LOG: &str = "/usr/local/tierstore/log/tierstore.out.log";

/// The directory of the update hook's state (`STATE_DIR` of its `mod.rs`) and the check's own:
/// its params file and the releases it stages.
pub(crate) const HOOK_STATE: &str = "/var/lib/tierstore-hook";
pub(crate) const CHECK_STATE: &str = "/var/lib/tierstore-mac-check";

/// The directory below which each step's job has its plist and its output files.
pub(crate) const STEP_DIR: &str = "/var/run/tierstore-mac-check";

/// The mount point of the `fs` interface.
pub(crate) const MOUNT: &str = "/private/var/tierstore/fs";

/// The node's S3 front, which the hook asks `/readyz` and `/metricz` of.
pub(crate) const FRONT: &str = "127.0.0.1:9300";

/// The binary of a release below the root of its payload.
pub(crate) const PAYLOAD_BINARY: &str = "Library/Application Support/tierstore/bin/tierstore";

/// The agent of the check's sources: a name no agent of jobscheduler has.
pub(crate) const AGENT: &str = "tierstore-mac-check";

/// The programs of the Mac the check runs.
pub(crate) const INSTALLER: &str = "/usr/sbin/installer";
pub(crate) const PKGUTIL: &str = "/usr/sbin/pkgutil";
pub(crate) const CP: &str = "/bin/cp";
pub(crate) const CHOWN: &str = "/usr/sbin/chown";
pub(crate) const CHMOD: &str = "/bin/chmod";
pub(crate) const KILL: &str = "/bin/kill";
pub(crate) const TAIL: &str = "/usr/bin/tail";
pub(crate) const MOUNT_LISTING: &str = "/sbin/mount";
pub(crate) const UMOUNT: &str = "/sbin/umount";

/// The look of a state the check waits for, and of a step's job.
pub(crate) const LOOK_EVERY: Duration = Duration::from_secs(1);

/// The bound on the node's `/readyz` 200 and mount after its job was booted in.
pub(crate) const READY_WITHIN: Duration = Duration::from_secs(180);

/// The bound on a tree's Prepare and Mount, asked again as the agent asks (its 120 s budget).
pub(crate) const TREE_WITHIN: Duration = Duration::from_secs(120);

/// The bound on the read of a whole tree through the mount.
pub(crate) const READ_TREE_WITHIN: Duration = Duration::from_secs(600);

/// The lines of the node's standard error a failed case prints.
pub(crate) const LOG_LINES: usize = 20;

/// The flags of `tierstore-mac-check update`.
#[derive(Debug, Parser)]
#[command(
    name = "tierstore-mac-check update",
    about = "Plays hostkeeper on a Mac whose tierstore is not in service: installs the previous release's .pkg, boots its job in, runs the candidate release's update-hook steps as system-domain launchd jobs, and checks the node through each of them"
)]
pub(crate) struct UpdateArgs {
    /// A case to run, as many as wanted; none: every case, in order.
    #[arg(long = "case", value_name = "NAME", value_enum)]
    pub cases: Vec<Case>,
    /// The `.pkg` of the release before the candidate; default `<root>/update/previous.pkg`.
    #[arg(long, value_name = "PATH")]
    pub previous_pkg: Option<PathBuf>,
    /// The `.pkg` of the candidate release; default `<root>/update/candidate.pkg`.
    #[arg(long, value_name = "PATH")]
    pub candidate_pkg: Option<PathBuf>,
    /// The hostkeeper manifest of the candidate's `.pkg`; default `<root>/update/manifest.json`.
    #[arg(long, value_name = "PATH")]
    pub manifest: Option<PathBuf>,
    /// The root the black-box runner put the files onto: the three defaults are below it.
    pub root: PathBuf,
}

/// The Mac the update check runs on: everything it does outside its own memory. Each error is a
/// sentence naming what failed.
pub(crate) trait Host {
    /// The effective user and group of the check.
    fn ids(&self) -> (u32, u32);
    /// Runs `program` with `args` and waits for it.
    fn run(&mut self, program: &str, args: &[&str]) -> Result<Ran, String>;
    /// Writes `bytes` to the file `path` (made, or replaced) with the mode `mode`, making its
    /// parent directories.
    fn write(&mut self, path: &Path, bytes: &[u8], mode: u32) -> Result<(), String>;
    /// The bytes of the file `path`.
    fn read(&mut self, path: &Path) -> Result<Vec<u8>, String>;
    /// The size of the file `path` in bytes.
    fn size(&mut self, path: &Path) -> Result<u64, String>;
    /// Removes `path` and what is below it; a path that is not there is removed.
    fn remove(&mut self, path: &Path) -> Result<(), String>;
    /// Makes the directory `dir` and its parents.
    fn make_dir(&mut self, dir: &Path) -> Result<(), String>;
    /// Whether `path` is a directory (followed through a link); with no answer within `within`,
    /// it is none.
    fn is_dir(&mut self, path: &Path, within: Duration) -> bool;
    /// The loopback address of the upstream, `127.0.0.1:<port>`.
    fn upstream(&self) -> String;
    /// Stores `bytes` at `key` of `bucket` in the upstream.
    fn put(&mut self, bucket: &str, key: &str, bytes: &[u8]) -> Result<(), String>;
    /// `GET <path>` of the HTTP service at `address`: the status and the body, with no answer
    /// within `within` an error.
    fn get(&mut self, address: &str, path: &str, within: Duration)
    -> Result<(u16, String), String>;
    /// Prepare of `source` with the tree `tree` on the provider's socket `socket`.
    fn prepare(&mut self, socket: &Path, source: &Source, tree: &str) -> Result<(), Asked>;
    /// Mount of `source`: the directory of its tree.
    fn mount(&mut self, socket: &Path, source: &Source) -> Result<PathBuf, Asked>;
    /// Release of `source`.
    fn release(&mut self, socket: &Path, source: &Source) -> Result<(), Asked>;
    /// Lists every directory below `dir` and reads every file, against `tree`, with no answer
    /// within `within` an error.
    fn read_tree(&mut self, tree: &Arc<Tree>, dir: &Path, within: Duration) -> Result<(), String>;
    /// Reads file `n` of `tree` (counted round and round) at `dir`, a mount of it, with no answer
    /// within `within` an error: why it was not read, or what it read that is not the tree's.
    fn read_one(
        &mut self,
        tree: &Arc<Tree>,
        n: usize,
        dir: &Path,
        within: Duration,
    ) -> Result<(), String>;
    /// The time since the check began.
    fn now(&self) -> Duration;
    /// Waits `span`.
    fn pause(&mut self, span: Duration);
}

/// What the check runs with: the inputs, read and held to what the check needs of them.
pub(crate) struct Inputs {
    /// The `.pkg` of the release before the candidate.
    pub previous: PathBuf,
    /// The `.pkg` of the candidate.
    pub candidate: PathBuf,
    /// The candidate's manifest.
    pub manifest: Manifest,
    /// The cases to run, in order.
    pub cases: Vec<Case>,
}

/// The input a flag names, or the file `name` of `<root>/update`.
fn input(given: Option<&PathBuf>, root: &Path, name: &str) -> PathBuf {
    given
        .cloned()
        .unwrap_or_else(|| root.join("update").join(name))
}

impl Inputs {
    /// The inputs `args` name.
    ///
    /// # Errors
    /// Why the check is refused: the sentence after `refused: `.
    fn read(args: &UpdateArgs, host: &mut impl Host) -> Result<Self, String> {
        if !args.root.is_absolute() {
            return Err(format!(
                "the root {} is not an absolute path",
                args.root.display()
            ));
        }
        let uid = host.ids().0;
        if uid != 0 {
            return Err(format!(
                "the update check runs as root, as hostkeeper's daemon does; this account is uid {uid}"
            ));
        }
        let previous = input(args.previous_pkg.as_ref(), &args.root, "previous.pkg");
        let candidate = input(args.candidate_pkg.as_ref(), &args.root, "candidate.pkg");
        let manifest = input(args.manifest.as_ref(), &args.root, "manifest.json");
        host.size(&previous)?;
        host.size(&candidate)?;
        let bytes = host.read(&manifest)?;
        let manifest = String::from_utf8(bytes)
            .map_err(|why| why.to_string())
            .and_then(|text| Manifest::parse(&text))
            .map_err(|why| format!("{} is not a hostkeeper manifest: {why}", manifest.display()))?;
        if launchctl::print(host, LABEL)? != Printed::NotLoaded {
            return Err(format!(
                "system/{LABEL} is loaded: this check installs tierstore and takes its job, so it runs only on a Mac whose tierstore is not in service"
            ));
        }
        if launchctl::print(host, FS_LABEL)? != Printed::NotLoaded {
            return Err(format!(
                "system/{FS_LABEL} is loaded: this check boots it out, so it runs only on a Mac whose tierstore is not in service"
            ));
        }
        for path in setup::node_paths(&host.upstream())? {
            if host.size(&path).is_ok() {
                return Err(format!(
                    "{} is there: it is a node's, or was left by a run of this check that did not end, and this check removes it, so it runs only on a Mac where it is not",
                    path.display()
                ));
            }
        }
        let cases = if args.cases.is_empty() {
            Case::ALL.to_vec()
        } else {
            args.cases.clone()
        };
        Ok(Self {
            previous,
            candidate,
            manifest,
            cases,
        })
    }
}

/// The update check of `args` on `host`, its lines to `out`: the exit status.
pub(crate) fn run(args: &UpdateArgs, host: &mut impl Host, out: &mut impl Write) -> ExitCode {
    let inputs = match Inputs::read(args, host) {
        Ok(inputs) => inputs,
        Err(why) => {
            let _ = writeln!(out, "refused: {why}");
            return ExitCode::from(2);
        }
    };
    let mut failed = false;
    for case in &inputs.cases {
        failed |= cases::run(*case, &inputs, host, out).is_err();
    }
    if failed {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

#[cfg(test)]
#[path = "update/update_tests.rs"]
mod tests;
