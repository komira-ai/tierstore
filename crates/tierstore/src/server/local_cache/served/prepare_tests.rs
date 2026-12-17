//! Prepare of a tree the cache holds already: a pack whose planned cells are ready in the store is
//! not ensured, so no `LOCATE` (a `HEAD` of the cold store) is sent for it, and a pack that is not
//! ready is ensured as before. The trees are served in this process over a real fetch engine,
//! whose `LOCATE`s the fake upstream counts.

use std::num::NonZeroUsize;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use bytes::Bytes;
use tierstore_entry::inproc::InProcStore;
use tierstore_evict::{Admission, EvictConfig};
use tierstore_fetch::timer::ManualTimer;
use tierstore_fetch::{EngineConfig, EngineParts, FetchEngine, Stats};
use tierstore_fetch_api::clock::ManualClock;
use tierstore_fetch_api::entry::EntryStore as _;
use tierstore_fetch_api::fake::{FakeObject, FakeUpstream};
use tierstore_fetch_api::ids::{CellRun, PackId, PackKey};
use tierstore_fetch_api::list::ListL2 as _;
use tierstore_fetch_api::upstream::Location;
use tierstore_hashpool::HashPool;
use tierstore_journal::{CommitPolicy, Committer};
use tierstore_list::{PackCells, PackInfo, TreeListL2, sidecar_from_v2};
use tierstore_metrics::{Fetch, FetchEngineConfig, Metrics};
use tierstore_testkit::dir::TestDir;

use super::testing::Free;
use super::{ServedParts, ServedTrees};
use crate::server::local_cache::large::testing::{Unlimited, generation, hot};
use crate::server::local_cache::pack_testing::distinct;
use crate::{BlobSource, ListEntry, ListKind, Mode, TreeDigest, TreeList};

/// The packs of the tests' tree: one file each, of one cell.
const PACKS: usize = 50;

/// The packs a test takes out of the cache between the two Prepares.
const EVICTED: usize = 10;

/// The bytes of the file of pack `i`.
fn bytes_of(i: usize) -> Vec<u8> {
    distinct(i, 1000 + i)
}

/// The key of pack `i`.
fn key_of(i: usize) -> String {
    format!("cas/pack/{i:02}")
}

/// Trees served in this process over a real engine, and the fake upstream it locates in.
struct Rig {
    trees: ServedTrees,
    store: Arc<InProcStore>,
    engine: Arc<FetchEngine>,
    upstream: Arc<FakeUpstream>,
    fetch: Arc<Fetch>,
    _dir: TestDir,
}

impl Rig {
    /// The rig over a scratch directory named `name`, with every pack of the tree in the upstream.
    fn new(name: &str) -> Self {
        let dir = TestDir::under(std::env::temp_dir(), name);
        let store = Arc::new(InProcStore::new(dir.path(), None).expect("an entry store"));
        let upstream = Arc::new(FakeUpstream::new());
        for i in 0..PACKS {
            let bytes = Bytes::from(bytes_of(i));
            let location = Location {
                generation: generation(1),
                size: Some(bytes.len() as u64),
                sources: vec![hot(bytes.len() as u64)],
                conflicts: Vec::new(),
            };
            let object = FakeObject {
                generation: generation(1),
                bytes,
                location,
            };
            upstream.insert(PackKey(key_of(i)), object);
        }
        let clock = ManualClock::new();
        let parts = EngineParts {
            store: store.clone(),
            upstream: upstream.clone(),
            budget: Arc::new(Unlimited),
            verifier: Arc::new(
                HashPool::start(NonZeroUsize::MIN, Arc::new(clock.clone())).expect("a hash pool"),
            ),
            // No test moves the engine's clock: no timer of the engine fires.
            timer: Arc::new(ManualTimer::new(clock.clone())),
            cache_metrics: None,
        };
        let engine = Arc::new(FetchEngine::new(
            parts,
            EngineConfig::default(),
            &tokio::runtime::Handle::current(),
        ));
        let registry = Metrics::new("test");
        let fetch = registry
            .fetch_engine(&FetchEngineConfig { drives: Vec::new() })
            .fetch;
        let cache = registry.node_cache().cache;
        let free = Arc::new(Free(AtomicU64::new(1 << 40)));
        let trees = ServedTrees::in_process(ServedParts {
            entries: store.clone(),
            store: store.clone(),
            committer: Arc::new(Committer::new(CommitPolicy::default())),
            engine: engine.clone(),
            upstream: upstream.clone(),
            admission: Admission::new(
                store.clone(),
                free,
                EvictConfig::new(1 << 30),
                cache,
                tierstore_limits::Manager::unlimited(),
            ),
            fetch: fetch.clone(),
            #[cfg(target_os = "linux")]
            touches: registry.first_touch(),
            runtime: tokio::runtime::Handle::current(),
            clock: Arc::new(clock),
        });
        Self {
            trees,
            store,
            engine,
            upstream,
            fetch,
            _dir: dir,
        }
    }

    /// Whether the store holds every cell of the pack `id` ready.
    fn whole(&self, id: &PackId) -> bool {
        self.store.get(id).is_some_and(|entry| {
            let state = entry.state();
            state.ready(CellRun {
                first: 0,
                count: state.cell_count(),
            })
        })
    }

    /// The tree opened for the source `path` and prepared; how many ensures its Prepare asked.
    /// The source is released and the session dropped once the engine has published
    /// `published` cells in all and forgot every fill, each of which let go of its entry as it
    /// ended: a job that ran and is done. Prepare waits for no cell, so the publish of the last
    /// one comes before the end of its op, which the count of fills marks.
    async fn run_job(
        &self,
        digest: TreeDigest,
        list: &Arc<TreeListL2<Vec<u8>>>,
        path: &str,
        published: u64,
    ) -> usize {
        self.trees.known(digest, path, list.clone());
        let session = self.trees.open(&digest).await.expect("the tree's session");
        let ensures = self.trees.prepare(&digest, &session);
        let done = |s: &Stats| s.cells_published >= published && s.fills_held == 0;
        self.engine.until(done).await;
        assert!(self.trees.release(path));
        drop(session);
        ensures
    }
}

/// The L2 list of a tree of one file in each of [`PACKS`] packs, and the tree's digest.
fn tree() -> (TreeDigest, Arc<TreeListL2<Vec<u8>>>) {
    let entries = (0..PACKS)
        .map(|i| {
            let bytes = bytes_of(i);
            ListEntry {
                path: format!("f{i:02}"),
                kind: ListKind::File {
                    mode: Mode::new(0o644).expect("a mode"),
                    size: bytes.len() as u64,
                    source: Some(BlobSource {
                        key: Arc::from(key_of(i).as_str()),
                        offset: 0,
                    }),
                    sha256: Some(TreeDigest::of(&bytes)),
                },
            }
        })
        .collect();
    let v2 = TreeList { entries }.encode_v2().expect("a list to encode");
    let sidecar = sidecar_from_v2(&v2, |key| {
        let i = (0..PACKS).find(|i| key_of(*i) == key)?;
        Some(PackInfo {
            cells: PackCells::of(&bytes_of(i)),
            ..PackInfo::default()
        })
    })
    .expect("a sidecar");
    let list = TreeListL2::open(sidecar).expect("an L2 list");
    (TreeDigest::of(&v2), Arc::new(list))
}

/// Every pack of `list`, by number.
fn packs(list: &TreeListL2<Vec<u8>>) -> Vec<PackId> {
    (0..list.pack_count())
        .map(|pack| PackId {
            key: list.pack_record(pack).expect("a record").key,
            root: list.pack_root(pack).expect("a root"),
        })
        .collect()
}

/// The keys located so far, after the first `skip`, sorted.
fn located_after(rig: &Rig, skip: usize) -> Vec<String> {
    let mut keys: Vec<String> = rig
        .upstream
        .locates()
        .into_iter()
        .skip(skip)
        .map(|key| key.0)
        .collect();
    keys.sort();
    keys
}

/// Asserts that a second Prepare of a tree a first job left whole in the cache asks the engine
/// for nothing and sends no `LOCATE`: the first Prepare located each of the 50 packs once, the
/// second none.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_prepare_of_a_tree_the_cache_holds_whole_locates_nothing() {
    let rig = Rig::new("served-prepare-whole");
    let (digest, list) = tree();
    let ids = packs(&list);
    assert_eq!(ids.len(), PACKS);
    let first = rig.run_job(digest, &list, "jobs/a", PACKS as u64).await;
    assert_eq!(first, PACKS);
    assert!(ids.iter().all(|id| rig.whole(id)));
    assert_eq!(rig.upstream.locates().len(), PACKS);

    let second = rig.run_job(digest, &list, "jobs/b", PACKS as u64).await;
    assert_eq!(second, 0, "ensures asked of a tree the cache holds whole");
    assert_eq!(rig.upstream.locates().len(), PACKS);
    assert_eq!(rig.engine.stats().locates, PACKS as u64);
    assert_eq!(rig.engine.stats().cells_published, PACKS as u64);
}

/// Asserts that a second Prepare of a tree of which 10 of the 50 packs were taken out of the
/// cache (removed whole, as the evictor removes an entry no job holds) ensures exactly those 10,
/// locates exactly those 10 once each, and leaves the tree whole again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_prepare_locates_only_the_packs_the_cache_let_go_of() {
    let rig = Rig::new("served-prepare-evicted");
    let (digest, list) = tree();
    let ids = packs(&list);
    assert_eq!(
        rig.run_job(digest, &list, "jobs/a", PACKS as u64).await,
        PACKS
    );
    assert_eq!(rig.upstream.locates().len(), PACKS);
    let evicted = &ids[..EVICTED];
    for id in evicted {
        assert!(rig.store.remove(id).expect("a removal"), "{id:?}");
    }
    assert!(evicted.iter().all(|id| !rig.whole(id)));

    let all = (PACKS + EVICTED) as u64;
    let second = rig.run_job(digest, &list, "jobs/b", all).await;
    assert_eq!(second, EVICTED);
    assert_eq!(rig.upstream.locates().len(), PACKS + EVICTED);
    let mut keys: Vec<String> = evicted.iter().map(|id| id.key.0.clone()).collect();
    keys.sort();
    assert_eq!(located_after(&rig, PACKS), keys);
    assert!(ids.iter().all(|id| rig.whole(id)));
}

/// Asserts that a session whose Prepare found every pack ready counts as prepared (no read of it
/// is counted as launched before ready), and that a second Prepare through it asks nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_whose_prepare_found_every_pack_ready_is_prepared() {
    let rig = Rig::new("served-prepare-ready-session");
    let (digest, list) = tree();
    assert_eq!(
        rig.run_job(digest, &list, "jobs/a", PACKS as u64).await,
        PACKS
    );
    rig.trees.known(digest, "jobs/b", list.clone());
    let session = rig.trees.open(&digest).await.expect("the tree's session");
    assert_eq!(rig.trees.prepare(&digest, &session), 0);
    session.parked();
    assert_eq!(rig.fetch.launch_before_ready_total.with(()).get(), 0);
    assert_eq!(rig.trees.prepare(&digest, &session), 0);
    assert_eq!(rig.upstream.locates().len(), PACKS);
    assert!(rig.trees.release("jobs/b"));
}
