//! The put ingest of a Mac (`local_cache.put_ingest`): the put directory of a job made of a plain
//! local directory, with no file system of tierstore's under it. A put directory is a directory
//! under the root whose path is at or under one of the prefixes the file names
//! (`local_cache.put_ingest_prefixes`), at any depth the put directory of Linux takes, by the same
//! rule ([`names`]); the client chooses the layout under the prefixes (jobscheduler's agent makes
//! `cas/b/<build>/<nonce>` under the prefix `cas/b/`). A job commits its object there in one of
//! two ways, both taken, so that the job's side and tierstore can change in either order:
//!
//! - With a marker that stays: an empty `pack.sha256-<hex>.part` made with a plain create (it
//!   declares the SHA-256 the object's bytes must have) and left there, and the bytes written as
//!   `pack.part` and renamed to `pack`. The declaration is on disk until the ingest finishes the
//!   file, so any instance finds it, whatever it saw before.
//! - With three renames, as into the put directory of Linux: `pack.part` renamed to
//!   `pack.sha256-<hex>.part`, and that renamed to `pack`. The declaration is on disk only between
//!   the two renames.
//!
//! The ingest watches the root, and for each committed name whose digest was declared it puts the
//! file's bytes, read once and hashed as they pass, as the create-only object whose key is the
//! file's path under the root (`<dir>/<name>`) and that names that digest (the put the Linux put
//! directory's commit makes, through the cache), then removes the file, then its marker if it has
//! one, and, when it is empty, its directory, unless that is the directory of a prefix or leads to
//! one. What an operator sets, and what the job runtime must do, is in the operations document
//! (`crates/tierstore/docs/operations.md`, "The put ingest").
//!
//! # What is seen, and when
//!
//! A plain directory keeps no record of the declaring name after the third of the three renames, so
//! the watcher ([`Watcher`]: FSEvents on macOS, inotify on Linux) is what sees it then: every path
//! an event names is looked at, and a `.sha256-<hex>.part` name is recorded as the declaration of
//! the committed name before it ([`ledger`]). A marker that stays is seen the same way, and by
//! every scan until it is removed. A whole scan of the root ([`scan`]) runs at the start, every
//! [`SCAN_EVERY`], and whenever the watcher says it lost events or a directory appeared: it finds
//! the committed files no event led to, the declarations of `.part` names still there (every
//! marker that stays), and the puts to try again.
//!
//! # What is stored, and what is refused
//!
//! - Only a regular file with one link directly in a put directory, under a name without `.part`,
//!   whose digest was declared, is put ([`store`]); its key is its path under the root. A file
//!   anywhere else under the root is left alone.
//! - Bytes that are not the declared digest (truncated, longer or changed), a key that holds other
//!   bytes, a size the upstream refuses, a link and a hard link are refused: nothing is stored, and
//!   the file and its marker are removed. So is a committed file whose digest was not declared
//!   within [`GRACE_MS`] of its first finding (one committed by the three renames while no instance
//!   watched, or whose events were lost; a marker that stays is found by the next scan instead).
//! - A committed file that is gone when its put opens it (finished by another instance) has its
//!   marker removed.
//! - A file that cannot be opened or read, and a put the upstream did not take, are left as they
//!   are and tried again at the next scan.
//! - `.part` names are never stored. A put directory that has not changed for a day
//!   ([`ABANDONED_MS`]: no name made, renamed or removed in it; a write into a file it holds does
//!   not change it) is taken for a job that ended without a commit: what it holds (a marker whose
//!   file never came, or one left by an instance stopped between a file and its marker, included)
//!   is removed but the put directories under it, which are judged each on its own, deepest
//!   first, and then the directory itself if that left it empty. The directory of a prefix, and a
//!   directory that leads to one, is never removed.
//!
//! Only the instance that holds the lock of the cache directory ingests, as only it binds the fill
//! socket: one that loses the lock stops (its running puts are dropped, their files left) and keeps
//! the declarations it saw for when it takes the lock again; its successor finds the files and the
//! markers with its first scan, and refuses the files committed by the three renames whose
//! declaration it did not see. At the halt the puts that are running are let finish; none is
//! started.
//!
//! # What it holds
//!
//! The queue of files waiting for a put holds at most a bound of files (`bounds`). A file past it
//! is counted, not queued, and left on disk for the next whole scan. The ledger and a whole scan
//! are not bounded (`bounds`).

mod bounds;
pub(in crate::server) mod chunks;
pub(in crate::server) mod config;
mod ledger;
mod names;
mod scan;
mod store;
#[cfg(target_os = "linux")]
mod watch_linux;
#[cfg(target_os = "macos")]
mod watch_macos;

#[cfg(test)]
mod bounds_tests;
#[cfg(test)]
mod ledger_tests;
#[cfg(test)]
mod names_tests;
#[cfg(test)]
mod scan_tests;
#[cfg(test)]
mod serve_edge_tests;
#[cfg(test)]
mod serve_layout_tests;
#[cfg(test)]
mod serve_marker_tests;
#[cfg(test)]
mod serve_tests;
#[cfg(test)]
mod store_tests;
#[cfg(test)]
mod testing;
#[cfg(target_os = "linux")]
#[cfg(test)]
mod watch_linux_tests;

use std::collections::BTreeSet;
use std::io;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt as _;
use tokio::sync::{Notify, watch};
use tokio::task::{self, JoinSet};

use super::local_cache::{LocalCache, Mode};
use crate::server::treefs::PutDir;
use crate::{Clock, Error, PutOutcome, SystemClock, TreeDigest};
use bounds::Bounds;
use ledger::{FileId, Ledger, Verdict};
use names::{Layout, Name, key_of, marker_of, name_of};
pub(in crate::server) use store::Refusal;
use store::{Identity, Outcome, identity_of, put_file};
#[cfg(target_os = "linux")]
use watch_linux::Watcher;
#[cfg(target_os = "macos")]
use watch_macos::Watcher;

/// How long a committed file whose digest was not declared waits for its declaration before it is
/// refused: far longer than an event takes to arrive.
pub(super) const GRACE_MS: u64 = 60_000;

/// The time between two whole scans of the root.
const SCAN_EVERY: Duration = Duration::from_secs(30);

/// How long a put directory stays unchanged before it is removed.
const ABANDONED_MS: u64 = 24 * 60 * 60 * 1000;

/// The most puts that run at once.
const MOST_PUTS: usize = 8;

/// What a watcher saw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Seen {
    /// A path, relative to the root, that changed: a name made, or renamed from or to.
    Path(PathBuf),
    /// A directory, relative to the root, that appeared or changed: what is in it may not have
    /// been seen.
    Dir(PathBuf),
    /// Events were dropped.
    Lost,
}

/// What the ingest did, for the tests to wait on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::server) enum Report {
    /// The ingest took the root: its watcher is in place (or could not be made) and its first scan
    /// is done.
    Watching,
    /// A whole scan of the root is done.
    Scanned,
    /// The put of the object `key` starts: its file is not opened before this is told.
    Putting { key: String },
    /// The object `key` is stored: `created` when this put made it.
    Stored { key: String, created: bool },
    /// The file of `key` is refused and removed.
    Refused { key: String, why: Refusal },
    /// The file of `key` is left, to be tried again.
    Left { key: String },
    /// The directory, relative to the root, was removed as abandoned.
    Abandoned { dir: PathBuf },
}

/// What is told each report, before the ingest goes on.
type Tell = Box<dyn Fn(Report) + Send + Sync>;

/// The ingest of one root into one cache.
pub(in crate::server) struct PutIngest {
    cache: LocalCache,
    root: PathBuf,
    /// Which directories under the root are put directories.
    layout: Layout,
    clock: Arc<dyn Clock>,
    tell: Option<Tell>,
    /// What the queue holds at most (`bounds`).
    bounds: Bounds,
}

impl PutIngest {
    /// The ingest of the put directories under `prefixes` of the root `root` into `cache`, on the
    /// clock of the machine.
    pub(in crate::server) fn new(cache: LocalCache, root: PathBuf, prefixes: &[String]) -> Self {
        Self {
            cache,
            root,
            layout: Layout::new(prefixes),
            clock: Arc::new(SystemClock),
            tell: None,
            bounds: Bounds::default(),
        }
    }

    /// The same, holding what `bounds` allow.
    #[cfg(test)]
    fn within(self, bounds: Bounds) -> Self {
        Self { bounds, ..self }
    }

    /// The same, on `clock`, telling `tell` what it does.
    #[cfg(test)]
    pub(in crate::server) fn telling(
        self,
        clock: Arc<dyn Clock>,
        tell: impl Fn(Report) + Send + Sync + 'static,
    ) -> Self {
        Self {
            clock,
            tell: Some(Box::new(tell)),
            ..self
        }
    }

    /// Ingests until `halt` is notified, while the cache holds the lock of its directory.
    pub(in crate::server) async fn serve(self, halt: Arc<Notify>) {
        let mut modes = self.cache.watch_mode();
        let mut ledger = Ledger::default();
        loop {
            let writable = *modes.borrow_and_update() == Mode::ReadWrite;
            if writable {
                let mut run = Run::new(&self, std::mem::take(&mut ledger));
                let halted = run.run(&halt, &mut modes).await;
                ledger = run.ledger;
                if halted {
                    break;
                }
                // The puts that ran were dropped with the run, and their files left; the
                // declarations are kept for the next run.
                ledger.drop_running();
                continue;
            }
            tokio::select! {
                biased;
                () = halt.notified() => break,
                _ = modes.changed() => {}
            }
        }
    }

    fn report(&self, report: Report) {
        if let Some(tell) = &self.tell {
            tell(report);
        }
    }
}

/// What a put that ended came to: the file, its key, the digest it was put with, the outcome and
/// the identity of the file it opened.
type Ended = (FileId, String, TreeDigest, Outcome, Option<Identity>);

/// One run of the ingest, while the cache holds the lock.
struct Run<'a> {
    ingest: &'a PutIngest,
    ledger: Ledger,
    puts: JoinSet<Ended>,
    /// The files to put when a put comes free.
    queue: BTreeSet<FileId>,
    watcher: Option<Watcher>,
}

/// The watcher of `root`, whose directories `layout` places. On macOS it is made in the work
/// lane: it waits for its stream to tell a probe.
async fn make_watcher(root: PathBuf, layout: Layout) -> io::Result<Watcher> {
    #[cfg(target_os = "macos")]
    {
        let made = crate::blocking::work(move || Watcher::new(&root, layout)).await;
        made.map_err(io::Error::other)?
    }
    #[cfg(target_os = "linux")]
    {
        Watcher::new(&root, layout)
    }
}

/// The next events of `watcher`, or never without one.
async fn next_seen(watcher: Option<&mut Watcher>, seen: &mut Vec<Seen>) -> io::Result<()> {
    match watcher {
        Some(watcher) => watcher.next(seen).await,
        None => std::future::pending().await,
    }
}

impl<'a> Run<'a> {
    fn new(ingest: &'a PutIngest, ledger: Ledger) -> Self {
        Self {
            ingest,
            ledger,
            puts: JoinSet::new(),
            queue: BTreeSet::new(),
            watcher: None,
        }
    }

    /// Runs until the halt (true, once the running puts have ended) or a change of the mode
    /// (false: the puts are dropped, and the files left).
    async fn run(&mut self, halt: &Notify, modes: &mut watch::Receiver<Mode>) -> bool {
        self.watcher = self.watch().await;
        self.scan().await;
        if self.watcher.is_some() {
            let shown = self.ingest.root.display();
            tracing::info!("tierstore: the put ingest watches {shown}");
        }
        self.ingest.report(Report::Watching);
        let mut every = tokio::time::interval(SCAN_EVERY);
        every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let _ = every.tick().await;
        loop {
            let mut seen = Vec::new();
            tokio::select! {
                biased;
                () = halt.notified() => {
                    while let Some(ended) = self.puts.join_next().await {
                        self.ended(ended);
                    }
                    return true;
                }
                _ = modes.changed() => return false,
                Some(ended) = self.puts.join_next() => self.ended(ended),
                got = next_seen(self.watcher.as_mut(), &mut seen) => match got {
                    Ok(()) => self.take(seen).await,
                    Err(why) => {
                        tracing::warn!("tierstore: the put ingest's watcher ended: {why}");
                        self.watcher = None;
                    }
                },
                _ = every.tick() => {
                    if self.watcher.is_none() {
                        self.watcher = self.watch().await;
                    }
                    self.scan().await;
                }
            }
        }
    }

    /// The watcher of the root, or none, said, when it cannot be made.
    async fn watch(&self) -> Option<Watcher> {
        let root = &self.ingest.root;
        match make_watcher(root.clone(), self.ingest.layout.clone()).await {
            Ok(watcher) => Some(watcher),
            Err(why) => {
                let shown = root.display();
                tracing::warn!("tierstore: the put ingest cannot watch {shown}: {why}");
                None
            }
        }
    }

    /// Takes what the watcher saw.
    async fn take(&mut self, seen: Vec<Seen>) {
        let mut rescan = false;
        for seen in seen {
            let rel = match seen {
                Seen::Lost | Seen::Dir(_) => {
                    rescan = true;
                    continue;
                }
                Seen::Path(rel) => rel,
            };
            let Some((dir, name)) = self.ingest.layout.file(&rel) else {
                continue;
            };
            match name_of(&name) {
                Name::Declares { name, sha256 } => self.declare(&dir, &name, sha256),
                Name::Committed => self.consider((dir, name)),
                Name::Part => {}
            }
        }
        if rescan {
            self.scan().await;
        }
        self.publish();
    }

    /// Records a declaration, and puts the file it is for if it was found waiting for it.
    fn declare(&mut self, dir: &PutDir, name: &str, sha256: TreeDigest) {
        if self.ledger.declare(dir, name, sha256) {
            self.consider((dir.clone(), name.to_owned()));
        }
    }

    /// The path of `id`.
    fn path_of(&self, id: &FileId) -> PathBuf {
        self.dir_path(&id.0).join(&id.1)
    }

    /// The path of the put directory `dir`.
    fn dir_path(&self, dir: &PutDir) -> PathBuf {
        self.ingest.root.join(dir.as_str())
    }

    /// Looks at the committed file `id`: puts it, refuses it, or leaves it for later.
    fn consider(&mut self, id: FileId) {
        let there = std::fs::symlink_metadata(self.path_of(&id));
        if !there.is_ok_and(|meta| !meta.is_dir()) {
            return;
        }
        if self.puts.len() >= MOST_PUTS {
            self.enqueue(id);
            return;
        }
        match self.ledger.verdict(&id, self.ingest.clock.now()) {
            Verdict::Store(sha256) => self.start(id, sha256),
            Verdict::Refuse => {
                let key = key_of(&id);
                self.refused(&id, &key, &Refusal::NoDigest, None, None);
            }
            Verdict::Running | Verdict::Wait => {}
        }
    }

    /// Queues `id` for the next put that comes free, unless the queue holds `bounds.queued` files
    /// and not this one: the file is counted and left on disk, and the next whole scan offers it
    /// again.
    fn enqueue(&mut self, id: FileId) {
        let gauges = self.ingest.cache.ingest_gauges();
        if self.queue.len() >= self.ingest.bounds.queued && !self.queue.contains(&id) {
            gauges.count_queue_full();
            return;
        }
        let _ = self.queue.insert(id);
        gauges.set_queued(self.queue.len());
    }

    /// Says what the queue holds now.
    fn publish(&self) {
        self.ingest
            .cache
            .ingest_gauges()
            .set_queued(self.queue.len());
    }

    /// Starts the put of `id`.
    fn start(&mut self, id: FileId, sha256: TreeDigest) {
        let key = key_of(&id);
        self.ingest.report(Report::Putting { key: key.clone() });
        let cache = self.ingest.cache.clone();
        let path = self.path_of(&id);
        let _ = self.puts.spawn(async move {
            // A put that panics ends as one the upstream did not take: its file is left, and its
            // entry in the ledger freed, to be put again.
            let put = AssertUnwindSafe(put_file(&cache, &key, sha256, &path)).catch_unwind();
            let (outcome, identity) = put.await.unwrap_or_else(|_| {
                let why = Error::Other("the put panicked".to_owned());
                (Outcome::Again(why), None)
            });
            (id, key, sha256, outcome, identity)
        });
    }

    /// Takes the end of a put, and starts the next one waiting.
    fn ended(&mut self, ended: Result<Ended, task::JoinError>) {
        match ended {
            Ok(ended) => self.outcome(ended),
            // Only a task that is aborted ends so (a panic is its outcome, above), and the puts
            // are aborted only with their run.
            Err(failed) => tracing::warn!("tierstore: a put of the put ingest ended: {failed}"),
        }
        while self.puts.len() < MOST_PUTS {
            let Some(next) = self.queue.pop_first() else {
                break;
            };
            self.consider(next);
        }
        self.publish();
    }

    /// Takes the outcome of a put.
    fn outcome(&mut self, (id, key, sha256, outcome, identity): Ended) {
        match outcome {
            Outcome::Stored(outcome) => {
                self.ledger.done(&id, true);
                self.remove(&id, identity, Some(sha256));
                let created = outcome == PutOutcome::Created;
                tracing::info!("tierstore: the put ingest stored {key}");
                self.ingest.report(Report::Stored { key, created });
            }
            Outcome::Refused(why) => {
                self.ledger.done(&id, true);
                self.refused(&id, &key, &why, identity, Some(sha256));
            }
            Outcome::Gone => {
                // Finished by someone else (an instance finishing its puts at a hand-off): its
                // declaration has nothing left to declare.
                self.ledger.done(&id, true);
                self.clear(&id, Some(sha256));
            }
            Outcome::Unreadable(why) => {
                self.ledger.done(&id, false);
                tracing::warn!("tierstore: the put ingest cannot read {key}, left: {why}");
                self.ingest.report(Report::Left { key });
            }
            Outcome::Again(why) => {
                self.ledger.done(&id, false);
                tracing::warn!("tierstore: the put ingest's put of {key} failed, left: {why}");
                self.ingest.report(Report::Left { key });
            }
        }
    }

    /// Refuses the file `id` (of `key`) for `why`: removes it (the file of `identity` only, if
    /// given) and the marker of `sha256`, the digest it was declared with, if it was; and says so.
    fn refused(
        &mut self,
        id: &FileId,
        key: &str,
        why: &Refusal,
        identity: Option<Identity>,
        sha256: Option<TreeDigest>,
    ) {
        self.remove(id, identity, sha256);
        let shown = self.path_of(id);
        let shown = shown.display();
        tracing::warn!("tierstore: the put ingest refused {shown}: {why}");
        let key = key.to_owned();
        let why = why.clone();
        self.ingest.report(Report::Refused { key, why });
    }

    /// Removes the file `id` (if `identity` is given, only while the path leads to that file: one
    /// the job put there since is left for the next scan, and its marker with it), then what
    /// [`Run::clear`] removes.
    fn remove(&self, id: &FileId, identity: Option<Identity>, sha256: Option<TreeDigest>) {
        let path = self.path_of(id);
        let now = identity_of(&path);
        if identity.is_none_or(|identity| now == Some(identity)) {
            let _ = std::fs::remove_file(&path);
        }
        let replaced = identity.is_some_and(|identity| now.is_some_and(|now| now != identity));
        self.clear(id, sha256.filter(|_| !replaced));
    }

    /// Removes what is left of the finished file `id`: the marker that declared `sha256` for it,
    /// if it was declared (`<name>.sha256-<hex>.part`, which a job may leave until the file is
    /// finished; a job that renamed it has none, and nothing is removed), and then its directory if
    /// that is empty now and is not the directory of a prefix or one that leads to one. The marker
    /// goes after the file: an instance stopped between the two leaves a marker with no file,
    /// swept with its directory after a day, never a file with no declaration.
    fn clear(&self, id: &FileId, sha256: Option<TreeDigest>) {
        if let Some(sha256) = sha256 {
            let marker = self.dir_path(&id.0).join(marker_of(&id.1, sha256));
            let _ = std::fs::remove_file(marker);
        }
        if !self.ledger.busy(&id.0) && !self.ingest.layout.holds_prefix(&id.0) {
            let _ = std::fs::remove_dir(self.dir_path(&id.0));
        }
    }

    /// A whole scan of the root (see the module docs).
    async fn scan(&mut self) {
        let root = self.ingest.root.clone();
        let layout = self.ingest.layout.clone();
        let found = crate::blocking::work(move || scan::scan(&root, &layout)).await;
        let found = found.unwrap_or_default();
        let now = self.ingest.clock.now();
        let old = |changed: u64| now.saturating_sub(changed) >= ABANDONED_MS;
        let live = found.dirs.keys().cloned().collect();
        self.ledger.keep_only(&live);
        let mut abandoned = Vec::new();
        for (dir, listed) in found.dirs {
            for (name, sha256) in listed.declared {
                let _ = self.ledger.declare(&dir, &name, sha256);
            }
            let kept = self.ledger.busy(&dir) || self.ingest.layout.holds_prefix(&dir);
            if old(listed.changed) && !kept {
                abandoned.push(dir);
                continue;
            }
            for name in listed.committed {
                self.consider((dir.clone(), name));
            }
        }
        // Deepest first: a directory's put directories sort after it.
        for dir in abandoned.iter().rev() {
            self.abandon(dir);
        }
        self.publish();
        self.ingest.report(Report::Scanned);
    }

    /// Removes the abandoned put directory `dir`: what it holds but the put directories under it,
    /// and then the directory itself, unless a put directory under it is left.
    fn abandon(&self, dir: &PutDir) {
        let path = self.dir_path(dir);
        let shown = path.display();
        let rel = Path::new(dir.as_str());
        // A directory that cannot be read (gone already) lists nothing, and its removal says why.
        let entries = std::fs::read_dir(&path).into_iter().flatten();
        for entry in entries.flatten() {
            let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
            let removed = if !is_dir {
                std::fs::remove_file(entry.path())
            } else if self
                .ingest
                .layout
                .dir(&rel.join(entry.file_name()))
                .is_none()
            {
                std::fs::remove_dir_all(entry.path())
            } else {
                // A put directory under it: judged on its own.
                continue;
            };
            if let Err(why) = removed {
                let entry = entry.path();
                let entry = entry.display();
                tracing::warn!("tierstore: the put ingest cannot remove {entry}: {why}");
            }
        }
        match std::fs::remove_dir(&path) {
            Ok(()) => {
                tracing::info!("tierstore: the put ingest removed the abandoned {shown}");
                self.ingest.report(Report::Abandoned {
                    dir: rel.to_owned(),
                });
            }
            // A put directory under it is left, and it with it.
            Err(why) if why.kind() == io::ErrorKind::DirectoryNotEmpty => {}
            Err(why) => tracing::warn!("tierstore: the put ingest cannot remove {shown}: {why}"),
        }
    }
}
