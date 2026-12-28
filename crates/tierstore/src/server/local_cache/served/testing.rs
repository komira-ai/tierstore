//! The trees served from a read path for the tests: the real mount protocol server (Linux), or
//! the reads in this process (the NFS front), over the in-process entry store, with the fake
//! engine of `tierstore-fetch-api` for fills, an admission over a device of a given free space on
//! the store's resource manager, the fetch and first-touch families of a registry of their own, a
//! clock the test moves, and a timer it moves for the deadlines of mounts.

use std::io;
#[cfg(target_os = "linux")]
use std::os::fd::BorrowedFd;
use std::sync::Arc;
#[cfg(target_os = "linux")]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(target_os = "linux")]
use std::sync::{Mutex, mpsc};

#[cfg(target_os = "linux")]
use tierstore_entry::inproc::FDS_PER_ENTRY;
use tierstore_entry::inproc::InProcStore;
use tierstore_evict::{Admission, CacheDevice, EvictConfig};
#[cfg(target_os = "linux")]
use tierstore_evict::{EvictReport, Evictor, EvictorLock, Pause};
use tierstore_fetch::timer::ManualTimer;
use tierstore_fetch_api::clock::ManualClock;
#[cfg(target_os = "linux")]
use tierstore_fetch_api::entry::Entry as _;
#[cfg(target_os = "linux")]
use tierstore_fetch_api::entry::{EntrySpec, EntryStore as _};
use tierstore_fetch_api::fake::{FakeEngine, FakeUpstream};
#[cfg(target_os = "linux")]
use tierstore_fetch_api::ids::CellRun;
#[cfg(target_os = "linux")]
use tierstore_fetch_api::list::NodeIndex;
use tierstore_journal::{CommitPolicy, Committer};
use tierstore_limits::Manager;
use tierstore_limits::Resource;
#[cfg(target_os = "linux")]
use tierstore_limits::Resource::Descriptors;
#[cfg(target_os = "linux")]
use tierstore_metrics::FirstTouch;
#[cfg(target_os = "linux")]
use tierstore_metrics::labels::Ready;
use tierstore_metrics::{Cache, Fetch, FetchEngineConfig, Metrics};
use tierstore_testkit::dir::TestDir;
#[cfg(target_os = "linux")]
use tierstore_tree::{ReadStep, Stage, Staged, Tree};

use super::{ServedParts, ServedTrees};

/// What the store of [`Served`] charges its entries on.
enum Limits {
    /// A manager of its own that bounds nothing.
    Own,
    /// A manager of its own whose budget of descriptors holds this many entries.
    #[cfg(target_os = "linux")]
    Most(u64),
    /// This manager.
    On(Manager),
}

/// A cache device whose free bytes a test sets.
#[derive(Default)]
pub(in crate::server) struct Free(pub AtomicU64);

impl CacheDevice for Free {
    fn free_bytes(&self) -> io::Result<u64> {
        Ok(self.0.load(Ordering::SeqCst))
    }
}

/// Trees served over a fake engine.
pub(in crate::server) struct Served {
    pub trees: Arc<ServedTrees>,
    pub engine: Arc<FakeEngine>,
    pub store: Arc<InProcStore>,
    /// The committer the trees commit with before they let entries go.
    pub committer: Arc<Committer>,
    pub fetch: Arc<Fetch>,
    /// The node cache families (read by the Linux tests of the mount provider).
    #[cfg(target_os = "linux")]
    pub cache: Arc<Cache>,
    /// The first-touch families the trees of the FUSE front count into.
    #[cfg(target_os = "linux")]
    pub touches: Arc<FirstTouch>,
    /// The clock of the trees: their Prepares are stamped on it.
    pub clock: ManualClock,
    /// The timer of the trees' mounts: a mount waits for its turn until it passes its deadline.
    pub waits: ManualTimer,
    /// The directory of the read path, shared with every [`Served::beside`] of these trees.
    dir: Arc<TestDir>,
}

impl Served {
    /// Trees served through the mount protocol from a read path in a scratch directory named
    /// `name`, whose budget is `budget` bytes, on a device with `free` bytes free, on the runtime
    /// of the caller.
    #[cfg(target_os = "linux")]
    pub(in crate::server) fn new(name: &str, budget: u64, free: u64) -> Self {
        let dir = Arc::new(TestDir::under(std::env::temp_dir(), name));
        Self::with(dir, (budget, free), Limits::Own, |parts| {
            ServedTrees::new(parts).expect("served trees")
        })
    }

    /// Trees served as [`Served::new`] makes them, over a store whose manager's budget of
    /// descriptors holds `most` entries.
    #[cfg(target_os = "linux")]
    pub(in crate::server) fn entries_most(name: &str, budget: u64, free: u64, most: u64) -> Self {
        let dir = Arc::new(TestDir::under(std::env::temp_dir(), name));
        Self::with(dir, (budget, free), Limits::Most(most), |parts| {
            ServedTrees::new(parts).expect("served trees")
        })
    }

    /// Trees served through the mount protocol as [`Served::new`] makes them, over a store that
    /// charges its entries on `manager`, which the admission charges the trees' bytes on too, as
    /// the process's one manager is shared.
    #[cfg(target_os = "linux")]
    pub(in crate::server) fn on(name: &str, budget: u64, free: u64, manager: &Manager) -> Self {
        let dir = Arc::new(TestDir::under(std::env::temp_dir(), name));
        Self::with(dir, (budget, free), Limits::On(manager.clone()), |parts| {
            ServedTrees::new(parts).expect("served trees")
        })
    }

    /// Trees served through the mount protocol as [`Served::new`] makes them, by a second instance
    /// over the read path of these: a store, an engine and an admission of its own over the same
    /// `packs-v2/`, as the instance that an update starts has beside the one it takes over from.
    #[cfg(target_os = "linux")]
    pub(in crate::server) fn beside(&self, budget: u64, free: u64) -> Self {
        Self::with(self.dir.clone(), (budget, free), Limits::Own, |parts| {
            ServedTrees::new(parts).expect("served trees")
        })
    }

    /// Trees served in this process (the NFS front, 5.6), as [`Served::new`] makes them.
    pub(in crate::server) fn in_process(name: &str, budget: u64, free: u64) -> Self {
        let dir = Arc::new(TestDir::under(std::env::temp_dir(), name));
        Self::with(dir, (budget, free), Limits::Own, ServedTrees::in_process)
    }

    /// Trees served in this process as [`Served::in_process`] makes them, over a store that charges
    /// its entries on `manager`, which the admission charges the trees' bytes on too.
    pub(in crate::server) fn in_process_on(
        name: &str,
        budget: u64,
        free: u64,
        manager: &Manager,
    ) -> Self {
        let dir = Arc::new(TestDir::under(std::env::temp_dir(), name));
        let limits = Limits::On(manager.clone());
        Self::with(dir, (budget, free), limits, ServedTrees::in_process)
    }

    /// Trees served in this process as [`Served::in_process`] makes them, by a second instance
    /// over the read path of these, as [`Served::beside`] makes it.
    pub(in crate::server) fn beside_in_process(&self, budget: u64, free: u64) -> Self {
        Self::with(
            self.dir.clone(),
            (budget, free),
            Limits::Own,
            ServedTrees::in_process,
        )
    }

    /// Trees made by `make` over a read path in `dir` as [`Served::new`] says, with a budget of
    /// `budget` bytes on a device with `free` bytes free, whose store charges its entries as
    /// `limits` says.
    fn with(
        dir: Arc<TestDir>,
        (budget, free): (u64, u64),
        limits: Limits,
        make: impl FnOnce(ServedParts) -> ServedTrees,
    ) -> Self {
        let store = InProcStore::new(dir.path(), None).expect("an entry store");
        let store = Arc::new(match limits {
            Limits::Own => store,
            #[cfg(target_os = "linux")]
            Limits::Most(most) => store.with_limits(
                Manager::builder()
                    .budget(Descriptors, most * FDS_PER_ENTRY, "open entries")
                    .build(),
            ),
            Limits::On(manager) => store.with_limits(manager),
        });
        // The cache's bytes as the read path's process charges them (`large/limits.rs`): an
        // account of the mounts' holds, whose budget is the cache's.
        store.limits().count_holds(Resource::CacheDisk);
        store.limits().set_budget(Resource::CacheDisk, budget);
        let engine = Arc::new(FakeEngine::new());
        let committer = Arc::new(Committer::new(CommitPolicy::default()));
        let registry = Metrics::new("test");
        let fetch = registry
            .fetch_engine(&FetchEngineConfig { drives: Vec::new() })
            .fetch;
        let cache = registry.node_cache().cache;
        #[cfg(target_os = "linux")]
        let touches = registry.first_touch();
        let clock = ManualClock::new();
        let trees = make(ServedParts {
            entries: store.clone(),
            store: store.clone(),
            committer: committer.clone(),
            engine: engine.clone(),
            upstream: Arc::new(FakeUpstream::new()),
            admission: Admission::new(
                store.clone(),
                Arc::new(Free(AtomicU64::new(free))),
                EvictConfig::new(budget),
                cache.clone(),
                store.limits().clone(),
            ),
            fetch: fetch.clone(),
            #[cfg(target_os = "linux")]
            touches: touches.clone(),
            runtime: tokio::runtime::Handle::current(),
            clock: Arc::new(clock.clone()),
        });
        let waits = ManualTimer::new(ManualClock::new());
        Self {
            trees: Arc::new(trees.with_timer(Arc::new(waits.clone()))),
            engine,
            store,
            committer,
            fetch,
            #[cfg(target_os = "linux")]
            cache,
            #[cfg(target_os = "linux")]
            touches,
            clock,
            waits,
            dir,
        }
    }

    /// Pauses each mount the trees admit from now on, before its opens, until the test sends on
    /// the sender (each send lets one go on; once it is dropped, none waits): the flag is set once
    /// a mount is paused.
    #[cfg(target_os = "linux")]
    pub(in crate::server) fn paused(&self) -> (Arc<AtomicBool>, mpsc::Sender<()>) {
        let (asked, (go, wait)) = (Arc::new(AtomicBool::new(false)), mpsc::channel::<()>());
        let (flag, wait) = (asked.clone(), Mutex::new(wait));
        self.trees.jobs.pause_admitted(Arc::new(move || {
            flag.store(true, Ordering::SeqCst);
            let _ = crate::blocking::busy::parked(|| {
                wait.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .recv()
            });
        }));
        (asked, go)
    }

    /// Publishes the one cell of the first pack of `tree`, whose bytes are `bytes`.
    #[cfg(target_os = "linux")]
    pub(in crate::server) fn publish_first(&self, tree: &Tree, bytes: &[u8]) {
        let pack = tree.image().packs()[0].id.clone();
        let entry = self.store.entry(&pack).expect("the pack's entry");
        for cell in entry.claim(CellRun { first: 0, count: 1 }) {
            entry.publish(cell, bytes).expect("published");
        }
    }

    /// Opens the entry of `spec` in the store and publishes every cell of it, as a fill does: the
    /// cells are present and nothing holds the entry once this returns.
    #[cfg(target_os = "linux")]
    pub(in crate::server) fn filled(&self, spec: &EntrySpec) {
        const CELL: u64 = 1 << 20;
        let cells = u32::try_from(spec.size.div_ceil(CELL)).expect("a pack of the tests");
        let entry = self.store.open(spec).expect("the pack's entry");
        for cell in entry.claim(CellRun {
            first: 0,
            count: cells,
        }) {
            let at = u64::from(cell.cell()) * CELL;
            let len = usize::try_from(CELL.min(spec.size - at)).expect("a cell");
            entry.publish(cell, &vec![7; len]).expect("published");
        }
    }

    /// An eviction of the store to a target of 0 bytes, with no grace window, the evictor's lock
    /// in a scratch directory named `name`: what it let go of.
    #[cfg(target_os = "linux")]
    pub(in crate::server) fn evict_to_zero(&self, name: &str) -> EvictReport {
        let dir = TestDir::under(std::env::temp_dir(), name);
        let evictor = Evictor::new(
            self.store.clone(),
            EvictorLock::acquire(dir.path()).expect("the evictor lock"),
            Arc::new(self.clock.clone()),
            Arc::new(NoReaders),
            EvictConfig {
                grace_ms: 0,
                ..EvictConfig::new(1 << 30)
            },
            self.cache.clone(),
        );
        evictor.evict(0).expect("past the grace window")
    }

    /// `first_touch_total` by `ready` (yes, no), and the count and sum of `first_read_seconds`.
    #[cfg(target_os = "linux")]
    pub(in crate::server) fn touched(&self) -> ((u64, u64), (u64, f64)) {
        let ready = |r| self.touches.first_touch_total.with(r).get();
        let first_read = self.touches.first_read_seconds.with(());
        (
            (ready(Ready::Yes), ready(Ready::No)),
            (first_read.count(), first_read.sum()),
        )
    }

    /// `launch_before_ready_total`.
    pub(in crate::server) fn launched_before_ready(&self) -> u64 {
        self.fetch.launch_before_ready_total.with(()).get()
    }

    /// `store_pack_lost_total{phase="mid_job"}`.
    pub(in crate::server) fn lost_mid_job(&self) -> u64 {
        self.fetch
            .store_pack_lost_total
            .with(tierstore_metrics::labels::PackLostPhase::MidJob)
            .get()
    }
}

/// A pause the evictor never needs: no read is in flight while it runs.
#[cfg(target_os = "linux")]
struct NoReaders;

#[cfg(target_os = "linux")]
impl Pause for NoReaders {
    fn pause(&self, attempt: u32) {
        panic!("the evictor waited for readers (attempt {attempt}) with none in flight");
    }
}

#[cfg(target_os = "linux")]
/// A stage that reads into a buffer.
pub(in crate::server) struct Buffer;

#[cfg(target_os = "linux")]
/// The bytes a [`Buffer`] read.
pub(in crate::server) struct Filled(Vec<u8>);

#[cfg(target_os = "linux")]
impl Stage for Buffer {
    type Staged = Filled;
    type Error = io::Error;

    fn fill(self, data: BorrowedFd<'_>, offset: u64, len: usize) -> Result<Filled, io::Error> {
        let mut bytes = vec![0; len];
        let read = rustix::io::pread(data, &mut bytes, offset)?;
        bytes.truncate(read);
        Ok(Filled(bytes))
    }
}

#[cfg(target_os = "linux")]
impl Staged for Filled {
    type Back = Buffer;
    type Committed = Vec<u8>;

    fn commit(self) -> Vec<u8> {
        self.0
    }

    fn discard(self) -> Buffer {
        Buffer
    }
}

#[cfg(target_os = "linux")]
/// The index of the entry at `path` (names joined by `/`) of `tree`.
pub(in crate::server) fn index_of(tree: &Tree, path: &str) -> NodeIndex {
    let image = tree.image();
    path.split('/').fold(NodeIndex(0), |dir, name| {
        image
            .lookup(dir, name.as_bytes())
            .unwrap_or_else(|| panic!("no {name} in {path}"))
    })
}

#[cfg(target_os = "linux")]
/// A read of the whole file at `path` of `tree` (at most 1 MiB), into a buffer.
pub(in crate::server) fn read(tree: &Tree, path: &str) -> ReadStep<Buffer> {
    tree.read(index_of(tree, path), 0, 1 << 20, Buffer)
}
