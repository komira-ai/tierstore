//! The trees served from a read path for the tests: the real mount protocol server (Linux), or
//! the reads in this process (the NFS front), over the in-process entry store, with the fake
//! engine of `tierstore-fetch-api` for fills, an admission over a device of a given free space,
//! and the fetch families of a registry of their own.

use std::io;
#[cfg(target_os = "linux")]
use std::os::fd::BorrowedFd;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use tierstore_entry::inproc::InProcStore;
use tierstore_evict::{Admission, CacheDevice, EvictConfig};
use tierstore_fetch_api::clock::MonotonicClock;
use tierstore_fetch_api::fake::FakeEngine;
#[cfg(target_os = "linux")]
use tierstore_fetch_api::list::NodeIndex;
use tierstore_metrics::{Cache, Fetch, FetchEngineConfig, Metrics};
use tierstore_testkit::dir::TestDir;
#[cfg(target_os = "linux")]
use tierstore_tree::{ReadStep, Stage, Staged, Tree};

use super::{ServedParts, ServedTrees};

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
    pub fetch: Arc<Fetch>,
    /// The node cache families (read by the Linux tests of the mount provider).
    #[cfg(target_os = "linux")]
    pub cache: Arc<Cache>,
    _dir: TestDir,
}

impl Served {
    /// Trees served through the mount protocol from a read path in a scratch directory named
    /// `name`, whose budget is `budget` bytes, on a device with `free` bytes free, on the runtime
    /// of the caller.
    #[cfg(target_os = "linux")]
    pub(in crate::server) fn new(name: &str, budget: u64, free: u64) -> Self {
        Self::with(name, budget, free, |parts| {
            ServedTrees::new(parts).expect("served trees")
        })
    }

    /// Trees served in this process (the NFS front, 5.6), as [`Served::new`] makes them.
    pub(in crate::server) fn in_process(name: &str, budget: u64, free: u64) -> Self {
        Self::with(name, budget, free, ServedTrees::in_process)
    }

    /// Trees made by `make` over a read path as [`Served::new`] says.
    fn with(
        name: &str,
        budget: u64,
        free: u64,
        make: impl FnOnce(ServedParts) -> ServedTrees,
    ) -> Self {
        let dir = TestDir::under(std::env::temp_dir(), name);
        let store = Arc::new(InProcStore::new(dir.path(), None).expect("an entry store"));
        let engine = Arc::new(FakeEngine::new());
        let registry = Metrics::new("test");
        let fetch = registry
            .fetch_engine(&FetchEngineConfig { drives: Vec::new() })
            .fetch;
        let cache = registry.node_cache().cache;
        let free = Arc::new(Free(AtomicU64::new(free)));
        let trees = make(ServedParts {
            entries: store.clone(),
            store: store.clone(),
            engine: engine.clone(),
            admission: Admission::new(store.clone(), free, EvictConfig::new(budget), cache.clone()),
            fetch: fetch.clone(),
            runtime: tokio::runtime::Handle::current(),
            clock: Arc::new(MonotonicClock::new()),
        });
        Self {
            trees: Arc::new(trees),
            engine,
            store,
            fetch,
            #[cfg(target_os = "linux")]
            cache,
            _dir: dir,
        }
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
