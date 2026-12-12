//! The requests of the file system's core, made by calls of the node's cache and tree store inside
//! the process that holds them (`docs/design/one-service.md`, section 1.5): each request is made by
//! the method of the cache or the tree store that does it, and is answered with the words of the
//! cache.
//!
//! # The write role
//!
//! Only the process that holds the lock of the cache directory writes the cache. A request made
//! while the cache is read-only waits for the write role (`LocalCache::watch_mode`), up to
//! `fs.fetch_timeout`, or to the end the request was given where that is sooner. During a live
//! update the wait has no such end: from the `ready` of a hand-over to this process until it takes
//! the write role (at its predecessor's `written`, or at the end of the predecessor's process) a
//! request waits for the hand-over, and its `fs.fetch_timeout` counts from the hand-over's end, so
//! no request of the mount fails because the write role has not moved yet ([`write_role`]). The mode says
//! read-write only after the tree store has read its directory again
//! (`LocalCache::before_read_write`), so a request that waited finds every placement the process
//! before this one made, also those made after this process opened its store: a read of a file
//! the process before opened is answered from it, not with `EIO` (a job that maps the file would
//! take that as SIGBUS). A read of the directory that fails is said on stderr, and the store's
//! next pass reads it again. A request still waiting for the write role at the end fails: a
//! fill or a span with the words `read-only`, which the core asks again while its open has time
//! and then fails with `EIO`; any other with [`AskError::ReadOnly`], or [`AskError::Spent`] where
//! the request's own end came first. A touch and the reports do not wait: the cache passes over a
//! touch while it is read-only, and the reports reach the cache's metrics at once, with no queue
//! and no thread of their own.
//!
//! # Threads
//!
//! The core is called on blocking threads (the FUSE readers, the blocking tasks of the NFS
//! frontend, which run in the wait lane of `crate::blocking`), never on a thread of the runtime.
//! A request that awaits the cache (a fill, a span, a put) runs as a task on the runtime of the
//! cache, and its caller waits for the answer on a channel, no longer than the wait above; the
//! fill or the put is a task of its own, which goes on when its caller stops waiting. The other
//! requests wait for the write role the same way and then call the cache or the tree store on
//! the caller's thread.
//!
//! # Checks
//!
//! The words a request is made of come from the trees (the keys of the upstream objects) and from
//! the names a job gives in the put directory, so they are checked first ([`checks`]), and a
//! request that fails a check is answered `refused` and the words of the refusal.

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::sync_channel;
use std::time::Duration;

use tokio::runtime::Handle;
use tokio::sync::watch;
use tokio::time::{Instant, timeout_at};

use crate::TreeDigest;
use crate::server::local_cache::layout::is_digest;
use crate::server::local_cache::trees::{
    FileSpan, FlatError, MappedLists, MountPlace, MountTree, ReadError, TreeStore, placement_id,
};
use crate::server::local_cache::{Blob, FillError, LocalCache, Mode, PinError, Repinning};

#[cfg(any(target_os = "linux", test))]
use crate::server::local_cache::large::stack::engine_config;
use crate::server::local_cache::served::{ObjectError, ObjectFile, ObjectSession, ServeError};

use super::fills::{AskError, FillFailure, PAUSE, Place, PlacedTree, Report, TreeAnswer, Until};
use checks::{Refusal, check_blob};

pub(super) mod checks;
#[cfg(any(target_os = "linux", test))]
pub(super) mod put;

/// Why a request got no answer.
#[derive(Debug, PartialEq, Eq)]
enum Missed {
    /// The cache did not take the write role in the wait.
    ReadOnly,
    /// The work did not end in the wait, or the runtime is gone.
    Late,
}

/// The answer to a request refused for `why`.
fn refused(why: &Refusal) -> String {
    format!("refused {why}")
}

/// The words of a fill or a span that got no answer: `read-only`, or `late`'s.
fn unfilled(missed: &Missed, late: AskError) -> String {
    match missed {
        Missed::ReadOnly => FillError::ReadOnly.to_string(),
        Missed::Late => late.to_string(),
    }
}

/// The error of a request that got no answer: [`AskError::ReadOnly`], or `late`.
fn unasked(missed: &Missed, late: AskError) -> AskError {
    match missed {
        Missed::ReadOnly => AskError::ReadOnly,
        Missed::Late => late,
    }
}

/// Waits for the write role of `cache`, whose mode `modes` watches, for a request that waits
/// `wait` (module docs): whether the cache is read-write, and the end the request's answer is
/// waited for by. While a hand-over to this process is under way (`LocalCache::is_promised`) the
/// wait does not run out, and `wait` counts from the end of the hand-over: the cache is then
/// read-write, or the take of the handed lock failed and the request waits as on any read-only
/// cache. A request that began before the promise and finds it at the end of its `wait` waits on
/// for the hand-over.
async fn write_role(
    cache: &LocalCache,
    modes: &mut watch::Receiver<Mode>,
    wait: Duration,
) -> (bool, Instant) {
    let mut end = Instant::now() + wait;
    loop {
        if cache.is_promised() {
            // The borrow of the mode the wait ends with is let go here, before the work. The
            // mode's sender is the cache's, which `cache` keeps: the wait ends by a change.
            let handed = modes
                .wait_for(|mode| *mode == Mode::ReadWrite || !cache.is_promised())
                .await
                .is_ok_and(|mode| *mode == Mode::ReadWrite);
            if handed {
                return (true, Instant::now() + wait);
            }
            // The take failed: the request waits as on any read-only cache, from now.
            end = Instant::now() + wait;
            continue;
        }
        let writable = modes.wait_for(|mode| *mode == Mode::ReadWrite);
        match timeout_at(end, writable).await {
            Ok(Ok(_)) => return (true, end),
            Err(_) if cache.is_promised() => {}
            Ok(Err(_)) | Err(_) => return (false, end),
        }
    }
}

/// Why a node with no read path reads no tree of folder records.
pub(super) const NO_READ_PATH: &str = "this node reads no tree of folder records: it has no read \
     path (its cold store is not of kind s3)";

/// Why an object of a tree of folder records gave no bytes.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum ObjectFailure {
    /// The cold store has no such object.
    Absent,
    /// The words of any other failure.
    Failed(String),
}

/// How long a read of a file of a tree of folder records is waited for: `fetch_timeout` past the
/// wait of the engine for a cold store that does not answer, as a served read's.
#[cfg(any(target_os = "linux", test))]
fn object_read_bound(fetch_timeout: Duration) -> Duration {
    let unavailable = Duration::from_millis(engine_config().unavailable_wait_ms);
    unavailable.saturating_add(fetch_timeout)
}

/// The node's cache and tree store, called in this process.
pub(super) struct InProcess {
    cache: LocalCache,
    /// The node's tree store, if it has one (`[trees]`).
    trees: Option<TreeStore>,
    /// The runtime the cache's work runs on.
    runtime: Handle,
    /// `fs.fetch_timeout`: how long a request waits for the write role and for its answer.
    fetch_timeout: Duration,
    /// Takes a pause between two tries of the core; a test replaces it.
    pause: Arc<dyn Fn(Duration) + Send + Sync>,
}

impl InProcess {
    /// The first part of the key of an object named by its hash, `<prefix>l/`, under the cache's
    /// folder of them (`[content_addressed]`): a file with no pack is the object of its blob there.
    pub(super) fn objects(&self) -> &str {
        self.cache.config().content_addressed.objects()
    }

    /// The requests of a core to `cache` and `trees`, whose work runs on `runtime`, each waiting
    /// at most `fetch_timeout`; the pauses between the core's tries are taken by `pause` (a sleep,
    /// but in a test).
    pub(super) fn new(
        (cache, trees): (LocalCache, Option<TreeStore>),
        runtime: Handle,
        fetch_timeout: Duration,
        pause: Arc<dyn Fn(Duration) + Send + Sync>,
    ) -> Self {
        Self {
            cache,
            trees,
            runtime,
            fetch_timeout,
            pause,
        }
    }

    /// Defers the cache's eviction until what is given is dropped
    /// ([`LocalCache::defer_eviction`]).
    pub(super) fn defer_eviction(&self) -> Repinning {
        self.cache.defer_eviction()
    }

    /// The session of the tree placed at `location` that the cache serves from its read path, if
    /// it does (`local_cache::served`).
    pub(super) fn served(
        &self,
        location: &str,
    ) -> Option<Arc<crate::server::local_cache::served::Session>> {
        self.cache.served()?.at(location)
    }

    /// Whether the tree placed at `location` is one the cache serves from its read path whose
    /// session is not open (a tree a process before this one placed, or one prepared with
    /// `trees.prepare_prefetch = "none"` and not mounted yet): [`InProcess::open_served`] opens
    /// it.
    pub(super) fn unopened(&self, location: &str) -> bool {
        self.cache
            .served()
            .is_some_and(|served| served.unopened(location))
    }

    /// The session of the tree placed at `location` that the cache serves from its read path, the
    /// one open or a new one ([`ServedTrees::open`]): opened on the runtime of the cache once the
    /// cache is read-write, as every request is (`call`, [`write_role`]), so an open during a
    /// hand-over to this process waits for it rather than asking for packs the process before
    /// still holds. A pack the process before still holds after that (a fill of its engine under
    /// way keeps its entry locked until that process exits, `served/hand.rs`) is refused: an open
    /// that fails so is tried again every [`PAUSE`] until `fs.fetch_timeout` from the first try
    /// would pass, so that a READ resent to this process is not answered `EIO` in the moment
    /// before the process before ends. The source stays known whatever the open answers: the next
    /// open of one of its files, or the next `Mount`, opens it again.
    ///
    /// # Errors
    /// Why the session could not be opened now (the last refusal of a pack where each try was
    /// refused one), or that the tree is not served from the read path.
    ///
    /// [`ServedTrees::open`]: crate::server::local_cache::served::ServedTrees::open
    pub(super) fn open_served(
        &self,
        location: &str,
    ) -> Result<Arc<crate::server::local_cache::served::Session>, String> {
        let unknown = || format!("the tree at {location} is not served from the read path");
        let served = Arc::clone(self.cache.served().ok_or_else(unknown)?);
        let digest = served.tree_at(location).ok_or_else(unknown)?;
        let fetch_timeout = self.fetch_timeout;
        let source = location.to_owned();
        let opened = self.call(fetch_timeout, async move {
            let last = Instant::now() + fetch_timeout.saturating_sub(PAUSE);
            loop {
                match served.open_for(&digest, Some(&source)).await {
                    Err(ServeError::Open(_)) if Instant::now() + PAUSE <= last => {
                        tokio::time::sleep(PAUSE).await;
                    }
                    opened => return opened.map_err(|why| why.to_string()),
                }
            }
        });
        match opened {
            Ok(opened) => opened,
            Err(Missed::ReadOnly) => Err(FillError::ReadOnly.to_string()),
            Err(Missed::Late) => Err(format!("no answer of its open in {:?}", self.fetch_timeout)),
        }
        .map_err(|why| format!("the session of the tree at {location} was not opened: {why}"))
    }

    /// The runtime the cache's work runs on, which the reads of a served tree park on, how long
    /// one of them waits ([`served_read_bound`]), and how long once a drain of the reads began
    /// (`fs.fetch_timeout`: a hand-over on a connection that cannot send requests again waits for
    /// every READ parked, and does not wait for the engine; where the kernel can, no drain of the
    /// reads begins).
    #[cfg(target_os = "linux")]
    pub(super) fn parker(&self) -> (Handle, (Duration, Duration)) {
        let bounds = (served_read_bound(self.fetch_timeout), self.fetch_timeout);
        (self.runtime.clone(), bounds)
    }

    /// How long a request given `until` waits, and what it fails with when it got no answer in
    /// that time: `fetch_timeout` and [`AskError::TimedOut`], or the time left before `until` and
    /// [`AskError::Spent`] where that is shorter.
    ///
    /// # Errors
    /// [`AskError::Spent`] when `until` has passed.
    fn wait(&self, until: Option<Until<'_>>) -> Result<(Duration, AskError), AskError> {
        match until.map(|until| until.left()) {
            Some(left) if left.is_zero() => Err(AskError::Spent),
            Some(left) if left < self.fetch_timeout => Ok((left, AskError::Spent)),
            _ => Ok((self.fetch_timeout, AskError::TimedOut)),
        }
    }

    /// The answer of `work`, run on the runtime as a task of its own once the cache is
    /// read-write, waiting `wait` in all for the write role and for the answer, past the wait for
    /// a hand-over to this process ([`write_role`]). A `work` that started goes on when its answer
    /// is not waited for; one that did not start never does. The request watches the mode of the
    /// cache until its wait for the write role ends, not up to its answer.
    ///
    /// # Errors
    /// [`Missed::ReadOnly`] if the cache did not take the write role in `wait`; [`Missed::Late`]
    /// if `work` did not end in it, or if the runtime is gone.
    fn call<T: Send + 'static>(
        &self,
        wait: Duration,
        work: impl Future<Output = T> + Send + 'static,
    ) -> Result<T, Missed> {
        let mut modes = self.cache.watch_mode();
        let cache = self.cache.clone();
        let (answer, answered) = sync_channel(1);
        // The task is dropped unrun on a runtime that is shutting down, and its end of the
        // channel with it.
        drop(self.runtime.spawn(async move {
            let (writer, end) = write_role(&cache, &mut modes, wait).await;
            // And the receiver of the mode, so the request watches the mode only while it waits:
            // once its caller has the answer it is no watcher (`LocalCache::mode_watchers`).
            drop(modes);
            let got = if writer {
                let done = timeout_at(end, tokio::spawn(work)).await;
                done.ok().and_then(Result::ok).ok_or(Missed::Late)
            } else {
                Err(Missed::ReadOnly)
            };
            let _ = answer.send(got);
        }));
        answered.recv().unwrap_or(Err(Missed::Late))
    }

    /// Waits for the cache to be read-write, as [`InProcess::call`] does, up to `fetch_timeout`.
    ///
    /// # Errors
    /// As [`InProcess::call`].
    fn writer(&self) -> Result<(), Missed> {
        self.call(self.fetch_timeout, async {})
    }

    /// The answer of the cache to a request whose words are what `answer` makes of it, once the
    /// cache is read-write.
    ///
    /// # Errors
    /// [`AskError::ReadOnly`] if it did not become so in `fetch_timeout`; [`AskError::TimedOut`]
    /// if the runtime is gone.
    fn asked(&self, answer: impl FnOnce(&LocalCache) -> String) -> Result<String, AskError> {
        self.writer()
            .map_err(|missed| unasked(&missed, AskError::TimedOut))?;
        Ok(answer(&self.cache))
    }

    /// Puts a blob in the cache by `fill`, answered by `until` where given; what `fill` gave.
    fn fill<T: Send + 'static>(
        &self,
        fill: impl Future<Output = Result<T, FillError>> + Send + 'static,
        until: Option<Until<'_>>,
    ) -> Result<T, FillFailure> {
        let (wait, late) = self.wait(until).map_err(|spent| spent.to_string())?;
        match self.call(wait, fill) {
            Ok(filled) => filled.map_err(|why| why.to_string()),
            Err(missed) => Err(unfilled(&missed, late)),
        }
    }

    /// The time an answer is waited for, and the write role of the cache: `fs.fetch_timeout`.
    pub(super) fn answer_timeout(&self) -> Duration {
        self.fetch_timeout
    }

    /// Puts the whole object `<prefix>l/<sha256>` in the cache, answered by `until`.
    ///
    /// # Errors
    /// The words of the fill's failure, or that it was not answered in time.
    pub(super) fn fill_manifest(&self, sha256: &str, until: Until<'_>) -> Result<(), FillFailure> {
        if !is_digest(sha256) {
            return Err(refused(&Refusal::Digest));
        }
        let (cache, sha256) = (self.cache.clone(), sha256.to_owned());
        self.fill(
            async move { cache.fill_manifest(&sha256).await },
            Some(until),
        )
    }

    /// A session of the read path for a tree of folder records mounted lazily (`core/lazy.rs`),
    /// which reads the tree's records and files as whole objects.
    ///
    /// None on a node with no read path (its cold store is not of kind `s3`).
    ///
    /// # Errors
    /// The words of the refusal: the trees are handed over to the instance that took over this
    /// one.
    pub(super) fn object_session(&self) -> Result<Option<Arc<ObjectSession>>, String> {
        let Some(served) = self.cache.served() else {
            return Ok(None);
        };
        served
            .objects()
            .map(|session| Some(Arc::new(session)))
            .map_err(|error| error.to_string())
    }

    /// The bytes of the TSTR folder record `trees/<digest>`, read whole through `session` and
    /// checked against the digest, answered by `until`.
    ///
    /// # Errors
    /// [`ObjectFailure::Absent`] when the cold store has no such record; the words of any other
    /// failure, or that it was not answered in time.
    pub(super) fn read_record(
        &self,
        session: &Arc<ObjectSession>,
        digest: &TreeDigest,
        until: Until<'_>,
    ) -> Result<Vec<u8>, ObjectFailure> {
        let (session, digest) = (Arc::clone(session), *digest);
        let key = crate::tree_record_key(&digest);
        self.fetched(
            async move { session.record(&key, digest.as_bytes()).await },
            Some(until),
        )
    }

    /// The file whose bytes are the whole object `<prefix>l/<sha256>` of `size` bytes, read
    /// through `session` and checked against `sha256`, answered by `until` where given.
    ///
    /// # Errors
    /// As [`InProcess::read_record`].
    pub(super) fn open_object(
        &self,
        session: &Arc<ObjectSession>,
        (sha256, size): (&TreeDigest, u64),
        until: Option<Until<'_>>,
    ) -> Result<Arc<ObjectFile>, ObjectFailure> {
        let (session, sha256) = (Arc::clone(session), *sha256);
        let key = format!("{}{sha256}", self.objects());
        self.fetched(
            async move { session.file(&key, size, sha256.as_bytes()).await },
            until,
        )
    }

    /// At most `size` bytes at `offset` of `file`, read on the runtime, waiting for cells the
    /// evictor took meanwhile up to `fs.fetch_timeout` past the engine's wait for an unanswering
    /// cold store.
    ///
    /// # Errors
    /// The words of the read's failure, or that it was not answered in time.
    #[cfg(any(target_os = "linux", test))]
    pub(super) fn read_object(
        &self,
        file: &Arc<ObjectFile>,
        offset: u64,
        size: u64,
    ) -> Result<Vec<u8>, String> {
        let file = Arc::clone(file);
        let read = async move { file.read(offset, size).await };
        let wait = object_read_bound(self.fetch_timeout);
        let (answer, answered) = sync_channel(1);
        drop(self.runtime.spawn(async move {
            let got = tokio::time::timeout(wait, read).await;
            let _ = answer.send(got);
        }));
        match answered.recv() {
            Ok(Ok(read)) => read.map_err(|error| error.to_string()),
            Ok(Err(_)) => Err(AskError::TimedOut.to_string()),
            Err(_) => Err("the runtime of the cache is gone".to_owned()),
        }
    }

    /// What `fetch` of the read path gave, run on the runtime once the cache is read-write, as a
    /// fill is, answered by `until` where given.
    fn fetched<T: Send + 'static>(
        &self,
        fetch: impl Future<Output = Result<T, ObjectError>> + Send + 'static,
        until: Option<Until<'_>>,
    ) -> Result<T, ObjectFailure> {
        let (wait, late) = self
            .wait(until)
            .map_err(|spent| ObjectFailure::Failed(spent.to_string()))?;
        match self.call(wait, fetch) {
            Ok(Ok(fetched)) => Ok(fetched),
            Ok(Err(ObjectError::Absent(_))) => Err(ObjectFailure::Absent),
            Ok(Err(why)) => Err(ObjectFailure::Failed(why.to_string())),
            Err(missed) => Err(ObjectFailure::Failed(unfilled(&missed, late))),
        }
    }

    /// Puts the new manifests of the tree whose root manifest is `root` in the cache, the cache
    /// going down the tree itself, within the time this request waits. The answer is never an
    /// error: a cache that did not fill them all leaves the rest to the reader, which fills them
    /// one at a time.
    pub(super) fn fill_tree(&self, root: &TreeDigest, until: Until<'_>) -> TreeAnswer {
        let (wait, late) = match self.wait(Some(until)) {
            Ok(wait) => wait,
            Err(spent) => return TreeAnswer::Failed(spent.to_string()),
        };
        let (cache, root) = (self.cache.clone(), *root);
        match self.call(wait, async move { cache.fill_tree(&root, wait).await }) {
            Ok(Ok(filled)) => TreeAnswer::Filled(filled),
            Ok(Err(why)) => TreeAnswer::Failed(why.to_string()),
            Err(missed) => TreeAnswer::Failed(unfilled(&missed, late)),
        }
    }

    /// Puts the blob `sha256` of `size` bytes at `offset` of the upstream object `key` in the
    /// cache, answered by `until` where given.
    ///
    /// # Errors
    /// As [`InProcess::fill_manifest`].
    pub(super) fn fill_blob(
        &self,
        (sha256, size): (&str, u64),
        (key, offset): (&str, u64),
        until: Option<Until<'_>>,
    ) -> Result<(), FillFailure> {
        check_blob((sha256, size), (key, offset)).map_err(|why| refused(&why))?;
        let (cache, sha256, from) = (self.cache.clone(), sha256.to_owned(), key.to_owned());
        let fill = async move {
            let blob = Blob {
                sha256: &sha256,
                size,
                from: &from,
                offset,
            };
            cache.fill_blob(&blob).await
        };
        self.fill(fill, until)
    }

    /// Counts the blobs as used now, at once: a read-only cache passes over them.
    pub(super) fn touch(&self, sha256: &[&str]) {
        self.cache.touch_blobs(sha256.iter().copied());
    }

    /// Pins `blobs` for `tree` of `mount`, once the cache is read-write: `ok <pinned> <refused>
    /// <absent>` (the blobs now pinned by the tree, the blobs refused for the cache's
    /// `pin_limit`, the blobs the cache does not hold), or the words of the refusal (`read-only`,
    /// or that the mount id `hold`, which the cache reserves, may not be named).
    ///
    /// # Errors
    /// The cache did not become read-write in `fetch_timeout`.
    pub(super) fn pin(&self, mount: &str, tree: &str, blobs: &[&str]) -> Result<String, AskError> {
        let blobs: Vec<String> = blobs.iter().map(|&blob| blob.to_owned()).collect();
        self.asked(|cache| {
            pinned(
                cache
                    .pin(mount, tree, &blobs)
                    .map(|got| format!("{} {} {}", got.pinned, got.refused, got.absent)),
            )
        })
    }

    /// Takes away the pins of `tree` of `mount`: `ok <blobs>` (the blobs the tree had pinned), or
    /// the words of the refusal, as [`InProcess::pin`].
    ///
    /// # Errors
    /// As [`InProcess::pin`].
    pub(super) fn unpin(&self, mount: &str, tree: &str) -> Result<String, AskError> {
        self.asked(|cache| pinned(cache.unpin(mount, tree).map(|count| count.to_string())))
    }

    /// Keeps the pins of `trees` of `mount` and takes away the others: `ok <trees>` (the trees
    /// whose pins were taken away), or the words of the refusal, as [`InProcess::pin`].
    ///
    /// # Errors
    /// As [`InProcess::pin`].
    pub(super) fn pins_live(&self, mount: &str, trees: &[String]) -> Result<String, AskError> {
        self.asked(|cache| pinned(cache.pins_live(mount, trees).map(|count| count.to_string())))
    }

    /// Puts the `size` bytes of the staged file at `path`, which hash to `sha256`, as the object
    /// `key`, create-only, waiting at most `wait`: opened once, and read once, hashed and stored in
    /// one pass as it streams to the upstream. The answer is the line of JSON of [`put`].
    ///
    /// # Errors
    /// The cache did not become read-write, or did not answer, in `wait`.
    #[cfg(any(target_os = "linux", test))]
    pub(super) fn put(
        &self,
        (key, sha256, size): (&str, &str, u64),
        path: &std::path::Path,
        wait: Duration,
    ) -> Result<String, AskError> {
        use checks::check_put;
        let checked = TreeDigest::from_hex(sha256)
            .ok_or(Refusal::Digest)
            .and_then(|digest| check_put(key, path).map(|()| digest));
        let digest = match checked {
            Ok(digest) => digest,
            Err(why) => return Ok(refused(&why)),
        };
        let (cache, key, path) = (self.cache.clone(), key.to_owned(), path.to_owned());
        let put = async move { put::answer(&cache, &key, digest, size, &path).await };
        self.call(wait, put)
            .map_err(|missed| unasked(&missed, AskError::TimedOut))
    }

    /// Where the path `path` of the mount is among the placements of the node; a placement found
    /// there is held for `mount` until [`InProcess::unplace`].
    ///
    /// # Errors
    /// That the cache did not become read-write in `fetch_timeout`.
    pub(super) fn place(&self, mount: &str, path: &str) -> Result<Place, String> {
        self.writer()
            .map_err(|missed| unasked(&missed, AskError::TimedOut).to_string())?;
        let Some(trees) = &self.trees else {
            return Ok(Place::Nothing);
        };
        Ok(match trees.mount_place(path) {
            MountPlace::Placement(id) => match trees.attach(&id, mount) {
                Ok(()) => Place::Tree(id.to_string()),
                // Ended between the look and the hold.
                Err(_) => Place::Nothing,
            },
            MountPlace::Above => Place::Dir,
            MountPlace::Nothing => Place::Nothing,
        })
    }

    /// The paths of the fs locations of the placements of the node.
    ///
    /// # Errors
    /// As [`InProcess::place`].
    pub(super) fn mounted(&self) -> Result<Vec<String>, String> {
        self.writer()
            .map_err(|missed| unasked(&missed, AskError::TimedOut).to_string())?;
        Ok(self
            .trees
            .as_ref()
            .map_or_else(Vec::new, TreeStore::mount_paths))
    }

    /// Where the tree of the placement `id` is read from.
    ///
    /// # Errors
    /// As [`InProcess::image_holding`].
    #[cfg(test)]
    pub(super) fn image(&self, id: &str) -> Result<PlacedTree, String> {
        self.image_holding(id, || ()).map(|(placed, _)| placed)
    }

    /// Where the tree of the placement `id` is read from, and for a tree that is flattened (not an
    /// image) what `hold` made before it was: the caller keeps it while it holds the flat tree, as
    /// the core holds a permit of the reads of trees for the read of a tree that has no image
    /// (`Core::read_tree`). An image is not flattened: `hold` is not called and none is given.
    ///
    /// # Errors
    /// `none` for a placement that is gone or a node with no tree store, `damaged`, `too large`,
    /// or the words of a refused id or of a cache that did not become read-write.
    pub(super) fn image_holding<H>(
        &self,
        id: &str,
        hold: impl FnOnce() -> H,
    ) -> Result<(PlacedTree, Option<H>), String> {
        let id = placement_id(id).ok_or_else(|| refused(&Refusal::Placement))?;
        self.writer()
            .map_err(|missed| unasked(&missed, AskError::TimedOut).to_string())?;
        let trees = self.trees.as_ref().ok_or("none")?;
        match trees.mount_tree_holding(&id, hold) {
            Ok((MountTree::Image { tree, paths }, held)) => {
                Ok((PlacedTree::Image { tree, paths }, held))
            }
            Ok((MountTree::Flat(flat), held)) => Ok((PlacedTree::Flat(flat), held)),
            Err(why) => Err(unread(&why).to_owned()),
        }
    }

    /// The file of the cache that holds the `size` bytes at `offset` of the pack `pack`, which
    /// hash to `sha256`, and the offset of their first byte in it, filled first if the cache does
    /// not hold them, answered by `until` where given.
    ///
    /// # Errors
    /// The words of the failure, `none` for a node with no tree store, or that it got no answer.
    pub(super) fn span(
        &self,
        (sha256, size): (&str, u64),
        (pack, offset): (&str, u64),
        until: Option<Until<'_>>,
    ) -> Result<(u64, PathBuf), String> {
        check_blob((sha256, size), (pack, offset)).map_err(|why| refused(&why))?;
        let digest = TreeDigest::from_hex(sha256).ok_or_else(|| refused(&Refusal::Digest))?;
        let trees = self.trees.clone().ok_or("none")?;
        let (wait, late) = self.wait(until).map_err(|spent| spent.to_string())?;
        let span = FileSpan {
            pack: pack.to_owned(),
            offset,
        };
        let fetched = async move { trees.fetch_span(&span, size, &digest).await };
        match self.call(wait, fetched) {
            Ok(Ok(held)) => Ok((held.offset, held.path)),
            Ok(Err(why)) => Err(why.to_string()),
            Err(missed) => Err(unfilled(&missed, late)),
        }
    }

    /// The span from the node's tree store, if the cache is read-write now and holds it; never
    /// waited for. A read-only cache's index is its holder's as of the last time this process
    /// read it, so a span it names is not taken: the open asks [`InProcess::span`], which waits
    /// for the write role. A span this process has not seen hash to the file's digest is not
    /// taken either: the open asks, and the ask hashes it first. So the open of a file of a placed
    /// tree whose checked bytes the node holds is answered by the reader that took it
    /// (`Core::open_now`).
    pub(super) fn span_held(
        &self,
        (_, size): (&str, u64),
        (pack, offset): (&str, u64),
    ) -> Option<(u64, PathBuf)> {
        let trees = self.trees.as_ref()?;
        if *self.cache.watch_mode().borrow() != Mode::ReadWrite {
            return None;
        }
        let held = trees.held_span(pack, offset, size)?;
        Some((held.offset, held.path))
    }

    /// Ends the hold, once the cache is read-write; nothing is lost if it does not become so.
    pub(super) fn unplace(&self, mount: &str, id: &str) {
        if self.writer().is_err() {
            return;
        }
        if let (Some(trees), Some(id)) = (&self.trees, placement_id(id)) {
            let _ = trees.detach(&id, mount);
        }
    }

    /// Ends the holds of `mount` on every placement but `ids`: `ok <holds ended>`, or the words of
    /// a refused id.
    ///
    /// # Errors
    /// As [`InProcess::pin`].
    pub(super) fn places_live(&self, mount: &str, ids: &[String]) -> Result<String, AskError> {
        let keep: Option<Vec<_>> = ids.iter().map(|id| placement_id(id)).collect();
        let Some(keep) = keep else {
            return Ok(refused(&Refusal::Placement));
        };
        let trees = self.trees.as_ref();
        self.asked(|_| {
            let ended = trees.map_or(0, |trees| trees.holds_live(mount, &keep));
            format!("ok {ended}")
        })
    }

    /// Tells the cache `report`, for its metrics: at once, on the caller's thread.
    pub(super) fn report(&self, report: Report) {
        match report {
            Report::Started(path) => {
                let _ = self.cache.run_started(&path);
            }
            Report::Attached(attach) => self.cache.tree_attached(attach),
            Report::Fetched(fetches) => self.cache.manifests_fetched(&fetches),
            Report::Levels(levels) => self.cache.tree_levels(levels),
            Report::Bounds(bounds) => self.cache.fs_bounds_reported(bounds),
            Report::Descriptors(descriptors) => self.cache.descriptors_reported(descriptors),
            Report::Holder(holder) => self.cache.holder_reported(holder),
            Report::Opens(opens) => self.cache.opens_reported(*opens),
            Report::TreeLists(lists) => self.cache.tree_lists_reported(lists),
            Report::Requests(requests) => self.cache.requests_reported(*requests),
            Report::RunAttached(attach) => self.cache.run_attached(attach),
            Report::RunDetached(detach) => self.cache.run_detached(detach),
            Report::PutCommitted(commit) => self.cache.put_committed(commit),
        }
    }

    /// The tree lists the node's tree store holds in memory, which the core shares; none for a
    /// node with no tree store, where the core keeps its own.
    pub(super) fn lists(&self) -> Option<Arc<MappedLists>> {
        self.trees.as_ref().map(|trees| Arc::clone(trees.lists()))
    }

    /// Waits `pause`: a sleep, or what a test puts in its place.
    pub(super) fn pause(&self, pause: Duration) {
        (self.pause)(pause);
    }

    /// Waits as long as the core waits between two tries.
    pub(super) fn rest(&self) {
        self.pause(PAUSE);
    }

    /// [`InProcess::rest`], if that leaves time before `until` for another try; whether it did.
    pub(super) fn rest_before(&self, until: Until<'_>) -> bool {
        // A pause that leaves no time would be followed by a try that is not made.
        if until.left() <= PAUSE {
            return false;
        }
        self.pause(PAUSE);
        true
    }
}

/// The answer to a pin request: `ok` and the numbers, or the words of the failure: a read-only
/// cache, or the reserved mount id `hold`.
fn pinned(done: Result<String, PinError>) -> String {
    match done {
        Ok(numbers) => format!("ok {numbers}"),
        Err(PinError::ReadOnly) => "read-only".to_owned(),
        Err(other) => other.to_string(),
    }
}

/// The words of an `image` whose tree cannot be read for `why`.
fn unread(why: &FlatError) -> &'static str {
    match why {
        FlatError::Read(ReadError::NoPlacement) => "none",
        FlatError::Read(_) => "damaged",
        FlatError::TooLarge => "too large",
    }
}

/// How long a READ of a served tree waits for its cells when `fs.fetch_timeout` is
/// `fetch_timeout`: the time the read path's fetch engine keeps asking a store that does not
/// answer for a fill before its cells fail (`store.unavailable_wait`, [`engine_config`]), and one
/// `fetch_timeout` past it for the engine's answer. So a READ is answered by the engine, with its
/// bytes once the store answers or `EIO` once the engine gives up, and not by its own bound while
/// the engine still asks: a store that answers nothing for a minute delays a job's read, and does
/// not fail it. A hand-over where the kernel can send requests again does not shorten it: the READ
/// is left parked and the successor parks it again with its own whole bound. Where the kernel
/// cannot, the hand-over cuts it to `fs.fetch_timeout` (`TreeReads::settle`).
#[cfg(target_os = "linux")]
pub(super) fn served_read_bound(fetch_timeout: Duration) -> Duration {
    object_read_bound(fetch_timeout)
}

#[cfg(test)]
#[path = "in_process_tests.rs"]
mod tests;
