//! A core of the file system over the node's real tree store, for the tests of the placements at
//! fs locations end to end: a cache with the pack `cas/pack/one` in its upstream, the tree store
//! over it (the bench of `local_cache/trees`), and a core that calls both in the process, as the
//! `fs` interface's core does.
//!
//! The core's requests block on the tasks of the cache that run on the test's runtime: run the
//! test on a runtime of more than one thread and call the core through [`Live::on_core`].

#[cfg(target_os = "linux")]
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

#[cfg(target_os = "linux")]
use bytes::Bytes;
#[cfg(target_os = "linux")]
use tierstore_list::TreeListL2;
use tierstore_testkit::dir::TestDir;

use crate::server::local_cache::LocalCache;
#[cfg(target_os = "linux")]
use crate::server::local_cache::served::testing::Served;
use crate::server::local_cache::trees::testing::Bench;
#[cfg(target_os = "linux")]
use crate::server::local_cache::trees::testing::{fs_at, image_request_of};
use crate::server::local_cache::trees::{Created, Location, TreeStore};
#[cfg(target_os = "linux")]
use crate::server::provider::testing::sidecar_of;
use crate::{Clock, Mono};
#[cfg(target_os = "linux")]
use crate::{TreeDigest, TreeList};

#[cfg(target_os = "linux")]
use super::config::FsSettings;
use super::core::{Core, Looked, Settings};
use super::in_process::InProcess;
use super::ino;
use super::table::TreeTable;
use super::testing::{OWNER, TREE_IDLE, TREE_LIST_RAM};

/// The mount id of the core of a [`Live`]: the run its holds of placements are made under.
pub(in crate::server) const MOUNT: &str = "mount-1";

/// How long the core of a [`Live`] waits for an answer: longer than any test.
const FETCH_TIMEOUT: Duration = Duration::from_secs(30);

/// A core over the real tree store, calling the cache and the tree store in the process.
pub(in crate::server) struct Live {
    /// The cache, its upstream with the pack, and the tree store.
    pub bench: Bench,
    pub core: Arc<Core>,
    /// The clock of the core, which only the test moves (the store's is `bench.rig.clock`).
    pub clock: Arc<Mono>,
    /// The cache the core calls: the bench's, or one of the test's.
    pub cache: LocalCache,
    /// How long the core waits for an answer.
    fetch_timeout: Duration,
    pub runtime: PathBuf,
    /// The directory a test mounts the core's file system at.
    #[cfg(target_os = "linux")]
    pub mountpoint: PathBuf,
    /// Last: the directories go after everything in them.
    _dir: TestDir,
}

impl Live {
    /// A bench called `name`, and a core that counts lookups and calls the bench's cache and
    /// tree store.
    pub(in crate::server) async fn new(name: &str) -> Self {
        Self::owned(name, OWNER).await
    }

    /// [`Live::new`], whose entries report `owner`: a test that mounts the core as the user of
    /// the tests gives that user, so that the kernel's checks of the modes pass for them.
    pub(in crate::server) async fn owned(name: &str, owner: (u32, u32)) -> Self {
        let bench = Bench::new(name).await;
        let cache = bench.rig.cache.clone();
        Self::made(bench, name, (cache, FETCH_TIMEOUT, owner)).await
    }

    /// A bench called `name`, and a core that calls the tree store of the bench and `cache_of` the
    /// bench (a cache of [`Rig::locked`](crate::server::local_cache::testing::Rig::locked), whose
    /// write role a test takes away), waiting `fetch_timeout` for the write role.
    pub(in crate::server) async fn in_process_with(
        name: &str,
        cache_of: impl FnOnce(&Bench) -> LocalCache,
        fetch_timeout: Duration,
    ) -> Self {
        let bench = Bench::new(name).await;
        let cache = cache_of(&bench);
        Self::made(bench, name, (cache, fetch_timeout, OWNER)).await
    }

    async fn made(
        bench: Bench,
        name: &str,
        (cache, fetch_timeout, owner): (LocalCache, Duration, (u32, u32)),
    ) -> Self {
        let dir = TestDir::under(std::env::temp_dir(), &format!("{name}-fs"));
        let runtime = dir.path().join("run");
        let mountpoint = dir.path().join("mnt");
        for path in [&runtime, &mountpoint] {
            std::fs::create_dir_all(path).unwrap();
        }
        let clock = Arc::new(Mono::new());
        let asks = Self::asks_of((&cache, &bench.store), fetch_timeout);
        let core = Arc::new(Core::new(
            Settings {
                owner,
                cache_path: bench.rig.config.path.clone(),
                mount_id: MOUNT.to_owned(),
                generation: 1,
                count_lookups: true,
                tree_idle: TREE_IDLE,
                tree_list_ram_bytes: TREE_LIST_RAM,
                clock: Arc::clone(&clock) as Arc<dyn Clock>,
            },
            asks,
            TreeTable::create(&runtime).unwrap(),
        ));
        Self {
            bench,
            core,
            clock,
            cache,
            fetch_timeout,
            runtime,
            #[cfg(target_os = "linux")]
            mountpoint,
            _dir: dir,
        }
    }

    /// Settings of the file system over the scratch directories of the core: the mount point, the
    /// runtime directory and the cache's.
    #[cfg(target_os = "linux")]
    pub(in crate::server) fn settings(&self) -> FsSettings {
        FsSettings {
            mountpoint: self.mountpoint.clone(),
            runtime_dir: self.runtime.clone(),
            control_socket: self.runtime.join("control.sock"),
            client_group: std::fs::metadata(&self.runtime).unwrap().gid(),
            owner: self.core.settings().owner,
            cache_path: self.bench.rig.config.path.clone(),
            fetch_timeout: FETCH_TIMEOUT,
            threads: 4,
            handoff_wait: Duration::from_secs(30),
            recover_wait: Duration::from_secs(30),
            tree_idle: TREE_IDLE,
            tree_list_ram_bytes: TREE_LIST_RAM,
            allow_other: false,
            nfs: super::nfs::config::NfsSettings::default(),
            put: None,
        }
    }

    /// Places `list` at the fs location `at` of the node's tree store, and has the read path of
    /// `served` know its tree at that location (the tree's session is opened by the caller); the
    /// tree's digest.
    #[cfg(target_os = "linux")]
    pub(in crate::server) fn place_served(
        &self,
        served: &Served,
        list: &TreeList,
        at: &str,
    ) -> TreeDigest {
        let request = image_request_of(list, vec![fs_at(at)]);
        let digest = request.digest;
        self.bench.store.create_image(request).expect("placed");
        let v2 = Bytes::from(list.encode_v2().expect("an encoding"));
        let l2 = TreeListL2::open(sidecar_of(&self.bench.pack, &v2)).expect("a list");
        served.trees.known(digest, at, Arc::new(l2));
        digest
    }

    /// What a core asks: the cache and the tree store in process, each request waiting
    /// `fetch_timeout`, with no pause between the core's tries.
    fn asks_of(
        (cache, trees): (&LocalCache, &TreeStore),
        fetch_timeout: Duration,
    ) -> Arc<InProcess> {
        Arc::new(InProcess::new(
            (cache.clone(), Some(trees.clone())),
            tokio::runtime::Handle::current(),
            fetch_timeout,
            Arc::new(|_| {}),
        ))
    }

    /// Creates the bench's small tree (see `Bench::entries`) at `at`, with no fill.
    pub(in crate::server) fn place(&self, at: Vec<Location>) -> Created {
        self.bench
            .store
            .create(self.bench.request(at))
            .expect("a placement")
    }

    /// Runs `work` on the core, on a thread of its own: the core's requests block on the tasks of
    /// the cache that this runtime runs.
    pub(in crate::server) async fn on_core<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Core) -> T + Send + 'static,
    ) -> T {
        let core = Arc::clone(&self.core);
        tokio::task::spawn_blocking(move || work(&core))
            .await
            .expect("the core's work ends")
    }

    /// The core of the process that takes the mount over from this one: the generation after it,
    /// over the same table of tree numbers, runtime directory and cache, with nothing in memory.
    pub(in crate::server) fn successor(&self) -> Arc<Core> {
        self.successor_over((&self.cache, &self.bench.store))
    }

    /// The same, reaching `cache` and `trees`: the core of a process that takes the mount over
    /// with a cache and a tree store of its own, opened before the hand-over over the same
    /// directory.
    pub(in crate::server) fn successor_over(
        &self,
        (cache, trees): (&LocalCache, &TreeStore),
    ) -> Arc<Core> {
        let mut settings = self.core.settings().clone();
        settings.generation += 1;
        Arc::new(Core::new(
            settings,
            Self::asks_of((cache, trees), self.fetch_timeout),
            TreeTable::open(&self.runtime).unwrap(),
        ))
    }
}

/// A core that calls `cache` and `trees` in the process, its table of
/// tree numbers in `runtime` and the cache's directory at `cache_path`: the core of a node's `fs`
/// interface over the node's own cache and tree store. Call it on a runtime of more than one
/// thread.
pub(in crate::server) fn core_over(
    (cache, trees): (&LocalCache, &TreeStore),
    cache_path: PathBuf,
    runtime: &Path,
) -> Arc<Core> {
    let clock: Arc<dyn Clock> = Arc::new(Mono::new());
    Arc::new(Core::new(
        Settings {
            owner: OWNER,
            cache_path,
            mount_id: MOUNT.to_owned(),
            generation: 1,
            count_lookups: true,
            tree_idle: TREE_IDLE,
            tree_list_ram_bytes: TREE_LIST_RAM,
            clock,
        },
        Live::asks_of((cache, trees), FETCH_TIMEOUT),
        TreeTable::create(runtime).unwrap(),
    ))
}

/// The inode at the path `names` from the root of the mount, looked up on `core`.
///
/// # Panics
/// When a name is not there.
pub(in crate::server) fn walk(core: &Core, names: &[&str]) -> u64 {
    let mut at = ino::ROOT;
    for name in names {
        at = match core.lookup(at, name).unwrap() {
            Looked::Found(entry) => entry.attr.ino,
            Looked::Absent(_) => panic!("{name} is not there"),
        };
    }
    at
}
