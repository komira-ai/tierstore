//! A model of a Mac and of the node the check starts on it, for the check's tests: the programs
//! the check runs answer as macOS's and the release's do, the node's mount, `/readyz`, `/metricz`
//! and provider answer as a release answers them, and the clock moves only when the check
//! pauses.
//!
//! The node is a release with tierstore's watch of its mount (komira-ai/tierstore#656) unless
//! [`Model::release_0_3_215`]: it looks at its mount every 5 seconds; with nothing mounted it
//! mounts again, and with another file system there `/readyz` answers 503 `not tierstore's mount:
//! ...` until it leaves. The release before it looked at its mount once, at its start, and
//! answered `/readyz` 200 whatever was mounted. The other switches each take away one thing a
//! release must do.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::time::Duration;

use tierstore_trees_api::provider::v1::Source;

use super::{Asked, Mac, Ran};
use crate::tree::Tree;

/// The mount point of the farm's file.
pub(crate) const POINT: &str = "/private/var/tierstore/fs";

/// The address of the model's upstream.
pub(crate) const UPSTREAM: &str = "127.0.0.1:9999";

/// How often the watch looks at the mount.
const WATCH_EVERY: Duration = Duration::from_secs(5);

/// A step's scripted answer: its exit status, standard output and standard error.
type Answer = (Option<i32>, String, String);

/// The model (module docs).
pub(crate) struct Model {
    pub root: bool,
    clock: Duration,
    pub files: BTreeMap<PathBuf, (Vec<u8>, u32)>,
    ran: Vec<String>,
    scripts: BTreeMap<String, VecDeque<Answer>>,
    forever: BTreeMap<String, String>,
    unstartable: Vec<String>,
    /// Commands (a prefix of the command line) that exit 1 with the standard error given.
    failing: Vec<(String, String)>,
    /// What `pkgutil --expand-full` made; `None`: a directory that cannot be listed.
    pub components: Option<Vec<String>>,
    pub puts: Vec<String>,
    pub put_fails: bool,
    /// A file the check cannot write.
    pub unwritable: Option<PathBuf>,
    // The node.
    started: bool,
    /// Whether the node mounts at its start.
    pub mounts: bool,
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
    /// `/readyz`'s answer in place of the node's own.
    pub readyz: Option<(u16, String)>,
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
            root: true,
            clock: Duration::ZERO,
            files: BTreeMap::new(),
            ran: Vec::new(),
            scripts: BTreeMap::new(),
            forever: BTreeMap::new(),
            unstartable: Vec::new(),
            failing: Vec::new(),
            components: Some(vec!["tierstore.pkg".to_owned()]),
            puts: Vec::new(),
            put_fails: false,
            unwritable: None,
            started: false,
            mounts: true,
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
            front_down: false,
            digest_shown: true,
            metricz_down: false,
            stuck_not_ready: false,
            serving: String::new(),
            handover_drops_mount: false,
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

    /// The next run of the hook step `key` (`<verb> <step>`) answers `code` and `stdout`.
    pub(crate) fn script(&mut self, key: &str, code: i32, stdout: &str) {
        self.script_err(key, Some(code), stdout, "");
    }

    /// As [`Model::script`], with an exit status that may be a signal's and a standard error.
    pub(crate) fn script_err(&mut self, key: &str, code: Option<i32>, stdout: &str, stderr: &str) {
        self.scripts.entry(key.to_owned()).or_default().push_back((
            code,
            stdout.to_owned(),
            stderr.to_owned(),
        ));
    }

    /// Every run of the hook step `key` defers with `report`.
    pub(crate) fn defer_forever(&mut self, key: &str, report: &str) {
        self.forever.insert(key.to_owned(), report.to_owned());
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

    fn nfs_line() -> String {
        format!("127.0.0.1:/ on {POINT} (nfs, nodev, nosuid, read-only, mounted by _tierstore)")
    }

    fn image_line() -> String {
        format!("/dev/disk4s1 on {POINT} (hfs, local, nodev, nosuid, mounted by root)")
    }

    /// The watch's look at the mount.
    fn look(&mut self) {
        match (self.nfs, self.other) {
            (false, false) => {
                // Not ready, then mounted again, which clears it.
                self.nfs = true;
                self.not_ready = None;
            }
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

    /// The hook step `key`, by its script, or as a release answers it.
    fn hook(&mut self, key: &str) -> Answer {
        if let Some(answer) = self.scripts.get_mut(key).and_then(VecDeque::pop_front) {
            return answer;
        }
        if let Some(report) = self.forever.get(key) {
            return (Some(75), report.clone(), String::new());
        }
        let config = self
            .files
            .get(Path::new(super::hook::CONFIG_FILE))
            .map(|(bytes, _)| tierstore::TreeDigest::of(bytes).to_string())
            .unwrap_or_default();
        match key {
            "update-hook cutover" => {
                self.started = true;
                self.nfs = self.mounts;
                self.serving = config;
            }
            "config-hook cutover" => {
                self.serving = config;
                if self.handover_drops_mount {
                    self.nfs = false;
                }
            }
            _ => {}
        }
        (Some(0), format!("{{\"step\":\"{key}\"}}"), String::new())
    }
}

impl Mac for Model {
    fn is_root(&self) -> bool {
        self.root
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
            (_, verb) if verb.ends_with("-hook") => {
                let key = format!("{verb} {}", args.get(1).copied().unwrap_or(""));
                let (code, stdout, stderr) = self.hook(&key);
                Ran {
                    code,
                    stdout,
                    stderr,
                }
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

    fn list(&mut self, dir: &Path) -> Result<Vec<String>, String> {
        self.components
            .clone()
            .ok_or_else(|| format!("{}: No such file or directory", dir.display()))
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
        if self.front_down {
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
            return Ok(answer.clone());
        }
        // Only the watch sets a reason, so a node without it is always ready.
        Ok(match &self.not_ready {
            Some(why) => (503, format!("{why}\n")),
            None => (200, "ready\n".to_owned()),
        })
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
        while self.watch && self.started && self.next_look <= self.clock {
            self.look();
            self.next_look += WATCH_EVERY;
        }
    }
}
