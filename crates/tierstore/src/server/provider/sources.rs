//! The sources this process prepared, and the four calls of the contract over them.
//!
//! A source this process prepared is held in a table, with the stage of its preparation, which a
//! `Mount` waits on. The table holds at most `trees.max_sources` sources, each charged one slot of
//! the sources' account (module `slots`): a `Prepare` of a new source past that is refused
//! `UNAVAILABLE` with the numbers of the account, and a `Release` or a `Sweep` makes room. A
//! preparation reads and makes its tree once its list is admitted by its bytes, in the account of
//! the tree lists (module `lists`); the others wait in that account's queue. What a release, a sweep or a mount needs beyond the table
//! it finds in the tree store by the source's path (module `names`), so that after a restart of
//! this process, which empties the table, a source the agent prepared before is still mounted and
//! released.
//!
//! The read path of `[cache]` is told of the trees placed before this process when the provider
//! starts and at each take of the cache's write role (module `serving`, [`resume`]).

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tierstore_limits::{Lease, Resource};
use tierstore_trees_api::provider::v1::{KeptAttempt, MountMode, Source};
use tokio::sync::{Semaphore, watch};

use super::missing::Missing;
use super::names::{SourceId, check_name, source_of};
use super::prepare::{Job, run};
use super::roots::renewed;
use super::serving::{Mounted, mounted, released as forget_served, resume, resume_one};
use super::timings::{Kept, Timings, keep, kept};
use super::waits::{self, Condition, Doing, HELD_PAST, Lines, Progress, Queue, Waited};
use super::{
    HANDED_OVER, MOUNT_WAIT, NO_WRITER, NOT_PREPARED_HERE, ProviderError, ProviderFlags,
    WRITER_WAIT,
};
use super::{lists, slots};
use crate::server::local_cache::trees::{LifeError, PlacementId, PreparePrefetch, TreeStore};
use crate::server::local_cache::{LocalCache, Mode, Preparations, QueuedReads, Unavailable};
use crate::{MAX_TREE_LIST_BYTES, Sleeper, TokioSleeper, TreeDigest};

/// What a `Mount` of a source whose tree is lost says after the cause.
pub(super) const LOST: &str = "the tree's packs could not be read: it is being prepared again";

/// What a `Mount` of a source this process did not prepare whose tree is lost says after the
/// cause: the provider holds no preparation of it to begin again, and the next `Mount` reads the
/// tree's sidecar again and opens a new session.
pub(super) const LOST_INHERITED: &str =
    "the tree's packs could not be read: the next Mount opens it again";

/// Where the preparation of a source is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Stage {
    /// The tree's sidecar is being read, or the tree made.
    Preparing,
    /// The tree is placed: it can be opened, and its files may still be filling.
    Placed,
    /// What the source names cannot be used: why.
    Refused(String),
    /// The preparation could not read the tree's sidecar or list, or list the tree's roots or
    /// write its root (module `roots`), for a reason that may pass: why. The next `Mount` starts it
    /// again.
    Failed(String),
    /// The tree store could not make the tree now (too many placements, trees off or read-only, a
    /// disk error): why. The next `Mount` starts it again.
    Unmade(String),
    /// The source was released.
    Released,
}

/// Whose a source is, as a preparation that placed its tree finds it.
pub(super) enum Owner {
    /// Still the preparation's own.
    Ours,
    /// A later preparation's: the source was released and prepared again meanwhile.
    Newer,
    /// Nobody's: the source was released.
    Gone,
}

/// What the provider holds of a source it prepared.
struct Held {
    /// The key of the tree list the source was prepared with, and the digest it names.
    key: String,
    digest: TreeDigest,
    /// The stage, which a `Mount` waits on.
    stage: Arc<watch::Sender<Stage>>,
    /// Set by a release: the preparation stops and gives up what it made.
    released: Arc<AtomicBool>,
    /// The times of the preparation that placed the tree, for the answer to `Mount`, and what
    /// its preparation does meanwhile (module `waits`).
    timings: Kept,
    /// The lease end of the last root written for the source (module `roots`): 0 while none was,
    /// as for a tree that gets none.
    rooted: Arc<AtomicU64>,
    /// The source's slot in the account of the sources (`slots.rs`), released with the entry.
    _slot: Lease,
}

/// The settings of the provider.
#[derive(Clone, Debug)]
pub(super) struct Settings {
    /// The mount of the node's file system.
    pub mountpoint: PathBuf,
    /// Whether this process serves the file system at `mountpoint` (the file has an `fs`
    /// interface, which a file with a provider must have); every `Prepare` and `Mount` is
    /// [`no_fs`] if not.
    pub served: bool,
    /// The longest read of the bytes of one file.
    pub fill_timeout: Duration,
    /// The longest a `Mount` waits for its tree.
    pub mount_wait: Duration,
    /// How long a placement lasts from its preparation, or from the last `Mount` that answered
    /// its directory, unless it is released.
    pub ttl: Duration,
    /// The largest sidecar read.
    pub max_list_bytes: usize,
    /// The most bytes of heap the reads queued by every preparation together hold
    /// ([`PREFETCH_QUEUE_BYTES`]).
    pub max_queued_bytes: u64,
    /// The most trees remembered with no L2 sidecar ([`MOST_MISSING`](super::missing::MOST_MISSING)).
    pub most_missing: usize,
}

/// The most bytes of heap the reads queued by the preparations of the node hold together: about a
/// hundred bytes for each file, so the reads of two or three million files. A preparation whose
/// reads do not fit queues none, and its files are read when first opened
/// (`local_cache/queued_reads.rs`).
pub(super) const PREFETCH_QUEUE_BYTES: u64 = 256 << 20;

/// The reason of every `Prepare` and `Mount` of a provider whose mount `mountpoint` no process of
/// this release serves: no `fs` interface serves it (a file that loads has one, so this is the
/// answer of a provider whose `served` flag is clear).
pub(super) fn no_fs(mountpoint: &std::path::Path) -> String {
    format!(
        "no file system serves {}: the node's file has no [[interface]] with type = \"fs\", and \
         tierstore fs is no longer a process of its own",
        mountpoint.display()
    )
}

/// What the preparations share.
pub(super) struct Shared {
    /// The node's trees.
    pub store: TreeStore,
    /// The node's cache, which the sidecars are read through.
    pub cache: LocalCache,
    pub settings: Settings,
    /// The reads of files of every source together: `trees.fill_concurrency` at once. Closed when
    /// the process stops, and the reads not begun are then not made.
    pub fills: Semaphore,
    /// The room of the reads queued, the node's (`local_cache/queued_reads.rs`).
    pub queued: Arc<QueuedReads>,
    /// Set when the process stops: a preparation waiting for the admission of its list then
    /// fails.
    pub stop: watch::Sender<bool>,
    /// The places of the preparations in the queue of the tree lists, in the order they join it.
    pub places: AtomicU64,
    /// The counts of the sources and the preparations (`local_cache/preparations.rs`).
    pub counts: Arc<Preparations>,
    /// The trees whose L2 sidecar the store did not have (module `missing`).
    pub missing: Missing,
    /// Held by a pass of [`resume`]: one at a time.
    pub resuming: tokio::sync::Mutex<()>,
    /// When the log last said each condition of a `Mount` (module `waits`).
    pub lines: Lines,
    /// What a renewal waits on before it tries its root again (module `roots`).
    pub sleeper: Arc<dyn Sleeper>,
    sources: Mutex<BTreeMap<SourceId, Held>>,
}

/// The mount provider of a node. A handle: clones share the table.
#[derive(Clone)]
pub(in crate::server) struct Provider {
    pub(super) shared: Arc<Shared>,
}

impl Shared {
    /// Whose the source `id` is, to the preparation whose release flag is `released`.
    pub(super) fn owner(&self, id: &SourceId, released: &Arc<AtomicBool>) -> Owner {
        let sources = self.sources.lock().unwrap_or_else(PoisonError::into_inner);
        match sources.get(id) {
            Some(held) if Arc::ptr_eq(&held.released, released) => Owner::Ours,
            Some(_) => Owner::Newer,
            None => Owner::Gone,
        }
    }
}

/// The line the log has at the start of a provider: the mode of its `Prepare`.
pub(super) fn mode_line(mode: PreparePrefetch) -> String {
    let what = match mode {
        PreparePrefetch::Background => "Prepare reads every file of a tree in the background",
        PreparePrefetch::None => "Prepare reads no file: each is read when first opened",
    };
    format!(
        "tierstore: mount provider: trees.prepare_prefetch = \"{}\": {what}",
        mode.name()
    )
}

impl Provider {
    /// The provider of the node whose trees are `store`, over `cache`, as the interface's `flags`
    /// say: its placements last `trees.ttl_max`, and it reads at most `trees.fill_concurrency`
    /// files at once, or none if `trees.prepare_prefetch` is `none`, which the log says once here.
    pub(in crate::server) fn new(
        store: TreeStore,
        cache: LocalCache,
        flags: &ProviderFlags,
    ) -> Self {
        tracing::info!("{}", mode_line(store.config().prepare_prefetch));
        let settings = Settings {
            mountpoint: flags.mountpoint.clone(),
            served: flags.served,
            fill_timeout: flags.fetch_timeout,
            mount_wait: MOUNT_WAIT,
            ttl: store.config().ttl_max,
            max_list_bytes: MAX_TREE_LIST_BYTES,
            max_queued_bytes: PREFETCH_QUEUE_BYTES,
            most_missing: super::missing::MOST_MISSING,
        };
        Self::with(store, cache, settings)
    }

    /// The same, with `settings`, waiting on the runtime's timer.
    pub(super) fn with(store: TreeStore, cache: LocalCache, settings: Settings) -> Self {
        Self::with_sleeper(store, cache, settings, Arc::new(TokioSleeper))
    }

    /// The same, waiting between the tries of a renewal's root on `sleeper`. It tells the cache's
    /// counts its bounds, which `/metricz` shows beside what is held, and tells the read path of
    /// the trees placed before this process, now and at each take of the cache's write role for
    /// as long as the provider lives ([`resume`]), on the runtime it is called on.
    pub(super) fn with_sleeper(
        store: TreeStore,
        cache: LocalCache,
        settings: Settings,
        sleeper: Arc<dyn Sleeper>,
    ) -> Self {
        let fills = Semaphore::new(store.config().fill_concurrency);
        let (queued, counts) = (cache.queued_reads(), cache.preparations());
        counts.set_sources(0);
        counts.set_limits(slots::budget(&store));
        lists::adopt(&store);
        queued.set_limit(settings.max_queued_bytes);
        let missing = Missing::new(settings.most_missing);
        let provider = Self {
            shared: Arc::new(Shared {
                store,
                cache,
                settings,
                fills,
                queued,
                stop: watch::channel(false).0,
                places: AtomicU64::new(0),
                counts,
                missing,
                resuming: tokio::sync::Mutex::new(()),
                lines: Lines::default(),
                sleeper,
                sources: Mutex::new(BTreeMap::new()),
            }),
        };
        let runtime = tokio::runtime::Handle::current();
        let shared = Arc::downgrade(&provider.shared);
        // After the tree store's own call, given when it was opened: the pass finds the
        // placements the take read.
        provider.shared.cache.before_read_write(Box::new(move || {
            shared.upgrade().is_some_and(|shared| {
                drop(runtime.spawn(async move { resume(&shared).await }));
                true
            })
        }));
        let shared = Arc::clone(&provider.shared);
        drop(tokio::spawn(async move { resume(&shared).await }));
        provider
    }

    /// `UNAVAILABLE` for `reason`, which says `why`, counted once, and said in the log once for
    /// each reason at most every 30 s (module `waits`).
    fn unavailable(&self, reason: Unavailable, why: String) -> ProviderError {
        self.shared.cache.provider_unavailable(reason);
        let condition = Condition::Unavailable(reason.label());
        if let Some(more) = self.due(condition) {
            tracing::warn!("{}", waits::unavailable(reason.label(), &why, more));
        }
        ProviderError::Unavailable(why)
    }

    /// Whether the log says `condition` now, and how many of it it did not say since (module
    /// `waits`).
    fn due(&self, condition: Condition) -> Option<u64> {
        let now = self.shared.cache.now_ms();
        self.shared.lines.due(condition, now)
    }

    /// `UNAVAILABLE` with [`no_fs`] if no process serves the mount.
    fn served(&self) -> Result<(), ProviderError> {
        if self.shared.settings.served {
            return Ok(());
        }
        let why = no_fs(&self.shared.settings.mountpoint);
        Err(self.unavailable(Unavailable::NoFs, why))
    }

    /// Returns once the cache holds the write role, which each call of the socket waits for: at
    /// once on a read-write cache; a cache promised the role at a hand-over's `ready` takes it
    /// at its predecessor's `written`. `UNAVAILABLE` ([`NO_WRITER`]) when it did not within
    /// [`WRITER_WAIT`], and at once ([`HANDED_OVER`]) from an instance that handed its writes
    /// over, whose socket lingers until its successor's replaces it. Both count as
    /// `not_ready`.
    ///
    /// # Errors
    /// [`ProviderError::Unavailable`], as above.
    pub(super) async fn writer(&self) -> Result<(), ProviderError> {
        let cache = &self.shared.cache;
        if cache.is_handed() {
            return Err(self.unavailable(Unavailable::NotReady, HANDED_OVER.to_owned()));
        }
        let mut modes = cache.watch_mode();
        let waited =
            tokio::time::timeout(WRITER_WAIT, modes.wait_for(|mode| *mode == Mode::ReadWrite))
                .await;
        if matches!(waited, Ok(Ok(_))) {
            return Ok(());
        }
        Err(self.unavailable(Unavailable::NotReady, NO_WRITER.to_owned()))
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<SourceId, Held>> {
        self.shared
            .sources
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Stops the reads of files and the preparations that have not begun: the process is
    /// stopping.
    pub(in crate::server) fn halt(&self) {
        self.shared.fills.close();
        self.shared.stop.send_replace(true);
    }

    /// `Prepare`: checks the source, the ref and the mode, and begins the preparation in the
    /// background. A source prepared before with the same ref is a success, and its preparation is
    /// begun again if it failed. The first `Prepare` of a run is the request of
    /// `tierstore_request_to_start_seconds` (`local_cache/starts.rs`).
    ///
    /// # Errors
    /// [`ProviderError::Invalid`] for a source or a ref that is not well formed;
    /// [`ProviderError::Refused`] for a mode other than read-only, or a source prepared with
    /// another ref; [`ProviderError::Unavailable`] ([`no_fs`]) if no process serves the mount,
    /// and for a new source while the table holds `trees.max_sources` sources, counted.
    pub(super) fn prepare(
        &self,
        source: Option<Source>,
        reference: &str,
        mode: i32,
    ) -> Result<(), ProviderError> {
        let id = SourceId::of(source)?;
        let content = &self.shared.cache.config().content_addressed;
        let digest = content.digest_of(reference).ok_or_else(|| {
            ProviderError::Invalid(format!(
                "the ref is not the key of a tree list: {} and 64 lowercase hex digits",
                content.objects()
            ))
        })?;
        if !matches!(
            MountMode::try_from(mode),
            Ok(MountMode::Unspecified | MountMode::ReadOnly)
        ) {
            let why = "tierstore makes read-only trees: the mode must be READ_ONLY";
            return Err(ProviderError::Refused(why.to_owned()));
        }
        self.served()?;
        // The first `Prepare` of the run stamps it; a later one keeps the stamp while the cache
        // keeps the run (until a release or a sweep of a source of it, or the cache's bound).
        self.shared.cache.run_requested(&id.run_dir());
        let mut sources = self.lock();
        if let Some(held) = sources.get(&id) {
            if held.key != reference {
                return Err(ProviderError::Refused(format!(
                    "the source was prepared with another ref, {}",
                    held.key
                )));
            }
            self.again_if_failed(&id, held);
            return Ok(());
        }
        let slot = slots::charge(&self.shared.store).map_err(|refusal| {
            self.shared.counts.refuse();
            ProviderError::Unavailable(slots::refused(&refusal))
        })?;
        let held = Held {
            key: reference.to_owned(),
            digest,
            stage: Arc::new(watch::channel(Stage::Preparing).0),
            released: Arc::new(AtomicBool::new(false)),
            timings: Kept::default(),
            rooted: Arc::new(AtomicU64::new(0)),
            _slot: slot,
        };
        self.start(&id, &held);
        sources.insert(id, held);
        self.shared.counts.set_sources(sources.len());
        Ok(())
    }

    /// Holds the source `id` as prepared with `key`, and gives the preparation to the test to run,
    /// begun now on the cache's clock.
    #[cfg(test)]
    pub(super) fn hold(&self, id: SourceId, key: &str) -> (Job, watch::Receiver<Stage>) {
        let held = Held {
            key: key.to_owned(),
            digest: (self.shared.cache.config().content_addressed)
                .digest_of(key)
                .expect("a list key"),
            stage: Arc::new(watch::channel(Stage::Preparing).0),
            released: Arc::new(AtomicBool::new(false)),
            timings: Kept::default(),
            rooted: Arc::new(AtomicU64::new(0)),
            _slot: slots::held(&self.shared.store),
        };
        let seen = held.stage.subscribe();
        let job = self.job(&id, &held);
        let mut sources = self.lock();
        sources.insert(id, held);
        self.shared.counts.set_sources(sources.len());
        (job, seen)
    }

    /// The stage of the source `id`, if it is held, as its preparation reports it: what a test
    /// waits on for the tree to be placed, since the tree is made on a blocking thread, which no
    /// count of turns of the scheduler waits for. Linux only, as its one user, `served_tests`.
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn seen(&self, id: &SourceId) -> Option<watch::Receiver<Stage>> {
        self.lock().get(id).map(|held| held.stage.subscribe())
    }

    /// Begins the preparation of `held` again if it failed.
    fn again_if_failed(&self, id: &SourceId, held: &Held) {
        if matches!(*held.stage.borrow(), Stage::Failed(_) | Stage::Unmade(_)) {
            self.start(id, held);
        }
    }

    /// Begins the preparation of the source `id`, held as `held`, on a task of its own.
    fn start(&self, id: &SourceId, held: &Held) {
        held.stage.send_replace(Stage::Preparing);
        let job = self.job(id, held);
        tokio::spawn(run(Arc::clone(&self.shared), job));
    }

    /// The preparation of the source `id`, held as `held`, begun now on the cache's clock: the
    /// times of an earlier one are dropped.
    fn job(&self, id: &SourceId, held: &Held) -> Job {
        keep(&held.timings, None);
        let began_ms = self.shared.cache.now_ms();
        held.timings.progress.set(Doing::Size, began_ms);
        Job {
            id: id.clone(),
            key: held.key.clone(),
            digest: held.digest,
            stage: Arc::clone(&held.stage),
            released: Arc::clone(&held.released),
            began_ms,
            timings: Arc::clone(&held.timings),
            rooted: Arc::clone(&held.rooted),
        }
    }

    /// `Mount`: the directory of the source's tree, once it is placed.
    ///
    /// # Errors
    /// As [`Provider::mount_timed`].
    #[cfg(test)]
    pub(super) async fn mount(&self, source: Option<Source>) -> Result<PathBuf, ProviderError> {
        self.mount_timed(source).await.map(|(path, _)| path)
    }

    /// `Mount`: the directory of the source's tree, once it is placed, and the times of the
    /// preparation that placed it: none for a tree this process did not place, or placed by a
    /// preparation that was then begun again. A `Mount` that answers the directory renews the
    /// placement's lease to `trees.ttl_max` from now ([`renew`](Self::renew)), and writes the root
    /// of the new lease end of a tree whose roots are all times ([`root`](Self::root)).
    ///
    /// # Errors
    /// [`ProviderError::Unavailable`] if no process serves the mount ([`no_fs`]), the tree is not
    /// placed within the wait, or its preparation failed (and is begun again), or the source was
    /// never prepared here, each counted under its reason;
    /// [`ProviderError::Refused`] if the ref cannot be used, or the source was released.
    pub(super) async fn mount_timed(
        &self,
        source: Option<Source>,
    ) -> Result<(PathBuf, Option<Timings>), ProviderError> {
        let id = SourceId::of(source)?;
        self.served()?;
        let path = self.shared.settings.mountpoint.join(id.path());
        let held = {
            let sources = self.lock();
            sources.get(&id).map(|held| {
                self.again_if_failed(&id, held);
                (
                    held.stage.subscribe(),
                    Arc::clone(&held.timings),
                    Arc::clone(&held.rooted),
                )
            })
        };
        let Some((mut stage, timings, rooted)) = held else {
            return self.mount_inherited(&id).await.map(|path| (path, None));
        };
        let now = self.wait(&id, &mut stage, &timings.progress).await?;
        match (now, self.placement_at(&id)) {
            // A placement whose lease ended without a release (a run that did not `Mount` it again
            // within `trees.ttl_max`, or a clock that moved) is made again.
            (Stage::Preparing | Stage::Placed, None) => {
                if let Some(held) = self.lock().get(&id) {
                    self.start(&id, held);
                }
                Err(self.unavailable(
                    Unavailable::TreeGone,
                    "the tree is gone: it is being prepared again".to_owned(),
                ))
            }
            (Stage::Preparing | Stage::Placed, Some(placement)) => {
                match mounted(&self.shared, &id, LOST).await {
                    Mounted::Ready => {
                        if let Some(end) = self.renew(&placement) {
                            self.root(placement, end, Some(rooted));
                        }
                        Ok((path, kept(&timings)))
                    }
                    // The tree is lost (4.6), or its list is not its image: the source is
                    // prepared again, and the agent asks again.
                    Mounted::Again(reason, why) => {
                        forget_served(&self.shared, &id);
                        if let Some(held) = self.lock().get(&id) {
                            self.start(&id, held);
                        }
                        Err(self.unavailable(reason, why))
                    }
                    Mounted::Unmade(why) => Err(self.unavailable(Unavailable::StoreFailed, why)),
                }
            }
            (Stage::Refused(why), _) => Err(self.refused(&id, why)),
            (Stage::Failed(why), _) => Err(self.unavailable(Unavailable::ReadFailed, why)),
            (Stage::Unmade(why), _) => Err(self.unavailable(Unavailable::StoreFailed, why)),
            (Stage::Released, _) => Err(self.refused(&id, "the source was released".to_owned())),
        }
    }

    /// The stage of the source `id` once its preparation, which says what it does in `progress`,
    /// is no longer preparing, waited for at most the `Mount`'s wait: the log says what it waits
    /// on once it has waited [`HELD_PAST`] (when its wait is longer), and why it is answered "not
    /// ready" at the end of its wait, once for each condition at most every 30 s (module `waits`).
    ///
    /// # Errors
    /// [`ProviderError::Unavailable`] "not ready" at the end of the wait, counted.
    async fn wait(
        &self,
        id: &SourceId,
        stage: &mut watch::Receiver<Stage>,
        progress: &Progress,
    ) -> Result<Stage, ProviderError> {
        let wait = self.shared.settings.mount_wait;
        let first = wait.min(HELD_PAST);
        if let Some(now) = until_prepared(stage, first).await {
            return Ok(now);
        }
        if first < wait {
            self.say_waiting(id, Waited::Held, progress);
            if let Some(now) = until_prepared(stage, wait - first).await {
                return Ok(now);
            }
        }
        self.say_waiting(id, Waited::NotReady(wait), progress);
        self.shared
            .cache
            .provider_unavailable(Unavailable::NotReady);
        Err(ProviderError::Unavailable("not ready".to_owned()))
    }

    /// Says in the log that a `Mount` of the source `id` waited as `waited` says for its
    /// preparation, which does what `progress` says, with the numbers of the tree lists, unless
    /// the log said the same condition within the last 30 s.
    fn say_waiting(&self, id: &SourceId, waited: Waited, progress: &Progress) {
        let doing = progress.get();
        let condition = match waited {
            Waited::Held => Condition::Held(doing.0),
            Waited::NotReady(_) => Condition::NotReady(doing.0),
        };
        let now = self.shared.cache.now_ms();
        if let Some(more) = self.shared.lines.due(condition, now) {
            let line = waits::waiting(&id.path(), waited, progress, &self.queue(), (now, more));
            tracing::warn!("{line}");
        }
    }

    /// `FAILED_PRECONDITION` for a `Mount` of the source `id`, which says `why`, said in the log
    /// once at most every 30 s (module `waits`).
    fn refused(&self, id: &SourceId, why: String) -> ProviderError {
        if let Some(more) = self.due(Condition::Refused) {
            tracing::warn!("{}", waits::refused(&id.path(), &why, more));
        }
        ProviderError::Refused(why)
    }

    /// The preparations of the node that have not placed their tree, by what each does, and the
    /// account of the tree lists.
    fn queue(&self) -> Queue {
        let row = self.shared.store.limits().row(Resource::TreeLists);
        let mut queue = Queue::new(row.held, row.budget);
        for held in self.lock().values() {
            if *held.stage.borrow() == Stage::Preparing {
                queue.add(&held.timings.progress);
            }
        }
        queue
    }

    /// `Mount` of the source `id` that this process did not prepare: the directory of its
    /// placement ([`Provider::placed`]), once the read path, if it serves the tree, has opened
    /// its session (module `serving`): the process before this one placed it, and this one may
    /// not have told the read path of it yet.
    ///
    /// # Errors
    /// [`ProviderError::Unavailable`] if the source has no placement (`NOT_PREPARED_HERE`); if its
    /// tree is lost ([`LOST_INHERITED`]) or its list is not an image of the tree (the read path
    /// forgets the source, and the next `Mount` reads its sidecar again and opens a new session);
    /// or if the tree's session cannot be opened now (the next `Mount` tries again); each counted
    /// under its reason.
    async fn mount_inherited(&self, id: &SourceId) -> Result<PathBuf, ProviderError> {
        let Some((placement, placed)) = self.placed(id) else {
            let why = NOT_PREPARED_HERE.to_owned();
            return Err(self.unavailable(Unavailable::NotPreparedHere, why));
        };
        resume_one(&self.shared, &placed).await;
        match mounted(&self.shared, &placed, LOST_INHERITED).await {
            Mounted::Ready => {
                if let Some(end) = self.renew(&placement) {
                    self.root(placement, end, None);
                }
                Ok(self.shared.settings.mountpoint.join(placed.path()))
            }
            // Lost, or its list is not its image: the read path forgets the source, and the next
            // `Mount` reads its sidecar again and opens a new session.
            Mounted::Again(reason, why) => {
                forget_served(&self.shared, &placed);
                Err(self.unavailable(reason, why))
            }
            Mounted::Unmade(why) => Err(self.unavailable(Unavailable::StoreFailed, why)),
        }
    }

    /// Renews the lease of `placement`, a source's that a `Mount` answers: it ends
    /// `trees.ttl_max` from now, so a source mounted again within its lease stays placed while
    /// nothing attaches it. A renewal the store cannot make (the cache does not hold the lock of
    /// its directory, as during a hand-over, or the placement ended meanwhile) leaves the lease,
    /// and the log says so: the `Mount` still answers the directory, and the next one renews it.
    /// Answers when the lease now ends, in milliseconds on the cache's clock, or `None` if it was
    /// not renewed.
    fn renew(&self, placement: &PlacementId) -> Option<u64> {
        let answer = self.shared.store.renew(placement, self.shared.settings.ttl);
        answer
            .inspect_err(|why| {
                tracing::warn!(
                    "tierstore: mount provider: the lease of {placement} was not renewed: {why}"
                );
            })
            .ok()
    }

    /// Writes the root of the lease of `placement`, renewed to end at `end`, on a task of its own,
    /// which tries it again while the placement is alive (module `roots`); the `Mount` does not
    /// wait for it. For a source this process prepared, `rooted` is the lease end of the last root
    /// written for it: a tree that got none gets none, and a lease that ends no later than that
    /// root needs none. A placement found after a
    /// restart is written for by what its tree's roots say.
    fn root(&self, placement: PlacementId, end: u64, rooted: Option<Arc<AtomicU64>>) {
        if let Some(rooted) = &rooted {
            let last = rooted.load(Ordering::SeqCst);
            if last == 0 || end <= last {
                return;
            }
        }
        let shared = Arc::clone(&self.shared);
        tokio::spawn(async move {
            if renewed(&shared, &placement, end).await
                && let Some(rooted) = rooted
            {
                rooted.fetch_max(end, Ordering::SeqCst);
            }
        });
    }

    /// The placement that serves `id` that this process did not prepare, and the source it was
    /// placed for: `id` if it is placed, or, for a source that names its attempt, the same source
    /// without an attempt, which a provider before attempts placed for it.
    fn placed(&self, id: &SourceId) -> Option<(PlacementId, SourceId)> {
        let unnumbered = id.unnumbered();
        std::iter::once(id)
            .chain((id.attempt != 0).then_some(&unnumbered))
            .find_map(|id| Some((self.placement_at(id)?, id.clone())))
    }

    /// `Release`: stops the source's preparation and removes its placement at once, ending the
    /// hold the file system's mount took at a lookup of the source's path
    /// (`TreeStore::release_now`), and forgets the request of its run. A tree in the mount's
    /// memory keeps serving; one it has to read again is gone. The tree goes with the placement
    /// unless another source's placement has the tree. A source that is not known is a success.
    /// A source that names its attempt is that attempt's alone: a later attempt of the run is
    /// another source, which this leaves as it is. Its release also releases the same source
    /// without an attempt, which only a provider before attempts, or the agent before it counted
    /// them, made: an attempt that is over.
    ///
    /// # Errors
    /// [`ProviderError::Invalid`] for a source that is not well formed;
    /// [`ProviderError::Unavailable`] if the store cannot change its directory now.
    pub(super) fn release(&self, source: Option<Source>) -> Result<(), ProviderError> {
        let id = SourceId::of(source)?;
        self.release_id(&id)?;
        if id.attempt != 0 {
            self.release_id(&id.unnumbered())?;
        }
        Ok(())
    }

    /// Releases `id`: whether there was anything to release.
    fn release_id(&self, id: &SourceId) -> Result<bool, ProviderError> {
        self.shared.cache.run_forgotten(&id.run_dir());
        let held = {
            let mut sources = self.lock();
            let held = sources.remove(id);
            self.shared.counts.set_sources(sources.len());
            held
        };
        forget_served(&self.shared, id);
        let mut was = false;
        if let Some(held) = held {
            held.released.store(true, Ordering::SeqCst);
            held.stage.send_replace(Stage::Released);
            was = true;
        }
        // After the flag: a preparation that places the tree after this lookup sees the flag and
        // releases the placement itself.
        if let Some(placement) = self.placement_at(id) {
            let refused = self
                .shared
                .store
                .release_now(&placement)
                .err()
                .filter(|why| *why != LifeError::UnknownPlacement);
            if let Some(why) = refused {
                let why = format!("the placement was not released: {why}");
                return Err(self.unavailable(Unavailable::NotReleased, why));
            }
            // Again once the placement is gone: a pass of `resume` that recorded the source
            // between the first and the removal is undone, and a later one finds no placement.
            forget_served(&self.shared, id);
            was = true;
        }
        Ok(was)
    }

    /// The placement whose location is exactly the path of `id`.
    fn placement_at(&self, id: &SourceId) -> Option<PlacementId> {
        self.shared
            .store
            .locate_fs(&id.path())
            .filter(|located| located.path.is_empty())
            .map(|located| located.placement)
    }

    /// `Sweep`: releases every source of `agent` that `keep` and `from` do not keep, those this
    /// process prepared and the placements under the agent's path; how many. A source is kept if
    /// its run is in `keep` or in `from`, unless it names its attempt and that is earlier than
    /// every attempt `from` names for its run (an attempt of 0 there keeps every attempt): a later
    /// attempt than the agent named is kept, and so is a source that names no attempt.
    ///
    /// # Errors
    /// [`ProviderError::Invalid`] for an agent that is not well formed; what a release gives.
    pub(super) fn sweep(
        &self,
        agent: &str,
        keep: &[String],
        from: &[KeptAttempt],
    ) -> Result<u32, ProviderError> {
        check_name("agent", agent)?;
        // The earliest attempt kept of each run kept: the least `from` names for it, else 0.
        let mut kept: BTreeMap<&str, u64> = BTreeMap::new();
        for entry in from {
            let floor = kept.entry(entry.run.as_str()).or_insert(entry.attempt);
            *floor = (*floor).min(entry.attempt);
        }
        for run in keep {
            kept.entry(run.as_str()).or_insert(0);
        }
        let swept = |id: &SourceId| {
            id.agent == agent
                && kept
                    .get(id.run.as_str())
                    .is_none_or(|&floor| id.attempt != 0 && id.attempt < floor)
        };
        let mut gone: BTreeSet<SourceId> = self
            .lock()
            .keys()
            .filter(|&id| swept(id))
            .cloned()
            .collect();
        let placed = self.shared.store.mount_paths();
        gone.extend(
            placed
                .iter()
                .filter_map(|path| source_of(path, agent))
                .filter(swept),
        );
        let mut released = 0;
        for id in &gone {
            released += u32::from(self.release_id(id)?);
        }
        Ok(released)
    }
}

/// The stage `stage` reaches once it is no longer preparing, if it does within `wait`. The
/// sender is dropped only after the source's stage was set to released.
async fn until_prepared(stage: &mut watch::Receiver<Stage>, wait: Duration) -> Option<Stage> {
    let waited = tokio::time::timeout(wait, stage.wait_for(|now| *now != Stage::Preparing));
    let seen = waited.await.ok()?;
    Some(seen.map_or(Stage::Released, |now| (*now).clone()))
}
