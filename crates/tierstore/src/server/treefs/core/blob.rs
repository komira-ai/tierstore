//! The bytes of a file of a tree: the cache file of its blob, or the span of the pack a file of a
//! placed tree is, filled through the cache first if the cache does not hold them.
//!
//! # One descriptor per file of the cache
//!
//! Every open of a file of a tree is a handle that holds the file it reads, until the kernel
//! releases it. The opens of a build's jobs open the same headers over and over, and the kernel
//! may release them long after the job closed them (a job's files are opened through its
//! overlay, whose lower layer is the mount). The handles of one file
//! therefore share one descriptor of the file of the cache ([`OpenFiles`]), so that the process
//! holds one descriptor per blob, or per pack, however many handles there are, and not one per
//! open: those would run out (`EMFILE`), and every open after them would fail.
//!
//! A descriptor is shared while the name in the cache still leads to the file it is open on: a
//! file of the cache that was replaced since (an evicted pack filled again is a new file) is
//! opened again, so that no span is read from a file that does not hold it.
//!
//! # A fill that fails
//!
//! A fill that fails for a reason that can pass (the node's permits are busy, the upstream
//! answered 5xx, the answer did not come in `fs.fetch_timeout`, the node is being replaced, a file
//! could not be opened) is asked again, after a pause of a second, [`FILL_TRIES`] times in all,
//! while time is left: every try of one open is answered by one end, `fs.fetch_timeout` after the
//! open began, and no pause is taken that would pass it. So an open holds a reader thread of the
//! mount no longer than one `fs.fetch_timeout` and its last open of the file, however many tries it
//! makes. A fill that still fails, or fails for a reason that does not pass (the upstream has no
//! such object, the bytes do not hash to the digest), fails the open with `EIO`.
//!
//! A file of the cache that cannot be opened for lack of descriptors (`EMFILE`, `ENFILE`) is not
//! filled (the cache holds it; a fill would find it there) and not tried again: the open fails at
//! once with `EIO`, its reason is `no descriptor: ` and what the system said, and it is counted
//! ([`Core::descriptor_failures`]), as is a fill that could not be made for the
//! same lack. A failed open is recorded on the
//! attachments of the tree, the runs' and the lookup's (`attach.rs`), and said on stderr at warn:
//! the tree, the path of the file in it, the blob and where it is read from, and the last answer.
//! The lines of one tree are said at most once in [`SAY_EVERY_MS`], each with the count of the
//! failures since the line before.

use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use crate::server::local_cache::blob_path;
use crate::server::local_cache::opens::Source;
use crate::tree_manifest::{BlobSource, EntryKind, TreeDigest, TreeEntry};

use super::super::attach::Failure;
use super::super::fills::{NO_DESCRIPTOR, Until, lacks_descriptors};
use super::super::ino;
use super::super::locked;
use super::super::tree::Tree;
use super::read::FileBytes;
use super::said::Failing;
use super::{Core, Errno, Loaded};

/// How many times a fill that fails for a reason that can pass is asked, the first time included.
pub(in crate::server::treefs) const FILL_TRIES: u32 = 3;

/// The least time between two lines about the failed opens of one tree, in milliseconds.
pub(in crate::server::treefs) const SAY_EVERY_MS: u64 = 10_000;

/// How many maps the shared descriptors are split in.
const SHARDS: usize = 16;

/// The least size of a map of the shared descriptors at which those that are closed are dropped:
/// then again at twice the size it has after.
const SWEEP_AT: usize = 64;

/// The words a fill that can pass is answered with, after the `fill: ` of a span: the node's
/// permits were busy, its upstream failed, it lost the lock of the cache or the bytes it read, or
/// its fill was cut short or stopped.
const PASSING: [&str; 8] = [
    "busy",
    "short",
    "read-only",
    "changed",
    "aborted",
    "io",
    "no space",
    "the filled range is no longer in the cache",
];

/// The words of a fill the cache gave no answer to in time (`AskError::TimedOut`): the cache's
/// fill goes on, and a fill asked again joins it.
const NO_ANSWER: &str = "the cache gave no answer in time";

/// Whether a fill that ended with `reason` may succeed if it is asked again: see [`PASSING`];
/// an upstream that answered a status of 500 or above but 501 (which is not implemented, and
/// stays so); no answer in time; and a file of the cache that could not be opened (`io: ...`). A
/// lack of descriptors (`no descriptor: ...`) does not pass.
pub(in crate::server::treefs) fn passes(reason: &str) -> bool {
    let words = reason.strip_prefix("fill: ").unwrap_or(reason);
    if let Some(status) = words.strip_prefix("upstream ") {
        return status
            .parse::<u16>()
            .is_ok_and(|status| status >= 500 && status != 501);
    }
    words == NO_ANSWER || words.starts_with("io: ") || PASSING.contains(&words)
}

/// What a failed open of a file of the cache is recorded as: `no descriptor: ` and what the system
/// said, for a lack of descriptors; `io: ` and what it said, for any other failure.
fn unopened(error: &io::Error) -> String {
    if lacks_descriptors(error).is_some() {
        format!("{NO_DESCRIPTOR}{error}")
    } else {
        format!("io: {error}")
    }
}

/// What opens a file of the cache: `File::open`, or what a test puts in its place.
pub(in crate::server::treefs) type Opener = Box<dyn Fn(&Path) -> io::Result<File> + Send + Sync>;

/// A file of the cache open for reading, with the device and inode it was opened on.
struct Open {
    file: Weak<File>,
    id: (u64, u64),
}

/// The files of the cache open for the handles of the core, by path: each shared by every
/// handle of it while one is open.
pub(in crate::server::treefs) struct OpenFiles {
    shards: [Mutex<Shard>; SHARDS],
    /// Opens a file of the cache.
    open: Opener,
    /// The opens of the core that failed for lack of descriptors, in all.
    short: AtomicU64,
}

/// One map of the shared descriptors, and how large it may grow before the closed are dropped.
#[derive(Default)]
struct Shard {
    files: HashMap<PathBuf, Open>,
    sweep_at: usize,
}

impl OpenFiles {
    /// No file open; the files are opened with `File::open`.
    pub(in crate::server::treefs) fn new() -> Self {
        Self::opening(Box::new(|path| File::open(path)))
    }

    /// No file open; the files are opened with `open`.
    pub(in crate::server::treefs) fn opening(open: Opener) -> Self {
        Self {
            shards: std::array::from_fn(|_| Mutex::new(Shard::default())),
            open,
            short: AtomicU64::new(0),
        }
    }

    /// The map that holds `path`.
    fn shard(&self, path: &Path) -> &Mutex<Shard> {
        use std::hash::{BuildHasher as _, BuildHasherDefault, DefaultHasher};
        let hash = BuildHasherDefault::<DefaultHasher>::default().hash_one(path);
        // The remainder is below `SHARDS`.
        &self.shards[(hash % SHARDS as u64) as usize]
    }

    /// The file at `path`, shared with every handle that has it open while the name leads to the
    /// same file; opened under the lock of its map, so that two opens of a file at once open it
    /// once.
    ///
    /// # Errors
    /// What the system said when there is no file at `path` or it cannot be opened.
    pub(in crate::server::treefs) fn get(&self, path: &Path) -> io::Result<Arc<File>> {
        let id = std::fs::metadata(path).map(|meta| (meta.dev(), meta.ino()))?;
        let mut shard = locked(self.shard(path));
        let held = shard
            .files
            .get(path)
            .filter(|open| open.id == id)
            .and_then(|open| open.file.upgrade());
        if let Some(file) = held {
            return Ok(file);
        }
        let opened = (self.open)(path)?;
        // The file opened, which another may have replaced at the name since the look.
        let id = opened
            .metadata()
            .map_or(id, |meta| (meta.dev(), meta.ino()));
        let file = Arc::new(opened);
        let open = Open {
            file: Arc::downgrade(&file),
            id,
        };
        let _ = shard.files.insert(path.to_owned(), open);
        if shard.files.len() > shard.sweep_at {
            shard.files.retain(|_, open| open.file.strong_count() > 0);
            shard.sweep_at = (shard.files.len() * 2).max(SWEEP_AT);
        }
        Ok(file)
    }

    /// The number of paths the maps hold, of files open or closed.
    #[cfg(test)]
    pub(in crate::server::treefs) fn entries(&self) -> usize {
        self.shards
            .iter()
            .map(|shard| locked(shard).files.len())
            .sum()
    }

    /// The number of files of the cache open now, each one descriptor, however many handles share
    /// it.
    pub(in crate::server::treefs) fn len(&self) -> usize {
        self.shards
            .iter()
            .map(|shard| {
                let shard = locked(shard);
                shard
                    .files
                    .values()
                    .filter(|open| open.file.strong_count() > 0)
                    .count()
            })
            .sum()
    }

    /// The opens of the core that failed for lack of descriptors since it was made.
    pub(super) fn short(&self) -> u64 {
        self.short.load(Ordering::Acquire)
    }
}

/// The lines said about the failed opens of one tree: when the last was said, and how many
/// failures came since.
#[derive(Debug, Default)]
pub(in crate::server::treefs) struct FailLog {
    said: Option<u64>,
    unsaid: u64,
}

impl FailLog {
    /// Counts one more failure at `now`; whether to say it, and how many failures before it were
    /// not said, if none was said in the last [`SAY_EVERY_MS`].
    pub(in crate::server::treefs) fn failed(&mut self, now: u64) -> Option<u64> {
        if self
            .said
            .is_some_and(|said| now.saturating_sub(said) < SAY_EVERY_MS)
        {
            self.unsaid += 1;
            return None;
        }
        self.said = Some(now);
        Some(std::mem::take(&mut self.unsaid))
    }

    /// [`FailLog::failed`] of a failure that is said whatever the time: how many failures before
    /// it were not said, if it is the line of the interval; else none, and it is not counted.
    pub(in crate::server::treefs) fn failed_first(&mut self, now: u64) -> u64 {
        self.failed(now).unwrap_or_else(|| {
            self.unsaid -= 1;
            0
        })
    }

    /// How long before `now` the last line was said; all of `now` if none was.
    pub(in crate::server::treefs) fn quiet_for(&self, now: u64) -> u64 {
        now.saturating_sub(self.said.unwrap_or(0))
    }

    /// The failures not said, which are not counted from now on.
    pub(in crate::server::treefs) fn take_unsaid(&mut self) -> u64 {
        std::mem::take(&mut self.unsaid)
    }
}

/// The line said about the failed open of `failure`, in the tree `digest` numbered `number`, of
/// `size` bytes read from `source` (none: the object of the blob, under `objects`, the first part
/// of the key of an object named by its hash), after `tries` fills, with `unsaid` failures of the
/// tree since the line before.
pub(in crate::server::treefs) fn said(
    (digest, number): (&TreeDigest, u64),
    failure: &Failure,
    (size, source, objects): (u64, Option<&BlobSource>, &str),
    (tries, unsaid): (u32, u64),
) -> String {
    let from = source.map_or_else(
        || format!("{objects}{}", failure.digest),
        |source| format!("{} @ {}", source.key, source.offset),
    );
    let more = match unsaid {
        0 => String::new(),
        1 => "; 1 more failed open of this tree since the last line".to_owned(),
        n => format!("; {n} more failed opens of this tree since the last line"),
    };
    format!(
        "tierstore fs: cannot open {} in the tree {digest} (number {number}): the blob {} of \
         {size} bytes from {from}: {} (after {tries} fills){more}",
        failure.path, failure.digest, failure.reason,
    )
}

impl Core {
    /// This core, opening the files of the cache with `open` (a test's).
    #[cfg(test)]
    pub(in crate::server::treefs) fn opening(mut self, open: Opener) -> Self {
        self.open_files = OpenFiles::opening(open);
        self
    }

    /// The files of the cache open for the handles now, each one descriptor: what the mount
    /// reports to the node as `held` (`tierstore_fs_cache_descriptors`).
    pub(in crate::server::treefs) fn open_descriptors(&self) -> usize {
        self.open_files.len()
    }

    /// The opens that failed for lack of descriptors since this process started.
    #[cfg(test)]
    pub(in crate::server::treefs) fn descriptor_failures(&self) -> u64 {
        self.open_files.short()
    }

    /// The end every try of one open that began at `begun` (on the core's clock) is answered by:
    /// `fs.fetch_timeout` after it.
    pub(super) fn open_until(&self, begun: u64) -> Until<'_> {
        let wait = u64::try_from(self.fills.answer_timeout().as_millis()).unwrap_or(u64::MAX);
        Until {
            clock: &*self.settings.clock,
            end_ms: begun.saturating_add(wait),
        }
    }

    /// The cache file of a blob, filled by `until` if the cache does not hold it, which sets
    /// `asked` to [`Source::Filled`]; why not, in the words of the cache's answer, or `io: `
    /// (`no descriptor: `) and what the system said. A file that cannot be opened for lack of
    /// descriptors is not filled.
    pub(super) fn cache_file(
        &self,
        (digest, size, source): (&TreeDigest, u64, Option<&BlobSource>),
        until: Until<'_>,
        asked: &mut Source,
    ) -> Result<Arc<File>, String> {
        let sha = digest.to_string();
        let path = blob_path(&self.settings.cache_path, &sha);
        match self.open_files.get(&path) {
            Ok(file) => return Ok(file),
            Err(error) if lacks_descriptors(&error).is_some() => return Err(unopened(&error)),
            Err(_) => {}
        }
        *asked = Source::Filled;
        let filled = match source {
            Some(source) => {
                self.fills
                    .fill_blob((&sha, size), (&source.key, source.offset), Some(until))
            }
            None => {
                let whole = format!("{}{sha}", self.fills.objects());
                self.fills.fill_blob((&sha, size), (&whole, 0), Some(until))
            }
        };
        filled.and_then(|()| self.open_files.get(&path).map_err(|error| unopened(&error)))
    }

    /// The span of the pack that a file of a placed tree is, which the node fills first if it does
    /// not hold it: asked of the node, which sets `asked` to [`Source::Filled`]; why not, as
    /// [`Core::cache_file`].
    fn span_file(
        &self,
        (digest, size, source): (&TreeDigest, u64, Option<&BlobSource>),
        until: Until<'_>,
        asked: &mut Source,
    ) -> Result<FileBytes, String> {
        let source = source.ok_or("the file has no source")?;
        let sha = digest.to_string();
        *asked = Source::Filled;
        let (base, path) =
            self.fills
                .span((&sha, size), (&source.key, source.offset), Some(until))?;
        let file = self
            .open_files
            .get(&path)
            .map_err(|error| unopened(&error))?;
        Ok(FileBytes { file, base, size })
    }

    /// The bytes of a file: the cache file of its blob, filled if it must be, which is pinned for
    /// the tree the first time it is opened under it (`Core::pin_once`); for a placed tree, the
    /// span of the pack, which the tree store pins. A fill that fails for a reason that can pass
    /// is asked again while time is left before the one end of the open, `fs.fetch_timeout`
    /// after `begun` (module docs). The span a placed tree is given is kept with the tree
    /// (`Loaded::keep_span`), for the opens that follow while its pack is open. `asked` is set to
    /// [`Source::Filled`] once a try asks the node for the bytes (`core/opens.rs`).
    ///
    /// An open that asked the node for the bytes waited on the fill from `begun` to its answer, or
    /// its failure: that time is added to the stall of every run's attachment of the tree
    /// (`attach.rs`). An open the cache answered adds nothing.
    ///
    /// # Errors
    /// [`Errno::Io`] for bytes that cannot be had: recorded on the attachments of the tree and
    /// said on stderr.
    pub(super) fn blob(
        &self,
        (loaded, number): (&Loaded, u64),
        entry: &TreeEntry,
        blob: (&TreeDigest, u64, Option<&BlobSource>),
        (begun, asked): (u64, &mut Source),
    ) -> Result<FileBytes, Errno> {
        let got = self.blob_tried((loaded, number), entry, blob, (begun, &mut *asked));
        if *asked == Source::Filled {
            let waited = self.now().saturating_sub(begun);
            self.state().attachments.stalled(number, waited);
        }
        got
    }

    /// [`Core::blob`], with no stall added.
    fn blob_tried(
        &self,
        (loaded, number): (&Loaded, u64),
        entry: &TreeEntry,
        blob: (&TreeDigest, u64, Option<&BlobSource>),
        (begun, asked): (u64, &mut Source),
    ) -> Result<FileBytes, Errno> {
        let until = self.open_until(begun);
        let mut tries = 0;
        let reason = loop {
            tries += 1;
            let got = if loaded.tree.location().is_some() {
                self.span_file(blob, until, asked)
                    .inspect(|bytes| loaded.keep_span(blob.0, bytes))
            } else {
                self.cache_file(blob, until, asked).map(|file| {
                    self.pin_once((loaded, number), blob.0);
                    FileBytes::whole(file, blob.1)
                })
            };
            let reason = match got {
                Ok(bytes) => return Ok(bytes),
                Err(reason) => reason,
            };
            if !(tries < FILL_TRIES && passes(&reason) && self.fills.rest_before(until)) {
                break reason;
            }
        };
        if reason.starts_with(NO_DESCRIPTOR) {
            let _ = self.open_files.short.fetch_add(1, Ordering::AcqRel);
        }
        let failure = self.failed((loaded, number), entry, blob.0, reason);
        let unsaid = self
            .lines
            .failed((number, Failing::Open), Some(&loaded.digest), self.now());
        if let Some(unsaid) = unsaid {
            let line = said(
                (&loaded.digest, number),
                &failure,
                (blob.1, blob.2, self.fills.objects()),
                (tries, unsaid),
            );
            tracing::warn!("{line}");
        }
        Err(Errno::Io)
    }

    /// What a read of the file `ino` at `offset` that failed for `why` is answered: `EIO`, said on
    /// stderr at warn, once in [`SAY_EVERY_MS`] for a tree (`core/said.rs`), with the tree, the
    /// path of the file in it, its blob and where it is read from, where the tree is in memory
    /// (and, for an entry of a lazy tree, was told of), and the inode alone where it is not. The
    /// kernel is told to drop what it kept of the file (`pages.rs`), and the first such read of
    /// the file since this process last vouched for its pages is said whatever the tree's other
    /// lines: a read that could not be answered whole, short or of bytes that cannot be had, is
    /// said once for every file it touched.
    pub(in crate::server::treefs) fn unreadable(&self, ino: u64, offset: u64, why: &str) -> Errno {
        let found = self.entry_in_memory(ino);
        // An entry of a lazy tree that no tree in memory was told of names no tree: number 0.
        let unknown = if ino::is_lazy(ino) {
            0
        } else {
            ino::split(ino).0
        };
        let number = found.as_ref().map_or(unknown, |(_, number, _)| *number);
        let digest = found.as_ref().map(|(loaded, _, _)| loaded.digest);
        let key = (number, Failing::Read);
        let unsaid = if self.pages.doubt(ino) {
            self.lines.failed_first(key, digest.as_ref(), self.now())
        } else {
            let Some(unsaid) = self.lines.failed(key, digest.as_ref(), self.now()) else {
                return Errno::Io;
            };
            unsaid
        };
        let more = match unsaid {
            0 => String::new(),
            1 => "; 1 more failed read of an open file of this tree since the last line".to_owned(),
            n => format!("; {n} more failed reads of open files of this tree since the last line"),
        };
        let file = self.file_at(ino, offset, found.as_ref());
        tracing::warn!("tierstore fs: cannot read {file}: {why}{more}");
        Errno::Io
    }

    /// The file `ino` at `offset`, as a line names it: its path in its tree, the tree, and its
    /// blob and where it is read from, where `found` has it; else the inode.
    fn file_at(
        &self,
        ino: u64,
        offset: u64,
        found: Option<&(Arc<Loaded>, u64, TreeEntry)>,
    ) -> String {
        let file = found.and_then(|(loaded, number, entry)| {
            let EntryKind::File {
                digest: blob,
                size,
                source,
                ..
            } = &entry.kind
            else {
                return None;
            };
            let from = source.as_ref().map_or_else(
                || format!("{}{blob}", self.fills.objects()),
                |source| format!("{} @ {}", source.key, source.offset),
            );
            Some(format!(
                "{} in the tree {} (number {number}) at {offset}: the blob {blob} of {size} bytes \
                 from {from}",
                entry_path(&loaded.tree, entry),
                loaded.digest,
            ))
        });
        file.unwrap_or_else(|| format!("the inode {ino} at {offset}"))
    }

    /// Records that the blob of the entry `entry` of the tree `number` could not be had, on every
    /// attachment of the tree; the failure. The entry of a lazy tree is named by its path
    /// (`core/lazy.rs`).
    pub(super) fn failed(
        &self,
        (loaded, number): (&Loaded, u64),
        entry: &TreeEntry,
        digest: &TreeDigest,
        reason: String,
    ) -> Failure {
        let failure = Failure {
            path: entry_path(&loaded.tree, entry),
            digest: digest.to_string(),
            reason,
        };
        self.record_failure(number, &failure);
        failure
    }
}

/// The path of `entry` in `tree`, from the root: an entry of a lazy tree is named by its path
/// (`core/lazy.rs`).
fn entry_path(tree: &Tree, entry: &TreeEntry) -> String {
    match tree.lazily() {
        Some(_) => entry.name.to_string(),
        None => path_of(tree, entry.index),
    }
}

/// The path of the entry `index` in its tree, from the root: `/a/b/c`.
pub(in crate::server::treefs) fn path_of(tree: &Tree, index: u32) -> String {
    let mut names = Vec::new();
    let mut at = tree.entry(index);
    while let Some(entry) = at {
        if entry.parent.is_some() {
            names.push(entry.name.to_string());
        }
        at = entry.parent.and_then(|parent| tree.entry(parent));
    }
    names.reverse();
    format!("/{}", names.join("/"))
}

#[cfg(test)]
#[path = "blob_tests.rs"]
mod tests;

#[cfg(test)]
#[cfg(target_os = "linux")]
#[path = "descriptor_tests.rs"]
pub(in crate::server::treefs) mod descriptor_tests;

#[cfg(test)]
#[path = "blob_deadline_tests.rs"]
mod deadline_tests;
