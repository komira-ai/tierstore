//! The requests of the file system's core, made by calls of the node's cache and tree store inside
//! the process that holds them (`docs/design/one-service.md`, section 1.5): each request is made by
//! the method of the cache or the tree store that does it, and is answered with the words of the
//! cache.
//!
//! # The write role
//!
//! Only the process that holds the lock of the cache directory writes the cache. A request made
//! while the cache is read-only waits for the write role (`LocalCache::watch_mode`), up to
//! `fs.fetch_timeout`. During a live update the wait has no such end: from the `ready` of a
//! hand-over to this process until it takes the write role (at its predecessor's `written`, or at
//! the end of the predecessor's process) a request waits for the hand-over, and its
//! `fs.fetch_timeout` counts from the hand-over's end, so no request of the mount fails because the
//! write role has not moved yet ([`write_role`]). The mode says read-write only after the tree
//! store has read its directory again (`LocalCache::before_read_write`), so a request that waited
//! finds every placement the process before this one made, also those made after this process
//! opened its store: a lookup of the file's tree the process before opened is answered from it, not
//! with `EIO`. A read of the directory that fails is said on stderr, and the store's next pass
//! reads it again. A request still waiting for the write role at the end fails with
//! [`AskError::ReadOnly`]. The reports do not wait: they reach the cache's metrics at once, with no
//! queue and no thread of their own.
//!
//! # Threads
//!
//! The core is called on blocking threads (the FUSE readers, the lookups of the NFS frontend,
//! which run in the wait lane of `crate::blocking`), never on a thread of the runtime.
//! A request that awaits the cache (a put) runs as a task on the runtime of the cache, and its
//! caller waits for the answer on a channel, no longer than the wait above; the put is a task of
//! its own, which goes on when its caller stops waiting. The other requests wait for the write
//! role the same way and then call the cache or the tree store on the caller's thread.
//!
//! # Checks
//!
//! The words a request is made of come from the names a job gives in the put directory and from
//! the placement ids of the requests, so they are checked first ([`checks`]), and a request that
//! fails a check is answered `refused` and the words of the refusal.

use std::future::Future;
use std::sync::Arc;
use std::sync::mpsc::sync_channel;
use std::time::Duration;

use tokio::runtime::Handle;
use tokio::sync::watch;
use tokio::time::{Instant, timeout_at};

use crate::TreeDigest;
use crate::server::local_cache::trees::{
    FlatError, MappedLists, MountPlace, MountTree, ReadError, TreeStore, placement_id,
};
use crate::server::local_cache::{LocalCache, Mode};

use super::fills::{AskError, PAUSE, Place, PlacedTree, Report};
use checks::Refusal;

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

    /// The session of the tree placed at `location` that the cache serves from its read path, if
    /// it does (`local_cache::served`).
    pub(super) fn served(
        &self,
        location: &str,
    ) -> Option<Arc<crate::server::local_cache::served::Session>> {
        self.cache.served()?.at(location)
    }

    /// Whether the cache serves trees from the read path, into which a placed tree can be taken
    /// over ([`Self::adopt`]).
    pub(super) fn adopts(&self) -> bool {
        self.cache.served().is_some()
    }

    /// The session of the tree placed at `location`, taken over into this process's read path if
    /// it has none (`local_cache/served/adopt.rs`): a tree the instance this one took over from
    /// placed. The tree is the one the tree store's placement at `location` names (the core
    /// knows a placed tree by its placement, not by the tree's digest). Waited for as
    /// [`Self::call`] waits, at most `fs.fetch_timeout`.
    ///
    /// # Errors
    /// Why the tree could not be taken over, in words for the log.
    pub(super) fn adopt(
        &self,
        location: &str,
    ) -> Result<Arc<crate::server::local_cache::served::Session>, String> {
        let digest = self.placed_tree(location)?;
        let cache = self.cache.clone();
        let path = location.to_owned();
        let adopted = self.call(self.fetch_timeout, async move {
            cache.adopt_served(&path, digest).await
        });
        match adopted {
            Ok(Ok(session)) => Ok(session),
            Ok(Err(why)) => Err(why.to_string()),
            Err(Missed::ReadOnly) => Err(format!(
                "the cache did not take the write role within {:?}",
                self.fetch_timeout
            )),
            Err(Missed::Late) => Err(format!(
                "the tree was not taken over within {:?}",
                self.fetch_timeout
            )),
        }
    }

    /// The tree the placement at the fs location `location` places, if one is there.
    ///
    /// # Errors
    /// No tree store, or no placement at `location`, in words for the log.
    fn placed_tree(&self, location: &str) -> Result<TreeDigest, String> {
        let trees = self.trees.as_ref().ok_or("the node has no tree store")?;
        trees
            .locate_fs(location)
            .filter(|located| located.path.is_empty())
            .map(|located| located.tree)
            .ok_or_else(|| format!("no placement is at {location}"))
    }

    /// The runtime the cache's work runs on, which the reads of a served tree park on, and how
    /// long one of them waits (`fs.fetch_timeout`).
    #[cfg(target_os = "linux")]
    pub(super) fn parker(&self) -> (Handle, Duration) {
        (self.runtime.clone(), self.fetch_timeout)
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
    /// `none` for a placement that is gone or a node with no tree store, `damaged`, `too large`,
    /// or the words of a refused id or of a cache that did not become read-write.
    pub(super) fn image(&self, id: &str) -> Result<PlacedTree, String> {
        let id = placement_id(id).ok_or_else(|| refused(&Refusal::Placement))?;
        self.writer()
            .map_err(|missed| unasked(&missed, AskError::TimedOut).to_string())?;
        let trees = self.trees.as_ref().ok_or("none")?;
        match trees.mount_tree(&id) {
            Ok(MountTree::Image { tree, paths }) => Ok(PlacedTree::Image { tree, paths }),
            Ok(MountTree::Flat(flat)) => Ok(PlacedTree::Flat(flat)),
            Err(why) => Err(unread(&why).to_owned()),
        }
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
    /// The cache did not become read-write in `fetch_timeout`.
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
            Report::Bounds(bounds) => self.cache.fs_bounds_reported(bounds),
            Report::Holder(holder) => self.cache.holder_reported(holder),
            Report::Opens(opens) => self.cache.opens_reported(*opens),
            Report::TreeLists(lists) => self.cache.tree_lists_reported(lists),
            Report::Requests(requests) => self.cache.requests_reported(*requests),
            Report::PutCommitted(commit) => self.cache.put_committed(commit),
        }
    }

    /// The tree lists the node's tree store holds in memory, which the core shares; none for a
    /// node with no tree store, where the core keeps its own.
    pub(super) fn lists(&self) -> Option<Arc<MappedLists>> {
        self.trees.as_ref().map(|trees| Arc::clone(trees.lists()))
    }

    /// Waits as long as the core waits between two tries of the announcement: a sleep, or what a
    /// test puts in its place.
    pub(super) fn rest(&self) {
        (self.pause)(PAUSE);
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

#[cfg(test)]
#[path = "in_process_tests.rs"]
mod tests;
