//! A model of a Mac and of the node the check starts on it, for the check's tests: the programs
//! the check runs answer as macOS's do, the node's process, mount, `/readyz`, `/metricz` and
//! provider answer as a release answers them, and the clock moves only when the check pauses.
//!
//! The node is a release with tierstore's watch of its mount (komira-ai/tierstore#656) unless
//! [`Model::release_0_3_215`]: it looks at its mount every 5 seconds; with nothing mounted it
//! mounts again, and with another file system there `/readyz` answers 503 `not tierstore's mount:
//! ...` until it leaves. The release before it looked at its mount once, at its start, and
//! answered `/readyz` 200 whatever was mounted. [`Model::cannot_mount`] is a release whose binary
//! cannot mount at all. The other switches each take away one thing a release must do.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tierstore_trees_api::provider::v1::Source;

use super::{Asked, Exit, Mac, Ran, Signal, Started};
use crate::tree::Tree;

/// The root the runner put the packages onto.
pub(crate) const ROOT: &str = "/job/blackbox-root";

/// The node's mount point below [`ROOT`].
pub(crate) const POINT: &str = "/job/blackbox-root/n/mnt";

/// The node's file below [`ROOT`].
pub(crate) const CONFIG: &str = "/job/blackbox-root/n/etc/tierstore.toml";

/// The address of the model's upstream.
pub(crate) const UPSTREAM: &str = "127.0.0.1:9999";

/// The address of the node's S3 front.
pub(crate) const FRONT: &str = "127.0.0.1:49152";

/// The node's start line.
pub(crate) const START_LINE: &str =
    "tierstore 0.3.230 listen=127.0.0.1:49152 mode=read-cache commit=0123456789ab";

/// The job's account.
pub(crate) const IDS: (u32, u32) = (502, 20);

/// How often the watch looks at the mount.
const WATCH_EVERY: Duration = Duration::from_secs(5);

/// The model (module docs).
pub(crate) struct Model {
    pub ids: (u32, u32),
    clock: Duration,
    pub files: BTreeMap<PathBuf, (Vec<u8>, u32)>,
    pub dirs: Vec<PathBuf>,
    ran: Vec<String>,
    unstartable: Vec<String>,
    /// Commands (a prefix of the command line) that exit 1 with the standard error given.
    failing: Vec<(String, String)>,
    pub puts: Vec<String>,
    pub put_fails: bool,
    /// A file the check cannot write.
    pub unwritable: Option<PathBuf>,
    /// A directory the check cannot make.
    pub unmakeable: Option<PathBuf>,
    /// The lines of the node's standard error.
    pub log: Vec<String>,
    /// The signals the node was sent, in order.
    pub signals: Vec<Signal>,
    /// The node's start: `Err` with what [`Mac::start`] answers instead of its start line.
    pub start_fails: Option<String>,
    // The node.
    started: Option<(PathBuf, Vec<String>)>,
    exit: Option<Exit>,
    /// Whether the node's binary can mount its NFS export at all.
    pub can_mount: bool,
    nfs: bool,
    other: bool,
    /// tierstore's watch of its mount.
    pub watch: bool,
    /// Whether the watch answers `/readyz` 503 for another file system at the mount point.
    pub notices_other: bool,
    /// The umounts after which the watch mounts again at once, before the check's next step.
    pub eager_remounts: u32,
    /// Whether a detach of the image takes tierstore's mount below it too.
    pub detach_takes_all: bool,
    next_look: Duration,
    not_ready: Option<String>,
    /// Whether the mount point's `trees` is a directory while tierstore's mount is there.
    pub trees_dir: bool,
    /// `/readyz`'s answer in place of the node's own, once [`Model::readyz_good`] GETs of it
    /// were answered as the node answers.
    pub readyz: Option<(u16, String)>,
    pub readyz_good: u32,
    /// Whether the S3 front answers nothing.
    pub front_down: bool,
    /// Whether `/metricz` names the file the node serves.
    pub digest_shown: bool,
    /// Whether `/metricz` answers 503.
    pub metricz_down: bool,
    /// Whether `/readyz` stays 503 once the mount is made again at once after its unmount.
    pub stuck_not_ready: bool,
    serving: String,
    /// Whether the hand-over of a config update loses the mount.
    pub handover_drops_mount: bool,
    /// How the node ends on `SIGUSR2`, in place of handing over.
    pub handover_ends: Option<Exit>,
    /// Whether the node takes no `SIGUSR2` (its file is read again by no one).
    pub ignores_usr2: bool,
    /// How the node ends on `SIGTERM`; `None`: it does not.
    pub term_ends: Option<Exit>,
    /// Whether the node leaves its mount when it ends.
    pub leaves_mount: bool,
    /// Whether a signal cannot be sent.
    pub signal_fails: bool,
    /// The node ends with this, unasked, at the look at its process after
    /// [`Model::dies_after`] looks.
    pub dies: Option<Exit>,
    pub dies_after: u32,
    /// Whether the S3 front answers nothing once the node took `SIGUSR2`.
    pub handover_front_gone: bool,
    /// The Prepares answered `UNAVAILABLE` before one is answered.
    pub again: u32,
    pub refuses: bool,
    /// Whether the Mount answers a directory outside the mount point.
    pub outside: bool,
    pub release_fails: bool,
    pub read_fails: bool,
}

impl Model {
    /// A Mac with a release that does everything right.
    pub(crate) fn healthy() -> Self {
        Self {
            ids: IDS,
            clock: Duration::ZERO,
            files: BTreeMap::new(),
            dirs: Vec::new(),
            ran: Vec::new(),
            unstartable: Vec::new(),
            failing: Vec::new(),
            puts: Vec::new(),
            put_fails: false,
            unwritable: None,
            unmakeable: None,
            log: vec!["tierstore: mounted 127.0.0.1:/ at the mount point".to_owned()],
            signals: Vec::new(),
            start_fails: None,
            started: None,
            exit: None,
            can_mount: true,
            nfs: false,
            other: false,
            watch: true,
            notices_other: true,
            eager_remounts: 0,
            detach_takes_all: false,
            next_look: WATCH_EVERY,
            not_ready: None,
            trees_dir: true,
            readyz: None,
            readyz_good: 0,
            front_down: false,
            digest_shown: true,
            metricz_down: false,
            stuck_not_ready: false,
            serving: String::new(),
            handover_drops_mount: false,
            handover_ends: None,
            ignores_usr2: false,
            term_ends: Some(Exit::Code(0)),
            leaves_mount: false,
            signal_fails: false,
            dies: None,
            dies_after: 0,
            handover_front_gone: false,
            again: 0,
            refuses: false,
            outside: false,
            release_fails: false,
            read_fails: false,
        }
    }

    /// A Mac with 0.3.215: no watch of the mount.
    pub(crate) fn release_0_3_215() -> Self {
        Self {
            watch: false,
            ..Self::healthy()
        }
    }

    /// A Mac with a release whose binary cannot mount: `mount_nfs` of its export fails at its
    /// start and at every look of its watch, and `/readyz` says so.
    pub(crate) fn cannot_mount() -> Self {
        Self {
            can_mount: false,
            log: vec![format!(
                "tierstore: mount_nfs of 127.0.0.1:/ at {POINT} failed: Operation not permitted"
            )],
            ..Self::healthy()
        }
    }

    /// `program` cannot be started.
    pub(crate) fn unstartable(&mut self, program: &str) {
        self.unstartable.push(program.to_owned());
    }

    /// A command line that starts with `prefix` exits 1 with `stderr`.
    pub(crate) fn fail(&mut self, prefix: &str, stderr: &str) {
        self.failing.push((prefix.to_owned(), stderr.to_owned()));
    }

    /// The command lines run of `program`, in order.
    pub(crate) fn ran_of(&self, program: &str) -> Vec<String> {
        let start = format!("{program} ");
        self.ran
            .iter()
            .filter(|line| line.starts_with(&start) || *line == program)
            .cloned()
            .collect()
    }

    /// The program and arguments the node was started with.
    pub(crate) fn started(&self) -> Option<&(PathBuf, Vec<String>)> {
        self.started.as_ref()
    }

    fn nfs_line() -> String {
        format!("127.0.0.1:/ on {POINT} (nfs, nodev, nosuid, read-only, mounted by mac-check)")
    }

    fn image_line() -> String {
        format!("/dev/disk4s1 on {POINT} (hfs, local, nodev, nosuid, mounted by mac-check)")
    }

    /// The digest of the node file as it is now.
    fn config_digest(&self) -> String {
        self.files
            .get(Path::new(CONFIG))
            .map(|(bytes, _)| tierstore::TreeDigest::of(bytes).to_string())
            .unwrap_or_default()
    }

    /// The node mounts: its export at the mount point, or why it cannot.
    fn mount_nfs(&mut self) {
        if self.can_mount {
            self.nfs = true;
            self.not_ready = None;
        } else {
            self.not_ready = Some(format!("not mounted: {POINT}"));
        }
    }

    /// The watch's look at the mount.
    fn look(&mut self) {
        match (self.nfs, self.other) {
            (false, false) => self.mount_nfs(),
            (false, true) if self.notices_other => {
                self.not_ready = Some(format!(
                    "not tierstore's mount: {POINT} has {}",
                    Self::image_line()
                ));
            }
            _ if self.stuck_not_ready => {}
            _ => self.not_ready = None,
        }
    }

    /// Whether tierstore's mount is at the mount point.
    pub fn mounted(&self) -> bool {
        self.nfs
    }

    /// Whether the node runs.
    fn running(&self) -> bool {
        self.started.is_some() && self.exit.is_none()
    }

    /// The node ends with `exit`.
    fn end(&mut self, exit: Exit) {
        self.exit = Some(exit);
        if !self.leaves_mount {
            self.nfs = false;
        }
    }
}

impl Mac for Model {
    fn ids(&self) -> (u32, u32) {
        self.ids
    }

    fn run(&mut self, program: &str, args: &[&str]) -> Result<Ran, String> {
        let line = std::iter::once(program)
            .chain(args.iter().copied())
            .collect::<Vec<_>>()
            .join(" ");
        self.ran.push(line.clone());
        if self.unstartable.iter().any(|name| name == program) {
            return Err(format!("{program} could not be started"));
        }
        if let Some((_, stderr)) = self
            .failing
            .iter()
            .find(|(prefix, _)| line.starts_with(prefix))
        {
            return Ok(Ran {
                code: Some(1),
                stdout: String::new(),
                stderr: stderr.clone(),
            });
        }
        let ok = |stdout: String| Ran {
            code: Some(0),
            stdout,
            stderr: String::new(),
        };
        Ok(match (program, args.first().copied().unwrap_or("")) {
            ("/sbin/mount", _) => {
                let mut listing =
                    "/dev/disk3s1s1 on / (apfs, sealed, local, read-only)\n".to_owned();
                if self.nfs {
                    listing.push_str(&Self::nfs_line());
                    listing.push('\n');
                }
                if self.other {
                    listing.push_str(&Self::image_line());
                    listing.push('\n');
                }
                ok(listing)
            }
            // The check unmounts only tierstore's mount, alone at the point.
            ("/sbin/umount", _) => {
                self.nfs = self.eager_remounts > 0;
                if self.nfs {
                    self.eager_remounts -= 1;
                    if self.stuck_not_ready {
                        self.not_ready = Some(format!("not mounted: {POINT}"));
                    }
                }
                ok(String::new())
            }
            ("/usr/bin/hdiutil", "attach") => {
                self.other = true;
                ok(String::new())
            }
            // The check detaches only the image it attached.
            ("/usr/bin/hdiutil", "detach") => {
                self.other = false;
                if self.detach_takes_all {
                    self.nfs = false;
                }
                ok(String::new())
            }
            _ => ok(String::new()),
        })
    }

    fn write(&mut self, path: &Path, bytes: &[u8], mode: u32) -> Result<(), String> {
        if self.unwritable.as_deref() == Some(path) {
            return Err(format!("{}: Permission denied", path.display()));
        }
        self.files.insert(path.to_owned(), (bytes.to_vec(), mode));
        Ok(())
    }

    fn make_dir(&mut self, dir: &Path) -> Result<(), String> {
        if self.unmakeable.as_deref() == Some(dir) {
            return Err(format!("{}: Operation not permitted", dir.display()));
        }
        self.dirs.push(dir.to_owned());
        Ok(())
    }

    /// The check looks at `trees` only with tierstore's mount alone at the point.
    fn is_dir(&mut self, _path: &Path) -> bool {
        self.trees_dir
    }

    fn resolve(&mut self, path: &Path) -> PathBuf {
        path.to_owned()
    }

    fn upstream(&self) -> String {
        UPSTREAM.to_owned()
    }

    fn put(&mut self, bucket: &str, key: &str, _bytes: &[u8]) -> Result<(), String> {
        if self.put_fails {
            return Err(format!("PUT /{bucket}/{key} to the upstream answered 500"));
        }
        self.puts.push(format!("/{bucket}/{key}"));
        Ok(())
    }

    fn get(&mut self, address: &str, path: &str) -> Result<(u16, String), String> {
        if self.front_down || !self.running() {
            return Err(format!("GET http://{address}{path}: Connection refused"));
        }
        if path == "/metricz" {
            let named = if self.digest_shown {
                format!("tierstore_config_info{{sha256=\"{}\"}} 1\n", self.serving)
            } else {
                String::new()
            };
            let status = if self.metricz_down { 503 } else { 200 };
            return Ok((
                status,
                format!("# TYPE tierstore_config_info gauge\n{named}"),
            ));
        }
        if let Some(answer) = &self.readyz {
            if self.readyz_good == 0 {
                return Ok(answer.clone());
            }
            self.readyz_good -= 1;
        }
        // Only the watch, or a mount that failed, sets a reason: a node without them is ready.
        Ok(match &self.not_ready {
            Some(why) => (503, format!("{why}\n")),
            None => (200, "ready read-only\n".to_owned()),
        })
    }

    fn start(
        &mut self,
        program: &Path,
        args: &[&str],
        _logs: &Path,
        _within: Duration,
    ) -> Result<Started, String> {
        if let Some(why) = &self.start_fails {
            return Err(why.clone());
        }
        self.started = Some((
            program.to_owned(),
            args.iter().map(|arg| (*arg).to_owned()).collect(),
        ));
        self.serving = self.config_digest();
        self.mount_nfs();
        Ok(Started {
            line: START_LINE.to_owned(),
            front: FRONT.to_owned(),
        })
    }

    fn signal(&mut self, signal: Signal) -> Result<(), String> {
        if self.signal_fails {
            return Err(format!("{signal:?} to the node: No such process"));
        }
        self.signals.push(signal);
        if !self.running() {
            return Ok(());
        }
        match signal {
            Signal::Usr2 if self.ignores_usr2 => {}
            Signal::Usr2 => match self.handover_ends {
                Some(exit) => self.end(exit),
                None if self.handover_front_gone => self.front_down = true,
                None => {
                    self.serving = self.config_digest();
                    if self.handover_drops_mount {
                        self.nfs = false;
                    }
                }
            },
            Signal::Term => {
                if let Some(exit) = self.term_ends {
                    self.end(exit);
                }
            }
            // A killed node cannot take its mount away.
            Signal::Kill => self.exit = Some(Exit::Signal(9)),
        }
        Ok(())
    }

    fn ended(&mut self) -> Option<Exit> {
        if let Some(exit) = self.dies
            && self.running()
        {
            if self.dies_after == 0 {
                self.end(exit);
            } else {
                self.dies_after -= 1;
            }
        }
        self.exit
    }

    fn tail(&mut self, path: &Path, lines: usize) -> Vec<String> {
        if !path.ends_with("tierstore.err") {
            return Vec::new();
        }
        let from = self.log.len().saturating_sub(lines);
        self.log[from..].to_vec()
    }

    fn prepare(&mut self, _socket: &Path, _source: &Source, _tree: &str) -> Result<(), Asked> {
        if self.again > 0 {
            self.again -= 1;
            return Err(Asked::Again("Unavailable: too many placements".to_owned()));
        }
        if self.refuses {
            return Err(Asked::Refused(
                "FailedPrecondition: no such tree".to_owned(),
            ));
        }
        Ok(())
    }

    fn mount(&mut self, _socket: &Path, source: &Source) -> Result<PathBuf, Asked> {
        let root = if self.outside {
            PathBuf::from("/elsewhere")
        } else {
            Path::new(POINT).join("trees")
        };
        Ok(root.join(&source.run).join(source.index.to_string()))
    }

    fn release(&mut self, _socket: &Path, _source: &Source) -> Result<(), Asked> {
        if self.release_fails {
            return Err(Asked::Again("no answer within 5s".to_owned()));
        }
        Ok(())
    }

    fn read_tree(&mut self, _tree: &Tree, dir: &Path) -> Result<(), String> {
        if self.read_fails {
            return Err(format!(
                "the tree at {}: d0000/f0000000: Operation not permitted",
                dir.display()
            ));
        }
        Ok(())
    }

    fn now(&self) -> Duration {
        self.clock
    }

    fn pause(&mut self, span: Duration) {
        self.clock += span;
        while self.watch && self.running() && self.next_look <= self.clock {
            self.look();
            self.next_look += WATCH_EVERY;
        }
    }
}
