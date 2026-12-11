//! A model of a Mac and of the node the check starts on it, for the check's tests: the programs
//! the check runs answer as macOS's do, the node's process, mount, `/readyz`, `/metricz` and
//! provider answer as a release answers them, and the clock moves only when the check pauses.
//!
//! The node is a release with tierstore's watch of its mount (komira-ai/tierstore#656) unless
//! [`Model::release_0_3_215`]: it looks at its mount every 5 seconds; with nothing mounted it
//! mounts again (and fails while a file holds the mount point), and with another file system there
//! `/readyz` answers 503 `not tierstore's mount: ...` until it leaves. The release before it looked
//! at its mount once, at its start, and answered `/readyz` 200 whatever was mounted.
//! [`Model::release_0_3_226`] ended a start whose mount could not be made with status 1, before
//! its start line (komira-ai/tierstore#697); a release since serves, not ready, saying why.
//! [`Model::release_0_3_230`] started the commands of its watch itself, so that once it held more
//! than 10240 descriptors none could be started, and a mount taken away was never made again.
//! [`Model::cannot_mount`] is a release whose binary cannot mount at all. The other switches each
//! take away one thing a release must do. [`Model::handover_closes_connection`] is a Mac's real
//! hand-over: the exec of the next image closes the connection the check keeps to the provider.
//!
//! The readers of the trees end one pass each at every pause of the check: whole while
//! tierstore's mount is there and answers, failed while it is not.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tierstore_trees_api::provider::v1::Source;

use super::check::descriptors::OPEN_MAX;
use super::real::FILES;
use super::{Asked, Exit, Mac, Ran, Reads, Signal, Started};
use crate::tree::Tree;

/// The root the runner put the packages onto.
pub(crate) const ROOT: &str = "/job/blackbox-root";

/// The node's mount point below [`ROOT`].
pub(crate) const POINT: &str = "/job/blackbox-root/n/mnt";

/// The node's file below [`ROOT`].
pub(crate) const CONFIG: &str = "/job/blackbox-root/n/etc/tierstore.toml";

/// The file of the start whose mount cannot be made, below [`ROOT`].
pub(crate) const UNMOUNTABLE_CONFIG: &str = "/job/blackbox-root/u/etc/tierstore.toml";

/// The node's process id.
pub(crate) const PID: u32 = 4242;

/// The address of the model's upstream.
pub(crate) const UPSTREAM: &str = "127.0.0.1:9999";

/// The address of the node's S3 front.
pub(crate) const FRONT: &str = "127.0.0.1:49152";

/// The node's start line.
pub(crate) const START_LINE: &str =
    "tierstore 0.3.230 listen=127.0.0.1:49152 mode=read-cache commit=0123456789ab";

/// The file in which the node records the address its mount was made from.
pub(crate) const MOUNTED_FROM: &str = "/job/blackbox-root/n/f/nfs-mounted";

/// The address of the node's NFS server.
pub(crate) const NFS: &str = "127.0.0.1:49153";

/// The job's account.
pub(crate) const IDS: (u32, u32) = (502, 20);

/// How often the watch looks at the mount.
const WATCH_EVERY: Duration = Duration::from_secs(5);

/// The node's descriptors besides the connections the check holds, as a farm Mac's node held
/// while it served.
pub(crate) const FDS: u64 = 2100;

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
    /// The PUTs answered before [`Model::put_fails`] holds.
    pub puts_good: usize,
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
    /// Whether the node runs: from its start to its end.
    running: bool,
    exit: Option<Exit>,
    /// Whether the node's binary can mount its NFS export at all.
    pub can_mount: bool,
    nfs: bool,
    /// Whether the check's other file system is mounted over the mount point.
    other: bool,
    /// tierstore's watch of its mount.
    pub watch: bool,
    /// Whether the watch answers `/readyz` 503 for another file system at the mount point.
    pub notices_other: bool,
    /// The umounts after which the watch mounts again at once, before the check's next step.
    pub eager_remounts: u32,
    /// The umounts, before those, after which it does not.
    pub plain_umounts: u32,
    /// Whether the unmount of the check's other file system takes tierstore's mount below it
    /// too, so that the check's next try finds nothing at the mount point.
    pub uncover_takes_all: bool,
    /// What the node records as the address its mount was made from ([`MOUNTED_FROM`]); `None`:
    /// it records nothing.
    pub mounted_from: Option<String>,
    /// The standard error of an unmount of the check's other file system that fails.
    pub uncover_fails: Option<String>,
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
    serving: String,
    /// Whether the hand-over of a config update loses the mount.
    pub handover_drops_mount: bool,
    /// How the node ends on `SIGUSR2`, in place of handing over.
    pub handover_ends: Option<Exit>,
    /// Whether a hand-over closes the connection to the provider's socket the check keeps, as the
    /// exec of the next image does on a Mac: the next Prepare or Release gets no answer, and the
    /// call after it is made on a new connection. The check's first call after a hand-over is one
    /// of those two.
    pub handover_closes_connection: bool,
    /// Whether the connection the check keeps to the provider is closed.
    closed: bool,
    /// The calls that got no answer because the connection was closed.
    pub closed_calls: u32,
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
    /// How long the upstream holds each answer, each time the check set it.
    pub upstream_delays: Vec<Duration>,
    /// Each start of readers: the trees and the readers.
    pub readers_started: Vec<(usize, usize)>,
    /// The readers while they read, and what they read.
    readers: usize,
    reads: Reads,
    /// Whether the mount point's directory is set aside (`mv`).
    moved: bool,
    /// Whether the node runs with the mount point of the start whose mount cannot be made.
    unmountable: bool,
    /// Whether a start whose mount cannot be made ends with status 1 before its start line.
    pub unmountable_ends: bool,
    /// Whether a hand-over while readers read leaves the mount unanswered past its dead timeout:
    /// the kernel fails the reads of it, then unmounts it (komira-ai/tierstore#658).
    pub handover_goes_dead: bool,
    /// Whether the dead mount stays listed (its reads fail, and nothing unmounts it).
    pub dead_listed: bool,
    dead: bool,
    /// The readers end no pass from this start of readers on (0: the first): each is held in a
    /// read that never ends.
    pub readers_stall_from: Option<usize>,
    /// The Releases answered before [`Model::release_fails`] holds.
    pub releases_good: u32,
    /// Whether a look whose mount fails while the mount point is held answers `/readyz` 200 when
    /// the look before it failed too.
    pub ready_after_failed_mount: bool,
    /// Whether the node, its mount point given back, mounts no more and answers `/readyz` 200.
    pub away_for_good: bool,
    /// The looks at its process after which the node whose mount cannot be made ends with
    /// status 1.
    pub unmountable_dies_after: Option<u32>,
    /// The 503 body the node whose mount cannot be made gives in place of its reason.
    pub unmountable_said: Option<String>,
    /// Whether the watch of the node whose mount cannot be made gives the reason without its why
    /// at every other look, as its look does while it tries the mount.
    pub unmountable_watch_bare: bool,
    /// Whether the node whose mount cannot be made answers `/readyz` 200.
    pub unmountable_ready: bool,
    /// Whether the listing has tierstore's mount at the root's directory the second node was
    /// given.
    pub empty_mounted: bool,
    /// The connections the check holds to the S3 front.
    pub held: usize,
    /// Each count of connections the check asked to hold, in order.
    pub holds: Vec<usize>,
    /// Why holding connections fails, if it does.
    pub hold_fails: Option<String>,
    /// Whether the node starts the commands of its watch itself, so that none starts while it
    /// holds more than [`OPEN_MAX`] descriptors.
    pub spawns_itself: bool,
    /// Whether `/metricz` counts the node's descriptors.
    pub fds_shown: bool,
    /// Whether the node's descriptors are counted without the connections the check holds (a
    /// front that took none of them).
    pub held_uncounted: bool,
    /// The most descriptors the check may hold; `None`: no limit. [`FILES`], what the check raises
    /// its limit to, unless a test says otherwise.
    pub descriptors: Option<u64>,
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
            puts_good: 0,
            unwritable: None,
            unmakeable: None,
            log: vec!["tierstore: mounted 127.0.0.1:/ at the mount point".to_owned()],
            signals: Vec::new(),
            start_fails: None,
            started: None,
            running: false,
            exit: None,
            can_mount: true,
            nfs: false,
            other: false,
            watch: true,
            notices_other: true,
            eager_remounts: 0,
            plain_umounts: 0,
            uncover_takes_all: false,
            mounted_from: Some(NFS.to_owned()),
            uncover_fails: None,
            next_look: WATCH_EVERY,
            not_ready: None,
            trees_dir: true,
            readyz: None,
            readyz_good: 0,
            front_down: false,
            digest_shown: true,
            metricz_down: false,
            serving: String::new(),
            handover_drops_mount: false,
            handover_ends: None,
            handover_closes_connection: false,
            closed: false,
            closed_calls: 0,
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
            upstream_delays: Vec::new(),
            readers_started: Vec::new(),
            readers: 0,
            reads: Reads::default(),
            moved: false,
            unmountable: false,
            unmountable_ends: false,
            handover_goes_dead: false,
            dead_listed: false,
            dead: false,
            readers_stall_from: None,
            releases_good: 0,
            ready_after_failed_mount: false,
            away_for_good: false,
            unmountable_dies_after: None,
            unmountable_said: None,
            unmountable_watch_bare: false,
            unmountable_ready: false,
            empty_mounted: false,
            held: 0,
            holds: Vec::new(),
            hold_fails: None,
            spawns_itself: false,
            fds_shown: true,
            held_uncounted: false,
            descriptors: Some(FILES),
        }
    }

    /// A Mac with 0.3.215: no watch of the mount.
    pub(crate) fn release_0_3_215() -> Self {
        Self {
            watch: false,
            ..Self::healthy()
        }
    }

    /// A Mac with 0.3.226: a start whose mount cannot be made ends with status 1 before its start
    /// line.
    pub(crate) fn release_0_3_226() -> Self {
        Self {
            unmountable_ends: true,
            ..Self::healthy()
        }
    }

    /// A Mac with 0.3.230: the commands of its watch fail while it holds more than [`OPEN_MAX`]
    /// descriptors (`Bad file descriptor`), so it neither sees its mount gone nor makes it again.
    pub(crate) fn release_0_3_230() -> Self {
        Self {
            spawns_itself: true,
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

    /// The line of the check's other file system.
    pub(crate) fn cover_line() -> String {
        format!("127.0.0.1:/trees on {POINT} (nfs, nodev, nosuid, read-only, mounted by mac-check)")
    }

    /// The digest of the node file as it is now.
    fn config_digest(&self) -> String {
        self.files
            .get(Path::new(CONFIG))
            .map(|(bytes, _)| tierstore::TreeDigest::of(bytes).to_string())
            .unwrap_or_default()
    }

    /// The reason `/readyz` gives for the mount point of the start whose mount cannot be made.
    pub(crate) fn unmountable_reason() -> String {
        format!(
            "not mounted: /private/var/empty (fs.mountpoint /private/var/empty is owned by uid 0, not by the mount user (uid {}); give it to that user)",
            IDS.0
        )
    }

    /// The reason `/readyz` gives while a file holds the mount point.
    pub(crate) fn held_reason() -> String {
        format!(
            "not mounted: {POINT} (mounting {POINT} did not succeed in 60 tries: mount_nfs: can't mount / from 127.0.0.1 onto {POINT}: Not a directory)"
        )
    }

    /// The node mounts: its export at the mount point, or why it cannot.
    fn mount_nfs(&mut self) {
        if self.unmountable {
            self.not_ready = if self.unmountable_ready {
                None
            } else if let Some(said) = &self.unmountable_said {
                Some(said.clone())
            } else {
                Some(Self::unmountable_reason())
            };
        } else if self.moved {
            self.not_ready = if self.ready_after_failed_mount && self.not_ready.is_some() {
                None
            } else {
                Some(Self::held_reason())
            };
        } else if self.can_mount {
            self.nfs = true;
            self.not_ready = None;
            if let Some(from) = &self.mounted_from {
                let record = (from.clone().into_bytes(), 0o644);
                self.files.insert(PathBuf::from(MOUNTED_FROM), record);
            }
        } else {
            self.not_ready = Some(format!("not mounted: {POINT}"));
        }
    }

    /// One pass of each reader: whole while tierstore's mount is there and answers.
    fn read_a_pass(&mut self) {
        if self
            .readers_stall_from
            .is_some_and(|from| self.readers_started.len() > from)
        {
            return;
        }
        let whole = self.nfs && !self.dead && !self.read_fails;
        let why = if self.dead {
            "Device not configured"
        } else {
            "No such file or directory"
        };
        for n in 0..self.readers {
            self.reads.passes[n] += 1;
            if whole {
                self.reads.clean[n] += 1;
            } else {
                self.reads.clean[n] = 0;
                self.reads.failed += 1;
                self.reads.first_failure.get_or_insert_with(|| {
                    format!("the tree at {POINT}/trees: d0000/f0000000: {why}")
                });
            }
        }
        if self.dead && !self.dead_listed {
            // The kernel unmounts the mount it marked dead.
            self.dead = false;
            self.nfs = false;
        }
    }

    /// A call on the connection the check keeps: no answer while a hand-over closed it, as the
    /// check's client answers a call on a closed connection, which it then drops.
    fn connected(&mut self) -> Result<(), Asked> {
        if self.closed {
            self.closed = false;
            self.closed_calls += 1;
            return Err(Asked::Again("NoAnswer: operation was canceled".to_owned()));
        }
        Ok(())
    }

    /// The node's descriptors: [`FDS`] and the connections the check holds.
    fn open_fds(&self) -> u64 {
        let held = if self.held_uncounted { 0 } else { self.held };
        FDS + held as u64
    }

    /// The watch's look at the mount: none whose listing cannot be started.
    fn look(&mut self) {
        if self.spawns_itself && self.open_fds() > OPEN_MAX {
            return;
        }
        match (self.nfs, self.other) {
            (false, false) => self.mount_nfs(),
            (false, true) if self.notices_other => {
                self.not_ready = Some(format!(
                    "not tierstore's mount: {POINT} has {}",
                    Self::cover_line()
                ));
            }
            _ => self.not_ready = None,
        }
    }

    /// Whether tierstore's mount is at the mount point.
    pub fn mounted(&self) -> bool {
        self.nfs
    }

    /// Whether the check's other file system is mounted over the mount point.
    pub fn covered(&self) -> bool {
        self.other
    }

    /// Whether the node runs.
    fn running(&self) -> bool {
        self.running
    }

    /// The node ends with `exit`.
    fn end(&mut self, exit: Exit) {
        self.running = false;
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
                    listing.push_str(&Self::cover_line());
                    listing.push('\n');
                }
                if self.empty_mounted {
                    listing.push_str(
                        "127.0.0.1:/ on /private/var/empty (nfs, nodev, nosuid, read-only, mounted by mac-check)\n",
                    );
                }
                ok(listing)
            }
            // The check's other file system is the top one at the point, so an unmount takes it.
            ("/sbin/umount", _) if self.other => {
                if let Some(stderr) = &self.uncover_fails {
                    return Ok(Ran {
                        code: Some(1),
                        stdout: String::new(),
                        stderr: stderr.clone(),
                    });
                }
                self.other = false;
                if self.uncover_takes_all {
                    self.nfs = false;
                }
                ok(String::new())
            }
            // Otherwise it unmounts only tierstore's mount, alone at the point.
            ("/sbin/umount", _) if self.plain_umounts > 0 => {
                self.plain_umounts -= 1;
                self.nfs = false;
                ok(String::new())
            }
            ("/sbin/umount", _) => {
                self.nfs = self.eager_remounts > 0;
                if self.nfs {
                    self.eager_remounts -= 1;
                }
                ok(String::new())
            }
            // The check sets aside the mount point's directory, and puts it back.
            ("/bin/mv", from) => {
                if from == POINT && self.nfs {
                    return Ok(Ran {
                        code: Some(1),
                        stdout: String::new(),
                        stderr: format!("mv: rename {POINT} to {POINT}.away: Resource busy\n"),
                    });
                }
                self.moved = from == POINT;
                if !self.moved && self.away_for_good {
                    self.can_mount = false;
                    self.readyz = Some((200, "ready read-only\n".to_owned()));
                }
                ok(String::new())
            }
            ("/bin/rm", path) => {
                self.files.remove(Path::new(path));
                ok(String::new())
            }
            ("/bin/cat", path) => match self.files.get(Path::new(path)) {
                Some((bytes, _)) => ok(String::from_utf8_lossy(bytes).into_owned()),
                None => Ran {
                    code: Some(1),
                    stdout: String::new(),
                    stderr: format!("cat: {path}: No such file or directory\n"),
                },
            },
            // The check mounts its other file system over the mount point.
            ("/sbin/mount_nfs", _) => {
                self.other = true;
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
        if self.put_fails && self.puts.len() >= self.puts_good {
            return Err(format!("PUT /{bucket}/{key} to the upstream answered 500"));
        }
        self.puts.push(format!("/{bucket}/{key}"));
        Ok(())
    }

    fn get(&mut self, address: &str, path: &str) -> Result<(u16, String), String> {
        // The check asks the node's fronts only while it runs.
        if self.front_down {
            return Err(format!("GET http://{address}{path}: Connection refused"));
        }
        if path == "/metricz" {
            let mut named = if self.digest_shown {
                format!("tierstore_config_info{{sha256=\"{}\"}} 1\n", self.serving)
            } else {
                String::new()
            };
            if self.fds_shown {
                named.push_str(&format!("process_open_fds {}\n", self.open_fds()));
            }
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
        self.unmountable = args.get(1) == Some(&UNMOUNTABLE_CONFIG);
        if self.unmountable && self.unmountable_ends {
            return Err(format!(
                "{ROOT}/tierstore exited 1 before its start line: tierstore: fs.mountpoint /private/var/empty is owned by uid 0"
            ));
        }
        self.running = true;
        self.exit = None;
        self.serving = self.config_digest();
        self.mount_nfs();
        Ok(Started {
            line: START_LINE.to_owned(),
            front: FRONT.to_owned(),
            pid: PID,
        })
    }

    fn signal(&mut self, signal: Signal) -> Result<(), String> {
        if self.signal_fails {
            return Err(format!("{signal:?} to the node: No such process"));
        }
        // The check signals the node only while it runs.
        self.signals.push(signal);
        match signal {
            Signal::Usr2 if self.ignores_usr2 => {}
            Signal::Usr2 => match self.handover_ends {
                Some(exit) => self.end(exit),
                None if self.handover_front_gone => self.front_down = true,
                None => {
                    self.serving = self.config_digest();
                    self.closed = self.handover_closes_connection;
                    if self.handover_drops_mount {
                        self.nfs = false;
                    }
                    self.dead = self.handover_goes_dead && self.readers > 0;
                }
            },
            Signal::Term => {
                if let Some(exit) = self.term_ends {
                    self.end(exit);
                }
            }
            // A killed node cannot take its mount away.
            Signal::Kill => {
                self.running = false;
                self.exit = Some(Exit::Signal(9));
            }
        }
        Ok(())
    }

    fn ended(&mut self) -> Option<Exit> {
        if self.unmountable
            && self.running()
            && let Some(after) = self.unmountable_dies_after
        {
            if after == 0 {
                self.end(Exit::Code(1));
            } else {
                self.unmountable_dies_after = Some(after - 1);
            }
        }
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

    fn tail(&mut self, _path: &Path, lines: usize) -> Vec<String> {
        let from = self.log.len().saturating_sub(lines);
        self.log[from..].to_vec()
    }

    fn prepare(&mut self, _socket: &Path, _source: &Source, _tree: &str) -> Result<(), Asked> {
        self.connected()?;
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
        self.connected()?;
        if self.releases_good > 0 {
            self.releases_good -= 1;
            return Ok(());
        }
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

    fn slow_upstream(&mut self, delay: Duration) {
        self.upstream_delays.push(delay);
    }

    fn start_readers(&mut self, trees: &[(Tree, PathBuf)], readers: usize) {
        self.readers_started.push((trees.len(), readers));
        self.readers = readers;
        self.reads = Reads {
            passes: vec![0; readers],
            clean: vec![0; readers],
            ..Reads::default()
        };
    }

    fn reads(&mut self) -> Reads {
        self.reads.clone()
    }

    fn stop_readers(&mut self) -> Reads {
        self.readers = 0;
        std::mem::take(&mut self.reads)
    }

    fn hold_connections(&mut self, _address: &str, count: usize) -> Result<(), String> {
        self.holds.push(count);
        self.held = 0;
        if let Some(why) = &self.hold_fails {
            return Err(why.clone());
        }
        self.held = count;
        Ok(())
    }

    fn let_go_connections(&mut self) {
        self.held = 0;
    }

    fn descriptors(&self) -> Option<u64> {
        self.descriptors
    }

    fn now(&self) -> Duration {
        self.clock
    }

    fn pause(&mut self, span: Duration) {
        self.clock += span;
        self.read_a_pass();
        while self.watch && self.running() && self.next_look <= self.clock {
            self.look();
            self.next_look += WATCH_EVERY;
        }
        if self.unmountable && self.unmountable_watch_bare {
            self.not_ready = match self.not_ready.take() {
                Some(why) if why.contains('(') => {
                    Some("not mounted: /private/var/empty".to_owned())
                }
                _ => Some(Self::unmountable_reason()),
            };
        }
    }
}
