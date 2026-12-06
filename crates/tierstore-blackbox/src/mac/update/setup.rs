//! What a case does before and after the update: the reset of the Mac to a clean one, the previous
//! release installed through its `.pkg`, both releases staged as hostkeeper stages a `.pkg` (the
//! tree of its payload below a directory of the release's version), the params file, the node file
//! and its keys, the job booted in and waited for, a tree placed through the provider socket for
//! the observer to read, and the teardown.
//!
//! A `.pkg` is staged with `pkgutil --expand-full`, which writes the payload as files, and the
//! payload's tree is copied to `<stage>/releases/<version>/tree/`, so that the hook's binary of the
//! release is `<stage>/releases/<version>/tree/Library/Application Support/tierstore/bin/
//! tierstore`, root's and not writable by group or others (nor its two parent directories), as the
//! hook requires of a staged release. A release is activated by running its `.pkg` through
//! `installer`.
//!
//! The teardown ends a case with the reset, which boots the jobs out and removes the files of the
//! node and of the check; the installed package stays, and so do the account `_tierstore` and the
//! directories it made.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::launchctl::{self, LAUNCHCTL, Printed};
use super::node::{self, Shape};
use super::plist::step_plist;
use super::run::Run;
use super::steps::STEP_PREFIX;
use super::watch::{GET_WITHIN, READ_WITHIN};
use super::{
    AGENT, CHECK_STATE, CHMOD, CHOWN, CP, ERR_LOG, FRONT, FS_LABEL, FS_PLIST, HOOK_STATE, Host,
    INSTALLER, KILL, LABEL, LOOK_EVERY, MAIN_PLIST, MOUNT, MOUNT_LISTING, OUT_LOG, PAYLOAD_BINARY,
    PKGUTIL, READY_WITHIN, STEP_DIR, TREE_WITHIN, UMOUNT,
};
use crate::mac::listing::{self, At};
use crate::mac::{Asked, FARM};
use crate::provider::source;
use crate::tree::Tree;
use tierstore_trees_api::provider::v1::Source;

/// A release staged: its directory, and its version as `tierstore --version` says it
/// (`<version>+<commit>`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Release {
    pub dir: PathBuf,
    pub version: String,
}

impl Release {
    /// The version without its commit, as the build gauge names it.
    pub(crate) fn core(&self) -> &str {
        self.version
            .split_once('+')
            .map_or(self.version.as_str(), |(core, _)| core)
    }

    /// The program `program` of a manifest's hook command as hostkeeper runs it: its copy in the
    /// release's tree, `<dir>/tree/<path>`, and never the path of the Mac it names.
    pub(crate) fn program(&self, program: &str) -> String {
        format!(
            "{}/tree/{}",
            self.dir.display(),
            program.trim_start_matches('/')
        )
    }
}

/// The two releases of an update and the params file the hook reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Staged {
    pub previous: Release,
    pub candidate: Release,
    pub params: PathBuf,
}

/// The job of the two-process layout a case leaves on the Mac.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FsJob {
    /// None.
    Absent,
    /// Its plist, and the job not loaded.
    Present,
    /// Its plist, and the job disabled, as a switch of a node to one process leaves it.
    Disabled,
}

/// The params file of the update.
const PARAMS: &str = "params.toml";

/// The mode of a file the node reads: its owner and its group `_tierstore`.
const NODE_FILE_MODE: u32 = 0o640;

/// What a teardown says it did.
const TORN_DOWN: &str = "the jobs booted out and enabled, the files of the node and of the check removed; the installed package stays";

/// What a node leaves on a Mac and the reset removes: the update hook's state, the plist of the
/// old layout's job, the node's file, its keys, its cache and its logs, for the upstream at
/// `upstream` (`127.0.0.1:<port>`). The check makes each of them and removes each at the end of
/// every case, so one that is there before the check begins is a node's (or a run's that was
/// stopped before its teardown), which the check must not remove.
///
/// # Errors
/// As [`node::derive`].
pub(super) fn node_paths(upstream: &str) -> Result<Vec<PathBuf>, String> {
    let (_, layout) = node::derive(FARM, upstream, Shape::WithFs)?;
    let mut paths = vec![
        PathBuf::from(HOOK_STATE),
        PathBuf::from(FS_PLIST),
        layout.config,
        layout.cache,
        PathBuf::from(OUT_LOG),
        PathBuf::from(ERR_LOG),
    ];
    paths.extend(layout.keys);
    Ok(paths)
}

impl<H: Host, W: Write> Run<'_, H, W> {
    /// Leaves the Mac as a clean one: the jobs a stopped run left (a step's) and the node's job
    /// and the job of the two-process layout booted out and enabled, nothing mounted at the mount
    /// point, and the files the check writes and the node writes gone. The node's job must not be
    /// loaded after it. The installed package, the account `_tierstore` and the directories the
    /// package made stay.
    pub(super) fn reset(&mut self) -> Result<(), String> {
        let left: Vec<String> = launchctl::labels(self.host)?
            .into_iter()
            .filter(|label| label.starts_with(STEP_PREFIX))
            .collect();
        for label in left {
            // A job that is gone by now is what the reset wants.
            let _ = self
                .host
                .run(LAUNCHCTL, &["bootout", &format!("system/{label}")]);
        }
        for label in [LABEL, FS_LABEL] {
            // A job that is not loaded cannot be booted out: that is what a clean Mac has.
            let _ = self
                .host
                .run(LAUNCHCTL, &["bootout", &format!("system/{label}")]);
            // A disabled label cannot be bootstrapped: a clean Mac has none disabled.
            self.must(LAUNCHCTL, &["enable", &format!("system/{label}")])?;
        }
        let listing = self.must(MOUNT_LISTING, &[])?;
        let mount = Path::new(MOUNT);
        if listing::at(&listing, mount, mount) != At::Nothing {
            self.must(UMOUNT, &["-f", MOUNT])?;
        }
        let mut files = node_paths(&self.host.upstream())?;
        files.extend([PathBuf::from(CHECK_STATE), PathBuf::from(STEP_DIR)]);
        for file in files {
            self.host.remove(&file)?;
        }
        match launchctl::print(self.host, LABEL)? {
            Printed::NotLoaded => Ok(()),
            Printed::Loaded(_) => Err(format!("system/{LABEL} is still loaded after its bootout")),
        }
    }

    /// The clean Mac the case begins from, with the previous release installed and serving: the
    /// node file of `shape`, the job of the two-process layout as `fs_job` says, `tree` in the
    /// upstream, both releases staged, the job booted in and ready, and, for a node that serves a
    /// mount, `tree` placed through the provider's socket for the observer to read.
    ///
    /// The node is always started on the farm's file, which has an `fs` interface: since 0.3.210 a
    /// file with a mount provider and no `fs` interface is refused at load, so a node of the old
    /// layout cannot be started from its file. For [`Shape::TwoProcess`] the file is replaced by
    /// the old layout's once the node serves, which the update hook reads at `prepare` and the
    /// process that serves does not read again.
    pub(super) fn setup(
        &mut self,
        shape: Shape,
        fs_job: FsJob,
        tree: Arc<Tree>,
    ) -> Result<String, String> {
        self.reset()?;
        let inputs = self.inputs;
        self.install(&inputs.previous)?;
        self.host.make_dir(Path::new(CHECK_STATE))?;
        let previous = self.stage(&inputs.previous, 1)?;
        let candidate = self.stage(&inputs.candidate, 2)?;
        let params = self.write_params(&previous, &candidate)?;
        let upstream = self.host.upstream();
        let (text, layout) = node::derive(FARM, &upstream, shape)?;
        let (started_with, _) = node::derive(FARM, &upstream, Shape::WithFs)?;
        self.layout = Some(layout.clone());
        self.store(&tree)?;
        for (n, key) in layout.keys.iter().enumerate() {
            let bytes = format!("mac-check-{n}\nmac-check-secret-of-key-{n}\n");
            self.node_file(key, bytes.as_bytes())?;
        }
        self.node_file(&layout.config, started_with.as_bytes())?;
        if fs_job != FsJob::Absent {
            let plist = step_plist(
                FS_LABEL,
                &["/usr/bin/false".to_owned()],
                Path::new("/dev/null"),
                Path::new("/dev/null"),
            );
            self.host
                .write(Path::new(FS_PLIST), plist.as_bytes(), 0o644)?;
            self.must(CHOWN, &["root:wheel", FS_PLIST])?;
        }
        if fs_job == FsJob::Disabled {
            self.must(
                launchctl::LAUNCHCTL,
                &["disable", &format!("system/{FS_LABEL}")],
            )?;
        }
        self.must(launchctl::LAUNCHCTL, &["bootstrap", "system", MAIN_PLIST])?;
        self.staged = Some(Staged {
            previous: previous.clone(),
            candidate: candidate.clone(),
            params,
        });
        let ready = self.wait_ready()?;
        let reader = if layout.fs {
            let dir = self.hold_tree(&tree)?;
            format!("; the tree placed and read at {}", dir.display())
        } else {
            String::new()
        };
        if shape == Shape::TwoProcess {
            self.node_file(&layout.config, text.as_bytes())?;
        }
        Ok(format!(
            "{} installed and booted in, {} staged to follow it; {ready}{reader}",
            previous.version, candidate.version
        ))
    }

    /// Stores the objects of `tree` in the upstream's bucket.
    pub(super) fn store(&mut self, tree: &Tree) -> Result<(), String> {
        let bucket = self.layout()?.bucket;
        for (key, bytes) in tree.objects() {
            self.host.put(&bucket, key, bytes)?;
        }
        Ok(())
    }

    /// Runs the package `pkg` through `installer`.
    pub(super) fn install(&mut self, pkg: &Path) -> Result<(), String> {
        self.must(
            INSTALLER,
            &["-pkg", &pkg.display().to_string(), "-target", "/"],
        )?;
        Ok(())
    }

    /// Writes a file the node reads: its owner and its group `_tierstore`, mode 0640.
    fn node_file(&mut self, path: &Path, bytes: &[u8]) -> Result<(), String> {
        self.host.write(path, bytes, NODE_FILE_MODE)?;
        self.must(CHOWN, &["root:_tierstore", &path.display().to_string()])?;
        Ok(())
    }

    /// Stages the package `pkg` as the `n`th of the run.
    fn stage(&mut self, pkg: &Path, n: u32) -> Result<Release, String> {
        let expanded = Path::new(CHECK_STATE).join(format!("expanded-{n}"));
        let payload = expanded.join("tierstore.pkg").join("Payload");
        self.must(
            PKGUTIL,
            &[
                "--expand-full",
                &pkg.display().to_string(),
                &expanded.display().to_string(),
            ],
        )?;
        let binary = payload.join(PAYLOAD_BINARY).display().to_string();
        let said = self.must(&binary, &["--version"])?;
        let version = said
            .split_whitespace()
            .nth(1)
            .ok_or_else(|| {
                format!(
                    "{binary} --version said {:?}, not `tierstore <version>`",
                    said.trim_end()
                )
            })?
            .to_owned();
        let releases = Path::new(CHECK_STATE).join("releases");
        let dir = releases.join(&version);
        let tree = dir.join("tree");
        self.host.make_dir(&tree)?;
        // The hook refuses a staged release whose directories group or others can write, the two
        // above the release's own included: the process's umask is not trusted with them.
        self.must(
            CHMOD,
            &["755", CHECK_STATE, &releases.display().to_string()],
        )?;
        self.must(
            CP,
            &[
                "-Rp",
                &format!("{}/.", payload.display()),
                &format!("{}/", tree.display()),
            ],
        )?;
        let staged = dir.display().to_string();
        self.must(CHOWN, &["-R", "root:wheel", &staged])?;
        self.must(CHMOD, &["-R", "go-w", &staged])?;
        self.host.remove(&expanded)?;
        Ok(Release { dir, version })
    }

    /// The params file of the update: the daemon's keys, then every param of the manifest.
    fn write_params(&mut self, previous: &Release, candidate: &Release) -> Result<PathBuf, String> {
        let inputs = self.inputs;
        let manifest = &inputs.manifest;
        let text = |value: &str| toml::Value::String(value.to_owned());
        let mut params = toml::Table::new();
        params.insert(
            "updater.staged_release".to_owned(),
            text(&candidate.dir.display().to_string()),
        );
        params.insert(
            "updater.target_version".to_owned(),
            text(&candidate.version),
        );
        params.insert(
            "updater.previous_release".to_owned(),
            text(&previous.dir.display().to_string()),
        );
        params.insert(
            "updater.previous_version".to_owned(),
            text(&previous.version),
        );
        params.insert(
            "updater.promotion_ceiling_secs".to_owned(),
            toml::Value::Integer(i64::from(manifest.promotion_ceiling_secs)),
        );
        for (name, param) in &manifest.params {
            params.insert(name.clone(), param.to_toml());
        }
        let path = Path::new(CHECK_STATE).join(PARAMS);
        self.host
            .write(&path, params.to_string().as_bytes(), 0o600)?;
        Ok(path)
    }

    /// Waits for `/readyz` 200 and, for a node that serves a mount, tierstore's mount, within
    /// [`READY_WITHIN`]; a job that ended with the status 2 fails it at once.
    fn wait_ready(&mut self) -> Result<String, String> {
        let layout = self.layout()?;
        let began = self.host.now();
        loop {
            let ready = match self.host.get(FRONT, "/readyz", GET_WITHIN) {
                Ok((status, _)) => status.to_string(),
                Err(why) => why,
            };
            let at = if layout.fs {
                let listing = self.must(MOUNT_LISTING, &[])?;
                listing::at(&listing, &layout.mountpoint, &layout.mountpoint)
            } else {
                At::Ours
            };
            if ready == "200" && at == At::Ours {
                return Ok(format!(
                    "/readyz 200{} after {}s",
                    if layout.fs {
                        " with its mount listed"
                    } else {
                        ""
                    },
                    (self.host.now() - began).as_secs()
                ));
            }
            if launchctl::exited_2(self.host, LABEL)? {
                return Err(format!(
                    "a started job exits 2: system/{LABEL} has no process and its last exit code is 2 (/readyz {ready})"
                ));
            }
            if self.host.now() >= began + READY_WITHIN {
                return Err(format!(
                    "no /readyz 200 with its mount within {}s of the job's start: /readyz {ready}, {at}",
                    READY_WITHIN.as_secs()
                ));
            }
            self.host.pause(LOOK_EVERY);
        }
    }

    /// A source of its own prepared and mounted with `tree`, asked again a second later as the
    /// agent asks while the answer is not now, within [`TREE_WITHIN`]: the source and the
    /// directory of its tree, which is below the mount point.
    pub(super) fn place(&mut self, tree: &Tree) -> Result<(Source, PathBuf), String> {
        let layout = self.layout()?;
        self.asked += 1;
        let source = source(AGENT, &format!("js.{AGENT}-{}", self.asked), 0);
        let began = self.host.now();
        loop {
            let asked = self
                .host
                .prepare(&layout.socket, &source, tree.key())
                .and_then(|()| self.host.mount(&layout.socket, &source));
            match asked {
                Ok(dir) if dir.starts_with(&layout.mountpoint) => return Ok((source, dir)),
                Ok(dir) => {
                    return Err(format!(
                        "the Mount answered {}, which is not below the mount point {}",
                        dir.display(),
                        layout.mountpoint.display()
                    ));
                }
                Err(Asked::Refused(why)) => {
                    return Err(format!("the provider refused {}: {why}", source.run));
                }
                Err(Asked::Again(why)) if self.host.now() >= began + TREE_WITHIN => {
                    return Err(format!(
                        "no tree for {} within {}s: {why}",
                        source.run,
                        TREE_WITHIN.as_secs()
                    ));
                }
                Err(Asked::Again(_)) => self.host.pause(LOOK_EVERY),
            }
        }
    }

    /// A source of its own placed with `tree`, read once through the mount (before anything is
    /// updated, or before the node's new process is looked at: a mount that cannot be read now
    /// would fail every look of every step), and held by the observer from now on: the directory
    /// of its tree.
    pub(super) fn hold_tree(&mut self, tree: &Arc<Tree>) -> Result<PathBuf, String> {
        let (_, dir) = self.place(tree)?;
        self.host
            .read_one(tree, 0, &dir, READ_WITHIN)
            .map_err(|why| {
                format!(
                    "a read of the tree at {} through the mount: {why}",
                    dir.display()
                )
            })?;
        self.watch.hold(Arc::clone(tree), dir.clone());
        Ok(dir)
    }

    /// The end of a case: a process the case stopped goes on (so that its job's bootout is not
    /// waiting on it), and the Mac is reset.
    pub(super) fn teardown(&mut self) -> Result<String, String> {
        if let Some(pid) = self.stopped.take() {
            // A process that is gone cannot be continued: that is what a bootout leaves.
            let _ = self.host.run(KILL, &["-CONT", &pid.to_string()]);
        }
        self.reset()?;
        Ok(TORN_DOWN.to_owned())
    }
}

#[cfg(test)]
#[path = "setup_tests.rs"]
mod tests;
