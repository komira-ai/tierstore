//! The put directory and the cache on one volume, as on a node: the stage is on the cache's file
//! system, the cache sits at its free-space floor, and a burst of puts writes more than the room
//! the floor leaves above `min_free_bytes`. The volume is a file system of a set size that holds
//! the files of the test's directory, so a staged write, a fill and an eviction each move its free
//! space as on the node.

use std::collections::BTreeSet;
use std::io;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rustix::io::Errno;

use super::error::PutError;
#[cfg(target_os = "linux")]
use super::space::PutSpace;
use super::store::StagedStore;
#[cfg(target_os = "linux")]
use super::testing::{DEADLINE, OWNER};
use super::testing::{START_MS, dir, settings, written};
#[cfg(target_os = "linux")]
use super::upload::Uploader;
use crate::Backend;
use crate::server::local_cache::testing::{Rig as NodeRig, pattern};
use crate::server::local_cache::{Disk, LocalCache, Space, SystemDisk};
#[cfg(target_os = "linux")]
use crate::server::treefs::in_process::InProcess;
#[cfg(target_os = "linux")]
use crate::server::treefs::locked;

/// The bytes of each object the cache holds, and of each put.
const OBJECT: usize = 10_000;

/// The objects the cache is filled with.
const OBJECTS: usize = 9;

/// A file system of `capacity` bytes that holds the files under `root`: what they take (each
/// file once, however many names it has) is used, the rest is free.
struct Volume {
    root: PathBuf,
    capacity: AtomicU64,
}

impl Volume {
    /// The bytes the files under `dir` take, counting each file in `seen` once.
    fn used_under(dir: &Path, seen: &mut BTreeSet<(u64, u64)>) -> u64 {
        let mut used = 0;
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let meta = entry.metadata().unwrap();
            if meta.is_dir() {
                used += Self::used_under(&entry.path(), seen);
            } else if seen.insert((meta.dev(), meta.ino())) {
                used += meta.len();
            }
        }
        used
    }

    /// The bytes the files under the root take now.
    fn used(&self) -> u64 {
        Self::used_under(&self.root, &mut BTreeSet::new())
    }

    /// The free bytes now.
    fn free(&self) -> u64 {
        self.space(&self.root).unwrap().free
    }
}

impl Disk for Volume {
    fn space(&self, _path: &Path) -> io::Result<Space> {
        let total = self.capacity.load(Ordering::SeqCst);
        let free = total.saturating_sub(self.used());
        Ok(Space { total, free })
    }

    fn link(&self, from: &Path, to: &Path) -> io::Result<()> {
        SystemDisk.link(from, to)
    }

    fn links(&self, path: &Path) -> io::Result<u64> {
        SystemDisk.links(path)
    }

    fn touch(&self, path: &Path, millis: u64) -> io::Result<()> {
        SystemDisk.touch(path, millis)
    }
}

/// A node: a cache with a floor of 10 percent free, on a volume it shares with the stage of a put
/// directory that refuses a create under `min_free_bytes`. The cache is filled with [`OBJECTS`]
/// objects of [`OBJECT`] bytes, and the volume is then sized so that its free space is at the
/// floor, where the loop's passes leave it: `min_free_bytes` is a little under it, as on a node
/// where it is 20 GiB under a floor of 21.
struct Node {
    node: NodeRig,
    volume: Arc<Volume>,
    store: StagedStore,
    /// The free bytes the floor keeps.
    floor: u64,
}

impl Node {
    async fn at_its_floor(name: &str) -> Self {
        let mut node = NodeRig::with(name, |config| config.free_floor = 10);
        let volume = Arc::new(Volume {
            root: node.dir.path().to_owned(),
            capacity: AtomicU64::new(u64::from(u32::MAX)),
        });
        let upstream: Arc<dyn Backend> = node.upstream.clone();
        let (config, clock) = (node.config.clone(), node.clock.clone());
        node.cache = LocalCache::open(config, upstream, volume.clone(), clock).unwrap();
        for n in 0..OBJECTS {
            let key = format!("cas/b/k{n}");
            node.put(&key, &pattern(OBJECT)).await;
            assert_eq!(node.get(&key).await.unwrap().len(), OBJECT);
        }
        assert_eq!(node.cache.held(), ((OBJECTS * OBJECT) as u64, OBJECTS));
        let used = volume.used();
        let capacity = used + used / 9 + 1;
        volume.capacity.store(capacity, Ordering::SeqCst);
        let floor = capacity / 10;
        assert!(volume.free() >= floor, "at the floor");
        assert_eq!(
            node.cache.evict().evicted,
            0,
            "the loop's pass has nothing to do"
        );
        let mut put = settings();
        put.min_free_bytes = Some(floor - 1_000);
        let stage = node.dir.path().join("stage");
        let clock = Arc::new(crate::TestClock::new());
        clock.set(START_MS);
        let room = (volume.clone() as Arc<dyn Disk>, node.cache.room());
        let limits = super::store_limits::manager(
            (super::bounds::MOST_STAGED as u64, "test"),
            (super::testing::COMMITTED, "test"),
            (super::testing::DIRS, "test"),
        );
        let opened = StagedStore::open(put, &stage, &node.config.path, clock, room, limits);
        Self {
            node,
            volume,
            store: opened.unwrap().0,
            floor,
        }
    }
}

/// The put directory of a [`Node`] at its floor, served as a node serves it ([`PutSpace`]), for
/// the tests of its requests (`put_fs_tests.rs`): its creates and writes reach the cache's room
/// as those of a mount do. Linux only, as those tests are: [`PutSpace::store`] is.
#[cfg(target_os = "linux")]
pub(in crate::server::treefs) struct NodeSpace {
    /// The put directory.
    pub space: Arc<PutSpace>,
    /// The free bytes under which a create asks for room.
    pub min: u64,
    node: NodeRig,
    volume: Arc<Volume>,
}

#[cfg(target_os = "linux")]
impl NodeSpace {
    /// A put directory on the volume of a [`Node::at_its_floor`].
    pub(in crate::server::treefs) async fn at_its_floor(name: &str) -> Self {
        let Node {
            node,
            volume,
            store,
            floor,
        } = Node::at_its_floor(name).await;
        let clock = Arc::new(crate::TestClock::new());
        clock.set(START_MS);
        let puts = Arc::new(InProcess::new(
            (node.cache.clone(), None),
            tokio::runtime::Handle::current(),
            DEADLINE,
            Arc::new(|_| {}),
        ));
        let uploader = Uploader::new(puts, DEADLINE, clock.clone(), Arc::new(|_| {}));
        let space = PutSpace::new(store, uploader, (OWNER, 1), DEADLINE, clock);
        Self {
            space,
            min: floor - 1_000,
            node,
            volume,
        }
    }

    /// The bytes and the count of the objects the cache holds.
    pub(in crate::server::treefs) fn held(&self) -> (u64, usize) {
        self.node.cache.held()
    }

    /// The free bytes of the volume now.
    pub(in crate::server::treefs) fn free(&self) -> u64 {
        self.volume.free()
    }

    /// Makes the next write of a staged file find the volume full (`ENOSPC`) once.
    pub(in crate::server::treefs) fn fill_for_the_next_write(&self) {
        locked(&self.space.store().failing_writes).push(Errno::NOSPC);
    }
}

/// Asserts that a burst of puts into a node whose cache sits at its floor is made room for: the
/// first put writes more than the room the floor leaves above `min_free_bytes`, so the second
/// finds less free than that, and its create asks the cache, which evicts its oldest objects
/// until it is free, and is made; both files are staged whole. After the puts, the cache's
/// next pass brings the volume back to its floor. Before the cache was asked, that create was
/// `ENOSPC` until a pass of the loop came (every 10 seconds on the node), which only brings the
/// volume back to the floor, so the next burst failed the same way.
#[tokio::test]
async fn a_burst_of_puts_past_the_room_of_a_cache_at_its_floor_is_made_room_for() {
    let node = Node::at_its_floor("put-room-burst").await;
    let out = dir("cas/b/1/n");
    let min = node.floor - 1_000;
    let first = written(&node.store, &out, "a.part", &pattern(OBJECT));
    node.store.release(first);
    assert!(
        node.volume.free() < min,
        "the first put took more than the room"
    );
    let second = written(&node.store, &out, "b.part", &pattern(OBJECT));
    node.store.release(second);
    let (held, objects) = node.node.cache.held();
    assert!(objects < OBJECTS, "the cache evicted to make the room");
    assert_eq!(held, (objects * OBJECT) as u64);
    for name in ["a.part", "b.part"] {
        assert_eq!(node.store.lookup(&out, name).unwrap().size, OBJECT as u64);
    }
    let _ = node.node.cache.evict();
    assert!(node.volume.free() >= node.floor, "back at the floor");
}

/// Asserts that only room the cache could free is waited for: when every object of the cache
/// has another name (a job's tree links it, so the eviction skips it), a create that finds less
/// than `min_free_bytes` free is refused with `ENOSPC` after the cache was asked, saying the free
/// space then, and the cache keeps every object.
#[tokio::test]
async fn a_put_the_cache_cannot_make_room_for_is_refused_with_enospc() {
    let node = Node::at_its_floor("put-room-pinned").await;
    let trees = node.node.dir.path().join("trees");
    std::fs::create_dir(&trees).unwrap();
    for n in 0..OBJECTS {
        let file = node.node.file(&format!("cas/b/k{n}"));
        std::fs::hard_link(file, trees.join(n.to_string())).unwrap();
    }
    let out = dir("cas/b/1/n");
    let first = written(&node.store, &out, "a.part", &pattern(OBJECT));
    node.store.release(first);
    let refused = node.store.create(&out, "b.part").unwrap_err();
    let free = node.volume.free();
    assert!(matches!(refused, PutError::NoSpace { free: said, .. } if said == free));
    assert_eq!(refused.errno(), Errno::NOSPC);
    assert_eq!(node.node.cache.held().1, OBJECTS);
}
