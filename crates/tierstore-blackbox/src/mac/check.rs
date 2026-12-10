//! The steps of the check (the module docs of [`super`]), each printed `PASS <step>: ...` or
//! `FAIL <step>: ...`; the first failure ends the run, and the node, once started, is stopped.
//!
//! A wait is a bound on a state the check looks for once a second, never a pause whose length is
//! the test: the mount, `/readyz`, `/metricz` and the node's process are looked at until they are
//! as asked or the bound has passed. tierstore's watch looks at its mount every 5 seconds and
//! mounts again with the mount's own wait, so [`BACK_WITHIN`] and [`NOTICED_WITHIN`] are many
//! looks.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::listing::{self, At};
use super::node::{self, Layout, Place};
use super::{Asked, Exit, Mac, Signal, Started};
use crate::provider::source;
use crate::tree::Tree;
use tierstore_trees_api::provider::v1::Source;

/// The release's binary, as its macOS tarball ships it, below the root.
pub(crate) const BINARY: &str = "tierstore";

/// The directory of the node's files, below the root.
pub(crate) const NODE_DIR: &str = "n";

/// The agent of the check's sources: a name no agent of jobscheduler has.
pub(crate) const AGENT: &str = "tierstore-mac-check";

/// The bound on the node's start line.
pub(crate) const START_LINE_WITHIN: Duration = Duration::from_secs(60);

/// The bound on the node's mount and `/readyz` 200 after its start line, and after a mount was
/// taken away: tierstore mounts with a wait of its own (`fs.nfs.mount_wait`), and its watch looks
/// every 5 seconds.
pub(crate) const BACK_WITHIN: Duration = Duration::from_secs(180);

/// The bound on `/readyz` answering 503 for another file system at the mount point.
pub(crate) const NOTICED_WITHIN: Duration = Duration::from_secs(60);

/// The bound on `/metricz` naming the new file after `SIGUSR2`: the hand-over drains the S3 front
/// first (`server.drain_lb_wait` and `server.drain_deadline`, 1 s and 60 s on a Mac).
pub(crate) const HANDED_WITHIN: Duration = Duration::from_secs(180);

/// The bound on the node's end after `SIGTERM`: the launchd job's `ExitTimeOut`.
pub(crate) const STOP_WITHIN: Duration = Duration::from_secs(210);

/// The bound on a tree's Prepare and Mount, and on its Release, each asked again as the agent asks
/// (its 120 s budget).
pub(crate) const TREE_WITHIN: Duration = Duration::from_secs(120);

/// The look of a state the check waits for.
const LOOK_EVERY: Duration = Duration::from_secs(1);

/// The times the check puts another file system on the mount point before it gives up on
/// finding tierstore's own mount gone under it.
const COVER_TRIES: u32 = 3;

/// The other file system of step 7: the `trees` directory of the node's own NFS export, mounted
/// over the mount point. A farm Mac job may mount an NFS export of the loopback address below its
/// directory, and may not make a disk image (`hdiutil create` is `Operation not permitted` to
/// it). tierstore takes only `127.0.0.1:/` for its own mount, so its watch sees another file
/// system.
pub(crate) const COVER_SOURCE: &str = "127.0.0.1:/trees";

/// The options of the mount of [`COVER_SOURCE`], before its ports: read-only, and soft, so that no
/// look at the mount point waits on the node.
pub(crate) const COVER_OPTIONS: &str = "vers=3,tcp,ro,soft,intr,locallocks";

/// The address of [`COVER_SOURCE`]'s host.
const COVER_HOST: &str = "127.0.0.1";

/// The file of the `fs` interface's runtime directory in which the node records the address its
/// mount was made from, `127.0.0.1:<port>`: the port of its NFS server.
pub(crate) const MOUNTED_FROM: &str = "nfs-mounted";

/// The start of the body of `/readyz` while another file system is at the mount point.
pub(crate) const NOT_OURS: &str = "not tierstore's mount: ";

/// The lines of the node's standard error a failed run prints.
pub(crate) const LOG_LINES: usize = 20;

/// The files of the tree the check reads: few and small, the check is of the mount, not of load.
pub(crate) const TREE_FILES: usize = 16;
pub(crate) const TREE_FILE_BYTES: usize = 4096;

/// The check of the release below `root`, the node started with the farm's file `farm`: `Ok`
/// when every step passed. Every line goes to `out`.
pub(crate) fn check(
    root: &Path,
    farm: &str,
    mac: &mut impl Mac,
    out: &mut impl Write,
) -> Result<(), ()> {
    let mut run = Run {
        mac,
        out,
        root,
        farm,
        tree: None,
        layout: None,
        front: None,
        cover: None,
        held: None,
        asked: 0,
    };
    let result = run.all();
    if result.is_err() {
        run.after_failure();
    }
    result
}

/// One run of the check.
struct Run<'a, M: Mac, W: Write> {
    mac: &'a mut M,
    out: &'a mut W,
    root: &'a Path,
    farm: &'a str,
    tree: Option<Tree>,
    layout: Option<Layout>,
    /// The S3 front's address, from the start line.
    front: Option<String>,
    /// The mount point while the check's other file system ([`COVER_SOURCE`]) is mounted there.
    cover: Option<String>,
    /// The mount point, and where it was set aside, while a file holds its place
    /// ([`lifecycle`]).
    held: Option<(PathBuf, String)>,
    /// The sources asked for so far: each read is of a source of its own.
    asked: u32,
}

impl<M: Mac, W: Write> Run<'_, M, W> {
    fn all(&mut self) -> Result<(), ()> {
        self.step("upstream", Self::upstream)?;
        self.step("start", Self::start)?;
        self.step("serves after the start", Self::serves)?;
        self.step("config update", Self::config_update)?;
        self.step("serves after the config update", Self::serves)?;
        self.step("config update under load", Self::update_under_load)?;
        self.step("serves after the config update under load", Self::serves)?;
        self.step("mount taken away", Self::taken_away)?;
        self.step("serves after the mount came back", Self::serves)?;
        self.step("another file system at the mount point", Self::covered)?;
        self.step("serves after the other file system left", Self::serves)?;
        let many = "mount taken away while the node holds more than 10240 descriptors";
        match self.room_for_held() {
            Ok(()) => self.step(many, Self::many_descriptors)?,
            Err(why) => {
                let _ = writeln!(self.out, "SKIP {many}: {why}");
            }
        }
        self.step("stop", Self::stop)?;
        self.step("a start whose mount cannot be made", Self::unmountable)
    }

    /// Runs `what`, printing its line.
    fn step(
        &mut self,
        name: &str,
        what: impl FnOnce(&mut Self) -> Result<String, String>,
    ) -> Result<(), ()> {
        match what(self) {
            Ok(said) => {
                let _ = writeln!(self.out, "PASS {name}: {said}");
                Ok(())
            }
            Err(why) => {
                let _ = writeln!(self.out, "FAIL {name}: {why}");
                Err(())
            }
        }
    }

    fn layout(&self) -> Result<&Layout, String> {
        self.layout
            .as_ref()
            .ok_or_else(|| "the node has no file".to_owned())
    }

    fn front(&self) -> Result<String, String> {
        self.front
            .clone()
            .ok_or_else(|| "the node has not started".to_owned())
    }

    /// Runs `program` with `args`; its standard output, or why it failed.
    fn must(&mut self, program: &str, args: &[&str]) -> Result<String, String> {
        let ran = self.mac.run(program, args)?;
        if ran.ok() {
            Ok(ran.stdout)
        } else {
            Err(format!(
                "{program} {} exited {:?}: {}",
                args.join(" "),
                ran.code,
                ran.stderr.trim_end()
            ))
        }
    }

    /// The node file of the budget `budget`, and its layout.
    fn derive(&mut self, budget: &str) -> Result<(String, Layout), String> {
        let dir = self.root.join(NODE_DIR);
        let upstream = self.mac.upstream();
        node::derive(
            self.farm,
            &Place {
                dir: &dir,
                upstream: &upstream,
                ids: self.mac.ids(),
            },
            budget,
        )
    }

    /// 1: the tree in the upstream.
    fn upstream(&mut self) -> Result<String, String> {
        let tree =
            Tree::new("mac-check", TREE_FILES, TREE_FILE_BYTES).map_err(|why| why.to_string())?;
        let address = self.mac.upstream();
        let tree_key = tree.key().to_owned();
        self.tree = Some(tree);
        Ok(format!("{address}, the tree {tree_key}"))
    }

    /// 2: the node file, its keys and directories, and the node started: its start line, then its
    /// mount and `/readyz` 200.
    fn start(&mut self) -> Result<String, String> {
        let (text, layout) = self.derive(node::BUDGET)?;
        let tree = self.tree.clone().ok_or("no tree")?;
        for (key, bytes) in tree.objects() {
            self.mac.put(&layout.bucket, key, bytes)?;
        }
        let point = layout.mountpoint.clone();
        let started = self.launch(&text, layout)?;
        let ready = self.back(&point)?;
        Ok(format!("{}; {ready}", started.line))
    }

    /// The node of the file `text` started: the directories and key files of `layout` made, the
    /// file written at its `--config`, and its start line waited for.
    fn launch(&mut self, text: &str, layout: Layout) -> Result<Started, String> {
        for dir in &layout.dirs {
            self.mac.make_dir(dir)?;
        }
        for (n, key) in layout.keys.iter().enumerate() {
            let bytes = format!("mac-check-{n}\nmac-check-secret-of-key-{n}\n");
            self.mac.write(key, bytes.as_bytes(), 0o600)?;
        }
        self.mac.write(&layout.config, text.as_bytes(), 0o600)?;
        let program = self.root.join(BINARY);
        let config = layout.config.display().to_string();
        let logs = layout.logs.clone();
        // From here the node's program is started: its logs are there to read after a failure.
        self.layout = Some(layout);
        self.front = None;
        let started = self
            .mac
            .start(&program, &["--config", &config], &logs, START_LINE_WITHIN)?;
        self.front = Some(started.front.clone());
        Ok(started)
    }

    /// 3: the node serves: its mount, `trees`, `/readyz`, and a tree read through the mount.
    fn serves(&mut self) -> Result<String, String> {
        let layout = self.layout()?.clone();
        let front = self.front()?;
        let at = self.at(&layout.mountpoint)?;
        if at != At::Ours {
            return Err(format!(
                "{} is not tierstore's mount: {at}",
                layout.mountpoint.display()
            ));
        }
        let trees = layout.mountpoint.join("trees");
        if !self.mac.is_dir(&trees) {
            return Err(format!(
                "{} is not a directory: the mount does not answer as tierstore's",
                trees.display()
            ));
        }
        let (status, body) = self.mac.get(&front, "/readyz")?;
        if status != 200 {
            return Err(format!(
                "/readyz answered {status} {} with the mount in place",
                body.trim_end()
            ));
        }
        let dir = self.read(&layout)?;
        Ok(format!(
            "{} mounted, /readyz 200, the tree read at {}",
            layout.mountpoint.display(),
            dir.display()
        ))
    }

    /// What is mounted at `point`.
    fn at(&mut self, point: &Path) -> Result<At, String> {
        let resolved = self.mac.resolve(point);
        let listing = self.must("/sbin/mount", &[])?;
        Ok(listing::at(&listing, point, &resolved))
    }

    /// A source of its own prepared and mounted with the tree, which is listed and read through
    /// the mount, then released: the directory it was read at.
    fn read(&mut self, layout: &Layout) -> Result<PathBuf, String> {
        let tree = self.tree.clone().ok_or("no tree")?;
        let source = self.next_source();
        let read = self
            .below(layout, &source, &tree)
            .and_then(|dir| self.mac.read_tree(&tree, &dir).map(|()| dir));
        let released = self.released(&layout.socket, &source);
        let dir = read?;
        released?;
        Ok(dir)
    }

    /// Release of `source`, asked again a second later as the agent asks while the answer is not
    /// now, within [`TREE_WITHIN`]. A hand-over (`SIGUSR2`) execs the next image of the node's
    /// program, which closes the connection to the provider's socket that the check keeps, so
    /// the first call after it gets no answer, and a Release can be that call.
    fn released(&mut self, socket: &Path, source: &Source) -> Result<(), String> {
        let began = self.mac.now();
        loop {
            match self.mac.release(socket, source) {
                Ok(()) => return Ok(()),
                Err(Asked::Again(_)) if self.mac.now() < began + TREE_WITHIN => {
                    self.mac.pause(LOOK_EVERY);
                }
                Err(why) => return Err(format!("the Release of {}: {why}", source.run)),
            }
        }
    }

    /// The next source of the check's own: each mount of a tree is of a source of its own.
    fn next_source(&mut self) -> Source {
        self.asked += 1;
        source(AGENT, &format!("js.{AGENT}-{}", self.asked), 0)
    }

    /// [`Run::placed`], and the directory it answered, which must be below the mount point.
    fn below(&mut self, layout: &Layout, source: &Source, tree: &Tree) -> Result<PathBuf, String> {
        let dir = self.placed(layout, source, tree)?;
        if dir.starts_with(&layout.mountpoint) {
            Ok(dir)
        } else {
            Err(format!(
                "the Mount answered {}, which is not below the mount point {}",
                dir.display(),
                layout.mountpoint.display()
            ))
        }
    }

    /// Prepare and Mount of `source`, asked again a second later as the agent asks while the
    /// answer is not now, within [`TREE_WITHIN`]: the directory of its tree.
    fn placed(&mut self, layout: &Layout, source: &Source, tree: &Tree) -> Result<PathBuf, String> {
        let began = self.mac.now();
        loop {
            let asked = self
                .mac
                .prepare(&layout.socket, source, tree.key())
                .and_then(|()| self.mac.mount(&layout.socket, source));
            match asked {
                Ok(dir) => return Ok(dir),
                Err(Asked::Refused(why)) => {
                    return Err(format!("the provider refused {}: {why}", source.run));
                }
                Err(Asked::Again(why)) if self.mac.now() >= began + TREE_WITHIN => {
                    return Err(format!(
                        "no tree for {} within {}s: {why}",
                        source.run,
                        TREE_WITHIN.as_secs()
                    ));
                }
                Err(Asked::Again(_)) => self.mac.pause(LOOK_EVERY),
            }
        }
    }

    /// The node's end, when it has ended: a failure that names it.
    fn running(&mut self) -> Result<(), String> {
        match self.mac.ended() {
            None => Ok(()),
            Some(exit) => Err(format!("the node {exit}")),
        }
    }

    /// 4: the config update, as the config hook applies it on a Mac: the new file at the node's
    /// `--config`, then `SIGUSR2`; `/metricz` must name the new file, the node running.
    fn config_update(&mut self) -> Result<String, String> {
        self.update(node::UPDATED_BUDGET, |_| Ok(()))
    }

    /// The config update to the file of the budget `budget` ([`Run::config_update`]), with
    /// `look` asked at each look until `/metricz` names the new file: its failure is the step's.
    fn update(
        &mut self,
        budget: &str,
        mut look: impl FnMut(&mut Self) -> Result<(), String>,
    ) -> Result<String, String> {
        let (text, _) = self.derive(budget)?;
        let layout = self.layout()?.clone();
        let front = self.front()?;
        self.mac.write(&layout.config, text.as_bytes(), 0o600)?;
        self.mac.signal(Signal::Usr2)?;
        let digest = tierstore::TreeDigest::of(text.as_bytes()).to_string();
        let named = format!("tierstore_config_info{{sha256=\"{digest}\"}} 1");
        let began = self.mac.now();
        loop {
            self.running()
                .map_err(|why| format!("{why} after SIGUSR2, the hand-over to the new file"))?;
            look(self)?;
            // While the front drains and the next image starts, a GET may find no one.
            let seen = self.mac.get(&front, "/metricz");
            if let Ok((200, metrics)) = &seen
                && metrics.lines().any(|line| line == named)
            {
                return Ok(format!(
                    "SIGUSR2; /metricz names the file {digest} after {}s",
                    (self.mac.now() - began).as_secs()
                ));
            }
            if self.mac.now() >= began + HANDED_WITHIN {
                let last = match seen {
                    Ok((status, _)) => format!("/metricz answered {status} without it"),
                    Err(why) => why,
                };
                return Err(format!(
                    "no line {named} within {}s of SIGUSR2: {last}",
                    HANDED_WITHIN.as_secs()
                ));
            }
            self.mac.pause(LOOK_EVERY);
        }
    }

    /// Waits for tierstore's mount at `point` and `/readyz` 200, within [`BACK_WITHIN`], the node
    /// running.
    fn back(&mut self, point: &Path) -> Result<String, String> {
        let front = self.front()?;
        let began = self.mac.now();
        let mut ready_without = false;
        loop {
            self.running()?;
            let at = self.at(point)?;
            let (status, body) = self.mac.get(&front, "/readyz")?;
            if at == At::Ours && status == 200 {
                return Ok(format!(
                    "{} mounted and /readyz 200 after {}s",
                    point.display(),
                    (self.mac.now() - began).as_secs()
                ));
            }
            ready_without |= at != At::Ours && status == 200;
            if self.mac.now() >= began + BACK_WITHIN {
                let also = if ready_without {
                    "; /readyz answered 200 while it was not"
                } else {
                    ""
                };
                return Err(format!(
                    "tierstore's mount was not at {} with /readyz 200 within {}s: {at}, /readyz {status} {}{also}",
                    point.display(),
                    BACK_WITHIN.as_secs(),
                    body.trim_end()
                ));
            }
            self.mac.pause(LOOK_EVERY);
        }
    }

    /// 7: another file system at the mount point: `/readyz` must say so, and the mount must
    /// come back once it is gone.
    fn covered(&mut self) -> Result<String, String> {
        let layout = self.layout()?.clone();
        let front = self.front()?;
        let point = layout.mountpoint.display().to_string();
        let port = self.nfs_port(&layout)?;
        let options = format!("{COVER_OPTIONS},port={port},mountport={port}");
        let mut tries = 0;
        let line = loop {
            tries += 1;
            if self.at(&layout.mountpoint)? == At::Ours {
                self.must("/sbin/umount", &["-f", &point])?;
            }
            self.must("/sbin/mount_nfs", &["-o", &options, COVER_SOURCE, &point])?;
            self.cover = Some(point.clone());
            match self.at(&layout.mountpoint)? {
                At::Other(line) => break line,
                _ if tries < COVER_TRIES => {
                    // tierstore mounted again before the other file system was mounted: start
                    // over.
                    self.uncover()?;
                }
                at => {
                    return Err(format!(
                        "{COVER_SOURCE} never covered {point} alone in {COVER_TRIES} tries: {at}"
                    ));
                }
            }
        };
        let began = self.mac.now();
        let noticed = loop {
            let (status, body) = self.mac.get(&front, "/readyz")?;
            if let (503, Some(_)) = (status, body.strip_prefix(NOT_OURS)) {
                break body.trim_end().to_owned();
            }
            if self.mac.now() >= began + NOTICED_WITHIN {
                return Err(format!(
                    "/readyz answered {status} {} for {}s while {point} held another file system ({line})",
                    body.trim_end(),
                    NOTICED_WITHIN.as_secs()
                ));
            }
            self.mac.pause(LOOK_EVERY);
        };
        self.uncover()?;
        let back = self.back(&layout.mountpoint)?;
        Ok(format!("/readyz 503 {noticed}; then {back}"))
    }

    /// The port of the node's NFS server, from the address its mount was made from, which the
    /// node records in its runtime directory ([`MOUNTED_FROM`]).
    fn nfs_port(&mut self, layout: &Layout) -> Result<u16, String> {
        let file = layout.runtime.join(MOUNTED_FROM).display().to_string();
        let said = self.must("/bin/cat", &[&file])?;
        let said = said.trim();
        said.strip_prefix(COVER_HOST)
            .and_then(|rest| rest.strip_prefix(':'))
            .and_then(|port| port.parse().ok())
            .ok_or_else(|| {
                format!("{file} holds {said:?}, not {COVER_HOST}:<port> of the node's NFS server")
            })
    }

    /// The check's other file system unmounted from the mount point, when it is mounted: it is
    /// the top one there, since tierstore's watch mounts only where nothing is.
    fn uncover(&mut self) -> Result<(), String> {
        if let Some(point) = self.cover.clone() {
            self.must("/sbin/umount", &["-f", &point])?;
            self.cover = None;
        }
        Ok(())
    }

    /// Waits for the node's end within `within`.
    fn end_within(&mut self, within: Duration) -> Option<Exit> {
        let began = self.mac.now();
        loop {
            if let Some(exit) = self.mac.ended() {
                return Some(exit);
            }
            if self.mac.now() >= began + within {
                return None;
            }
            self.mac.pause(LOOK_EVERY);
        }
    }

    /// 8: `SIGTERM`: the node must end with status 0 within [`STOP_WITHIN`], its mount gone.
    fn stop(&mut self) -> Result<String, String> {
        let point = self.layout()?.mountpoint.clone();
        self.running()
            .map_err(|why| format!("{why} before it was asked to stop"))?;
        self.mac.signal(Signal::Term)?;
        let began = self.mac.now();
        let Some(exit) = self.end_within(STOP_WITHIN) else {
            return Err(format!(
                "the node did not end within {}s of SIGTERM",
                STOP_WITHIN.as_secs()
            ));
        };
        let after = (self.mac.now() - began).as_secs();
        if exit != Exit::Code(0) {
            return Err(format!("the node {exit} on SIGTERM, not 0"));
        }
        match self.at(&point)? {
            At::Nothing => Ok(format!(
                "the node exited 0 after {after}s; nothing is mounted at {}",
                point.display()
            )),
            at => Err(format!(
                "the node exited 0 and left {} with {at}",
                point.display()
            )),
        }
    }

    /// After a step failed: the node's last lines of standard error, the other file system
    /// unmounted, and the node stopped (`SIGTERM`, then `SIGKILL` past [`STOP_WITHIN`]), so the
    /// job ends clean.
    fn after_failure(&mut self) {
        // The layout is set as the node's program is started: with none, nothing was started.
        let Some(layout) = self.layout.clone() else {
            return;
        };
        let err = layout.logs.join("tierstore.err");
        let lines = self.mac.tail(&err, LOG_LINES);
        if lines.is_empty() {
            let _ = writeln!(self.out, "LOG {}: nothing", err.display());
        }
        for line in lines {
            let _ = writeln!(self.out, "LOG {line}");
        }
        let _ = self.uncover();
        let _ = self.mac.stop_readers();
        let _ = self.unhold();
        // A node with no start line was not left running (the start ended it or found it ended).
        if self.front.is_some() && self.mac.ended().is_none() {
            let _ = self.mac.signal(Signal::Term);
            if self.end_within(STOP_WITHIN).is_none() {
                let _ = self.mac.signal(Signal::Kill);
            }
        }
        // A mount the ended node left behind (killed, or as the stop found it) is taken away, so
        // the job's directory can be removed.
        let point = &layout.mountpoint;
        if self.at(point) == Ok(At::Ours) {
            let _ = self.must("/sbin/umount", &["-f", &point.display().to_string()]);
        }
    }
}

#[path = "descriptors.rs"]
pub(super) mod descriptors;

#[path = "lifecycle.rs"]
mod lifecycle;

#[cfg(test)]
#[path = "check_tests.rs"]
pub(super) mod tests;
