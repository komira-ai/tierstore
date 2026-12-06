//! The cases of the update check, each from a clean Mac ([`Run::setup`]): the previous release
//! installed and serving, then the candidate's update run as hostkeeper's daemon runs it
//! ([`super::steps`]) with the observer looking at every look ([`super::watch`]), then what the
//! node must be after it. A case ends with the teardown (the jobs booted out and the files of the
//! node and of the check removed; the installed package stays), and a case that failed prints the
//! last lines of the node's standard error first.
//!
//! - `switched` (0.3.203): a node that serves its mount from one process, whose job of the two-process
//!   layout is on the Mac disabled, as a switch of the node leaves it. The update must succeed
//!   with the node's process kept, and must not boot the disabled job in.
//! - `two-process` (0.3.203): a node whose file has a mount provider and no `fs` interface, with the
//!   job of the two-process layout on the Mac. (No release since 0.3.210 starts on such a file, so
//!   the node is started on the farm's file and the setup puts this one in its place once the node
//!   serves: the hook reads it at `prepare`.) The update must either refuse in `prepare`
//!   (`mode_unsupported`) and leave the node's process serving the previous release, or succeed
//!   and serve a tree; no look may find the node's job exited with status 2.
//! - `nfs-large-tree` (0.3.212): a large tree read through the mount at every look, and once whole
//!   after the update. No `verify` may say the volume could not be read for want of Full Disk
//!   Access: a step run by launchd has none.
//! - `stopped-hand-over` (0.3.224): the node's process stopped with `SIGSTOP` just before the
//!   cutover. The cutover must replace the process, not signal it, and the stopped process must
//!   be gone after.
//! - `forced-rollback` (0.3.224): the update to the end of `verify`, then the process stopped, the
//!   previous package activated again, and `rollback`. It must replace the process with the
//!   previous release's.

use std::io::Write;
use std::sync::Arc;

use clap::ValueEnum;

use super::launchctl::{self, Printed};
use super::manifest::Step;
use super::node::Shape;
use super::run::{Run, Stop};
use super::setup::{FsJob, Release};
use super::steps::{Done, Plan};
use super::watch::{GET_WITHIN, READ_WITHIN};
use super::{
    ERR_LOG, FRONT, FS_LABEL, Host, Inputs, KILL, LABEL, LOG_LINES, MOUNT_LISTING,
    READ_TREE_WITHIN, TAIL,
};
use crate::mac::check::{TREE_FILE_BYTES, TREE_FILES};
use crate::mac::listing::{self, At};
use crate::tree::Tree;

/// The files and the bytes of each file of the large tree of `nfs-large-tree`.
pub(crate) const LARGE_FILES: usize = 2048;
pub(crate) const LARGE_FILE_BYTES: usize = 64 * 1024;

/// A case: the value of `--case`, and the first word of each of its lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum Case {
    /// One process serves the mount, and the job of the two-process layout is disabled.
    Switched,
    /// The node's file has a mount provider and no `fs` interface.
    TwoProcess,
    /// A large tree is read through the mount at every look.
    NfsLargeTree,
    /// The node's process is stopped just before the cutover.
    StoppedHandOver,
    /// The process is stopped after the verify, and the update is rolled back.
    ForcedRollback,
}

impl Case {
    /// Every case, in the order they run.
    pub(crate) const ALL: [Self; 5] = [
        Self::Switched,
        Self::TwoProcess,
        Self::NfsLargeTree,
        Self::StoppedHandOver,
        Self::ForcedRollback,
    ];

    /// The case's name.
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Switched => "switched",
            Self::TwoProcess => "two-process",
            Self::NfsLargeTree => "nfs-large-tree",
            Self::StoppedHandOver => "stopped-hand-over",
            Self::ForcedRollback => "forced-rollback",
        }
    }
}

/// The shapes of the trees the cases read: the files, and the bytes of each file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Sizes {
    pub files: usize,
    pub file_bytes: usize,
    pub large_files: usize,
    pub large_file_bytes: usize,
}

impl Default for Sizes {
    fn default() -> Self {
        Self {
            files: TREE_FILES,
            file_bytes: TREE_FILE_BYTES,
            large_files: LARGE_FILES,
            large_file_bytes: LARGE_FILE_BYTES,
        }
    }
}

/// The case `case`, its lines to `out`: `Ok` when every line passed, the teardown's too.
pub(crate) fn run(
    case: Case,
    inputs: &Inputs,
    host: &mut impl Host,
    out: &mut impl Write,
) -> Result<(), ()> {
    execute(case, Sizes::default(), inputs, host, out)
}

/// The case `case` with trees of the shapes `sizes`.
pub(crate) fn execute(
    case: Case,
    sizes: Sizes,
    inputs: &Inputs,
    host: &mut impl Host,
    out: &mut impl Write,
) -> Result<(), ()> {
    let mut run = Run::new(case, inputs, host, out);
    run.sizes = sizes;
    run.go()
}

impl<H: Host, W: Write> Run<'_, H, W> {
    /// The case, then the teardown.
    fn go(&mut self) -> Result<(), ()> {
        let mut passed = true;
        if let Err(stop) = self.body() {
            passed = false;
            if let Stop::Because(why) = stop {
                let _ = writeln!(self.out, "FAIL {}/{why}", self.case.name());
            }
            self.after_failure();
        }
        match self.teardown() {
            Ok(said) => self.pass("teardown", &said),
            Err(why) => {
                passed = false;
                self.fail("teardown", &why);
            }
        }
        if passed { Ok(()) } else { Err(()) }
    }

    /// The last lines of the node's standard error, as `LOG` lines: a launchd job leaves no
    /// output to read.
    fn after_failure(&mut self) {
        let lines: Vec<String> = match self
            .host
            .run(TAIL, &["-n", &LOG_LINES.to_string(), ERR_LOG])
        {
            Ok(ran) if ran.ok() => ran.stdout.lines().map(str::to_owned).collect(),
            _ => Vec::new(),
        };
        if lines.is_empty() {
            let _ = writeln!(self.out, "LOG {ERR_LOG}: nothing");
        }
        for line in lines {
            let _ = writeln!(self.out, "LOG {line}");
        }
    }

    fn body(&mut self) -> Result<(), Stop> {
        match self.case {
            Case::Switched => self.switched(),
            Case::TwoProcess => self.two_process(),
            Case::NfsLargeTree => self.nfs_large_tree(),
            Case::StoppedHandOver => self.stopped_hand_over(),
            Case::ForcedRollback => self.forced_rollback(),
        }
    }

    fn switched(&mut self) -> Result<(), Stop> {
        let before = self.begin(Shape::WithFs, FsJob::Disabled, false)?;
        self.updated(None, Plan::Whole)?;
        let candidate = self.staged()?.candidate;
        self.phase("build", |run| run.serves(&candidate))?;
        self.phase("process after", |run| run.same_process(before))?;
        self.phase("mount", Self::mounted)?;
        self.phase("tree", Self::placed_and_read)?;
        self.phase("fs job", Self::fs_job_left)
    }

    fn two_process(&mut self) -> Result<(), Stop> {
        let before = self.begin(Shape::TwoProcess, FsJob::Present, false)?;
        let prepared = self.step(Step::Prepare)?;
        if prepared.ok() {
            self.pass("prepare", &prepared.describe());
            self.updated(Some(prepared), Plan::Whole)?;
            return self.phase("tree", Self::placed_and_read);
        }
        if !prepared.refused() {
            self.fail("prepare", &prepared.describe());
            self.rolled_back()?;
            return Err(Stop::Said);
        }
        self.pass(
            "prepare",
            &format!(
                "refused, nothing started or stopped: {}",
                prepared.describe()
            ),
        );
        if !self.run_step(Step::Rollback)?.ok() {
            return Err(Stop::Said);
        }
        let previous = self.staged()?.previous;
        self.phase("untouched", |run| run.untouched(before, &previous))
    }

    fn nfs_large_tree(&mut self) -> Result<(), Stop> {
        self.begin(Shape::WithFs, FsJob::Absent, true)?;
        self.updated(None, Plan::Whole)?;
        let candidate = self.staged()?.candidate;
        self.phase("build", |run| run.serves(&candidate))?;
        self.phase("mount", Self::mounted)?;
        self.phase("whole tree", Self::whole_tree)
    }

    fn stopped_hand_over(&mut self) -> Result<(), Stop> {
        self.begin(Shape::WithFs, FsJob::Absent, false)?;
        self.updated(None, Plan::StoppedBeforeCutover)?;
        let candidate = self.staged()?.candidate;
        self.phase("build", |run| run.serves(&candidate))?;
        self.phase("hand-over", Self::handed_over)?;
        self.phase("mount", Self::mounted)?;
        self.phase("tree", Self::placed_and_read)
    }

    fn forced_rollback(&mut self) -> Result<(), Stop> {
        self.begin(Shape::WithFs, FsJob::Absent, false)?;
        self.updated(None, Plan::UntilVerified)?;
        self.phase("stop", Self::stop_node)?;
        if !self.fall_back()?.ok() {
            return Err(Stop::Said);
        }
        let previous = self.staged()?.previous;
        self.phase("build", |run| run.serves(&previous))?;
        self.phase("hand-over", Self::handed_over)?;
        self.phase("mount", Self::mounted)?;
        self.phase("tree", Self::placed_and_read)
    }

    /// The clean Mac the case begins from (the tree `large` or small), and the node's process.
    fn begin(&mut self, shape: Shape, fs_job: FsJob, large: bool) -> Result<u32, Stop> {
        let tree = self
            .tree_of(self.case.name(), large)
            .map_err(|why| format!("setup: {why}"))?;
        self.phase("setup", |run| run.setup(shape, fs_job, tree))?;
        let mut pid = 0;
        self.phase("process before", |run| {
            pid = run.node_pid()?;
            Ok(format!("system/{LABEL} runs as process {pid}"))
        })?;
        Ok(pid)
    }

    /// The update of `plan`; its failure has its lines printed already.
    fn updated(&mut self, first: Option<Done>, plan: Plan) -> Result<(), Stop> {
        if self.update(first, plan)? {
            Ok(())
        } else {
            Err(Stop::Said)
        }
    }

    /// The tree `name`, large or small.
    fn tree_of(&self, name: &str, large: bool) -> Result<Arc<Tree>, String> {
        let sizes = self.sizes;
        let (files, bytes) = if large {
            (sizes.large_files, sizes.large_file_bytes)
        } else {
            (sizes.files, sizes.file_bytes)
        };
        Tree::new(name, files, bytes)
            .map(Arc::new)
            .map_err(|why| format!("the tree {name}: {why}"))
    }

    /// `/metricz` names the build of `release`.
    fn serves(&mut self, release: &Release) -> Result<String, String> {
        let (status, body) = self.host.get(FRONT, "/metricz", GET_WITHIN)?;
        let line = body
            .lines()
            .find(|line| line.starts_with("tierstore_build_info{"))
            .unwrap_or("no tierstore_build_info line");
        if line.contains(&format!("version=\"{}\"", release.core())) {
            Ok(format!("/metricz names {}", release.core()))
        } else {
            Err(format!(
                "/metricz ({status}) does not name {}: {line}",
                release.core()
            ))
        }
    }

    /// The node's process is the one of before the update.
    fn same_process(&mut self, before: u32) -> Result<String, String> {
        let now = self.node_pid()?;
        if now == before {
            Ok(format!(
                "system/{LABEL} runs as process {now}, the one it ran as before the update"
            ))
        } else {
            Err(format!(
                "system/{LABEL} runs as process {now}, and ran as process {before} before the update: a hand-over keeps its process"
            ))
        }
    }

    /// The node's process is the one of before the update and serves `previous`: a refused update
    /// left it alone.
    fn untouched(&mut self, before: u32, previous: &Release) -> Result<String, String> {
        let said = self.same_process(before)?;
        let built = self.serves(previous)?;
        Ok(format!("{said}; {built}"))
    }

    /// The node's process is not the one the case stopped, and that one is gone.
    fn handed_over(&mut self) -> Result<String, String> {
        let stopped = self.stopped.ok_or("no process was stopped")?;
        let now = self.node_pid()?;
        let there = self.host.run(KILL, &["-0", &stopped.to_string()])?.ok();
        // Both are looked at, so that the line says both.
        if (now != stopped) & !there {
            Ok(format!(
                "system/{LABEL} runs as process {now}, and the stopped process {stopped} is gone"
            ))
        } else {
            Err(format!(
                "system/{LABEL} runs as process {now}; the process {stopped} that was stopped is still there: {there}"
            ))
        }
    }

    /// The mount point holds tierstore's mount, and its `trees` is a directory.
    fn mounted(&mut self) -> Result<String, String> {
        let layout = self.layout()?;
        let listing = self.must(MOUNT_LISTING, &[])?;
        let at = listing::at(&listing, &layout.mountpoint, &layout.mountpoint);
        let trees = layout.mountpoint.join("trees");
        let is_dir = self.host.is_dir(&trees, READ_WITHIN);
        if (at == At::Ours) & is_dir {
            Ok(format!(
                "{} is tierstore's mount and {} is a directory",
                layout.mountpoint.display(),
                trees.display()
            ))
        } else {
            Err(format!(
                "at {}: {at}; {} is a directory: {is_dir}",
                layout.mountpoint.display(),
                trees.display()
            ))
        }
    }

    /// A tree of its own put in the upstream, placed through the provider, read through the mount
    /// and released.
    fn placed_and_read(&mut self) -> Result<String, String> {
        let layout = self.layout()?;
        let tree = self.tree_of(&format!("{}-after", self.case.name()), false)?;
        self.store(&tree)?;
        let (source, dir) = self.place(&tree)?;
        self.host.read_tree(&tree, &dir, READ_TREE_WITHIN)?;
        self.host
            .release(&layout.socket, &source)
            .map_err(|why| format!("the Release of {}: {why}", source.run))?;
        Ok(format!(
            "a tree placed and read through the mount at {}, and released",
            dir.display()
        ))
    }

    /// Every file of the tree the observer reads, read once through the mount.
    fn whole_tree(&mut self) -> Result<String, String> {
        let (tree, dir) = self.held()?;
        self.host.read_tree(&tree, &dir, READ_TREE_WITHIN)?;
        Ok(format!(
            "every file of the tree at {} read through the mount",
            dir.display()
        ))
    }

    /// The job of the two-process layout is as the switch left it: disabled and not loaded.
    fn fs_job_left(&mut self) -> Result<String, String> {
        let disabled = launchctl::disabled(self.host, FS_LABEL)?;
        let loaded = launchctl::print(self.host, FS_LABEL)? != Printed::NotLoaded;
        // Both are looked at, so that the line says both.
        if disabled & !loaded {
            Ok(format!(
                "system/{FS_LABEL} is still disabled and not loaded"
            ))
        } else {
            Err(format!(
                "system/{FS_LABEL} is disabled: {disabled}, loaded: {loaded}"
            ))
        }
    }
}

#[cfg(test)]
#[path = "cases_tests.rs"]
mod tests;
