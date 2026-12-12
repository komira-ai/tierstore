//! The entries of `packs-v2/` that no process has open, removed for a fill refused for space
//! ([`Leftovers`]): a cache whose volume an earlier process's entries fill to its floor keeps a fill
//! by removing the oldest of them, and no more; a fill that nothing can make room for is refused
//! as before; and the sweep itself removes what the store counts before it counts the entries
//! left, for no more than is lacking. The volume of the first tests is a file system of a set size
//! that holds the files of the test's directory, so a removal moves its free space as on a node.

use std::collections::BTreeSet;
use std::io;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use tierstore_entry::inproc::InProcStore;
use tierstore_fetch_api::clock::ManualClock;
use tierstore_fetch_api::entry::{EntrySpec, EntryStore as _};
use tierstore_fetch_api::fake::FakeUpstream;
use tierstore_journal::{BootId, FileKind};
use tierstore_testkit::dir::TestDir;

use super::super::testing::{FakeDisk, Quirk, Rig, pattern};
use super::leftovers::{COUNT_EVERY_MS, Leftovers};
use super::stack::{self, StackParts};
use super::testing::{MIB, generation, pack_id};
use crate::Backend;
use crate::server::local_cache::{Disk, LocalCache, Room, Space, SystemDisk};

/// The boot of the stores of these tests.
const BOOT: BootId = BootId([7; 16]);

/// The bytes of the object a fill of these tests keeps.
const OBJECT: usize = 10_000;

/// The entries an earlier process left in the tests that fill a volume with them.
const LEFT: u64 = 8;

/// A file system of `capacity` bytes that holds the files under `root`: the blocks they take
/// (each file once, however many names it has) are used, the rest is free.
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
                used += meta.blocks() * 512;
            }
        }
        used
    }

    /// Sizes the volume so that its free space is at its floor of 10 percent, where the passes
    /// leave it: no fill has room past it.
    fn at_its_floor(&self) {
        let used = Self::used_under(&self.root, &mut BTreeSet::new());
        self.capacity.store(used + used / 9 + 1, Ordering::SeqCst);
    }
}

impl Disk for Volume {
    fn space(&self, _path: &Path) -> io::Result<Space> {
        let total = self.capacity.load(Ordering::SeqCst);
        let used = Self::used_under(&self.root, &mut BTreeSet::new());
        Ok(Space {
            total,
            free: total.saturating_sub(used),
        })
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

/// `count` entries of 1 MiB left in `root` by an earlier process that has stopped (no process has
/// them open), the `n`th last written `n + 1` seconds after the epoch: their data files, the
/// oldest first.
fn left(root: &Path, count: u64) -> Vec<PathBuf> {
    let store = InProcStore::new(root, Some(BOOT)).unwrap();
    let data: Vec<PathBuf> = (0..count)
        .map(|n| {
            let spec = EntrySpec {
                pack: pack_id(&format!("cas/left/{n}"), generation(1)),
                size: MIB,
            };
            drop(store.open(&spec).unwrap());
            store.entry(&spec.pack).unwrap().path(FileKind::Data)
        })
        .collect();
    drop(store);
    for (n, path) in (1..).zip(&data) {
        std::fs::write(path, vec![1_u8; usize::try_from(MIB).unwrap()]).unwrap();
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_modified(UNIX_EPOCH + Duration::from_secs(n))
            .unwrap();
    }
    data
}

/// The parts of a stack at `root` with a budget of 1 GiB (which the entries of these tests are
/// within), on the file system `disk` with a floor of 10 percent.
fn parts(root: &Path, legacy: &Path, disk: Arc<dyn Disk>) -> StackParts {
    StackParts {
        root: root.to_owned(),
        budget: 1 << 30,
        beside: None,
        legacy: legacy.to_owned(),
        upstream: Arc::new(FakeUpstream::new()),
        boot: Some(BOOT),
        clock: Arc::new(ManualClock::new()),
        // The tests run no pass of the loop: its first is an hour away.
        evict_every: Duration::from_secs(3600),
        tags: None,
        disk,
        free_floor: 10,
        read_buffers: super::READ_BUFFERS,
        limits: tierstore_limits::Manager::unlimited(),
        keep_until_named: false,
        before_count: None,
    }
}

/// A cache and its read path in one directory, on a [`Volume`] that the entries an earlier process
/// left ([`LEFT`] of them) fill to its floor, the read path attached to the cache as on a node.
struct Node {
    rig: Rig,
    /// Kept only to keep the read path running: the cache holds its room of the entries left
    /// weakly ([`stack::Stack::leftovers`]), which does nothing once the stack is dropped.
    _stack: stack::Stack,
    left: Vec<PathBuf>,
}

impl Node {
    async fn at_its_floor(name: &str) -> Self {
        let mut rig = Rig::with(name, |cache| cache.free_floor = 10);
        let root = rig.config.path.clone();
        let left = left(&root, LEFT);
        let volume = Arc::new(Volume {
            root: root.clone(),
            capacity: AtomicU64::new(u64::from(u32::MAX)),
        });
        let upstream: Arc<dyn Backend> = rig.upstream.clone();
        let (config, clock) = (rig.config.clone(), rig.clock.clone());
        rig.cache = LocalCache::open(config, upstream, volume.clone(), clock).unwrap();
        let legacy = rig.dir.path().join("legacy");
        let stack = stack::start(parts(&root, &legacy, volume.clone())).unwrap();
        stack.first_take().await;
        assert!(stack.is_evictor());
        assert!(
            left.iter().all(|data| data.exists()),
            "within its budget, the evictor removes none"
        );
        volume.at_its_floor();
        assert!(stack.pass().is_some());
        assert!(
            left.iter().all(|data| data.exists()),
            "at its floor, a pass removes none"
        );
        stack::attach(&rig.cache, &stack, true);
        Self {
            rig,
            _stack: stack,
            left,
        }
    }
}

/// Asserts that a fill on a node whose volume the entries an earlier process left fill to its
/// floor, within the read path's budget, is kept: it first has the oldest of those entries
/// removed, for no more than the room it lacks (one entry of 1 MiB for an object of 10 000 bytes),
/// and the others stay. Before, the fill was refused for the floor (the read is answered from the
/// upstream and nothing is kept), the pass of the cache had nothing of its own to evict, and the
/// read path's evictor, at its budget and its floor, removed nothing: every fill was refused
/// while the entries nobody had open took the room.
#[tokio::test]
async fn a_fill_refused_for_the_floor_first_removes_the_oldest_entries_an_earlier_process_left() {
    let node = Node::at_its_floor("leftovers-fill").await;
    let key = "cas/b/kept";
    node.rig.put(key, &pattern(OBJECT)).await;
    assert_eq!(node.rig.get(key).await.unwrap().len(), OBJECT);
    assert_eq!(
        node.rig.cache.held(),
        (OBJECT as u64, 1),
        "the fill is kept"
    );
    assert!(!node.left[0].exists(), "the oldest entry left is removed");
    for suffix in [".jnl", ".meta"] {
        let mut name = node.left[0].with_extension("").into_os_string();
        name.push(suffix);
        assert!(!PathBuf::from(name).exists(), "{suffix} of the oldest");
    }
    assert!(
        node.left[1..].iter().all(|data| data.exists()),
        "no more is removed than the fill lacks"
    );
}

/// Asserts that a fill that the entries no process has open cannot make room for is refused as
/// before: with every entry left open in another store (as the instance an update takes over from
/// holds those it uses), the fill finds the volume short, removes none of them, and is not kept.
#[tokio::test]
async fn a_fill_is_refused_when_every_entry_left_is_open_in_another_process() {
    let node = Node::at_its_floor("leftovers-held").await;
    let other = InProcStore::new(&node.rig.config.path, Some(BOOT)).unwrap();
    let held: Vec<_> = (0..LEFT)
        .map(|n| {
            let spec = EntrySpec {
                pack: pack_id(&format!("cas/left/{n}"), generation(1)),
                size: MIB,
            };
            other.open(&spec).unwrap()
        })
        .collect();
    let key = "cas/b/refused";
    node.rig.put(key, &pattern(OBJECT)).await;
    assert_eq!(node.rig.get(key).await.unwrap().len(), OBJECT);
    assert_eq!(node.rig.cache.held(), (0, 0), "the fill is not kept");
    assert!(node.left.iter().all(|data| data.exists()));
    drop(held);
}

/// Asserts that a fill refused for the floor asks the room of the entries no process has open
/// with the free bytes it needs (its own and the floor), and is still refused when they make
/// none; and that the room is attached once only.
#[tokio::test]
async fn a_fill_asks_the_leftovers_for_the_free_bytes_it_needs_and_is_refused_without_them() {
    let rig = Rig::with("leftovers-none", |cache| cache.free_floor = 10);
    rig.disk.set_space(100 * MIB, 10 * MIB);
    let asked = Arc::new(Mutex::new(Vec::new()));
    let room: Room = {
        let asked = asked.clone();
        Arc::new(move |free| asked.lock().unwrap().push(free))
    };
    assert!(rig.cache.share_leftovers(room.clone()));
    assert!(!rig.cache.share_leftovers(room), "attached once only");
    let key = "cas/b/short";
    rig.put(key, &pattern(OBJECT)).await;
    assert_eq!(rig.get(key).await.unwrap().len(), OBJECT);
    assert_eq!(rig.cache.held(), (0, 0));
    assert_eq!(*asked.lock().unwrap(), vec![10 * MIB + OBJECT as u64]);
}

/// Asserts that the room of the entries no process has open does nothing once its stack is gone
/// (the cache that holds it does not keep the stack's store), and removes them while it runs.
#[tokio::test]
async fn the_leftovers_of_a_read_path_are_removed_only_while_its_stack_runs() {
    let dir = TestDir::under(std::env::temp_dir(), "leftovers-gone");
    let root = dir.path().join("cache");
    let space = Arc::new(FakeDisk::new());
    space.set_space(100 * MIB, 10 * MIB);
    let stack = stack::start(parts(&root, &dir.path().join("legacy"), space.clone())).unwrap();
    stack.first_take().await;
    let room = stack.leftovers();
    let store = Arc::downgrade(stack.store());
    drop(stack);
    wait_until_gone(store).await;
    let data = left(&root, 1);
    room(11 * MIB);
    assert!(data[0].exists(), "kept once the stack is gone");
    let stack = stack::start(parts(&root, &dir.path().join("legacy"), space)).unwrap();
    stack.first_take().await;
    // The evictor counted it at its start, within its budget and its floor.
    assert!(data[0].exists());
    stack.leftovers()(11 * MIB);
    assert!(!data[0].exists(), "removed while the stack runs");
}

/// Waits until nothing holds `store`: its data files are unlocked.
async fn wait_until_gone(store: std::sync::Weak<InProcStore>) {
    super::super::testing::wait_until("the store is dropped", || store.upgrade().is_none()).await;
}

/// Asserts that the sweep removes what its store counts closed first and counts no entry left
/// while those cover the need: an entry this store let go of (1 MiB) covers 4096 bytes, so the
/// entry an earlier process left, older, is neither removed nor counted. Asked for more than
/// the store counts, it counts the entries left and removes them too. A count is not made again
/// within [`COUNT_EVERY_MS`]: an entry left after one is removed only once that time has passed.
#[test]
fn the_sweep_counts_the_entries_left_only_when_those_counted_do_not_cover_the_need() {
    let dir = TestDir::under(std::env::temp_dir(), "leftovers-counted");
    let earlier = left(dir.path(), 1);
    let store = Arc::new(InProcStore::new(dir.path(), Some(BOOT)).unwrap());
    let spec = EntrySpec {
        pack: pack_id("cas/closed", generation(1)),
        size: MIB,
    };
    drop(store.open(&spec).unwrap());
    let closed = store.entry(&spec.pack).unwrap().path(FileKind::Data);
    assert_eq!(store.let_go_unused().unwrap(), 1);
    std::fs::write(&closed, vec![1_u8; usize::try_from(MIB).unwrap()]).unwrap();
    let clock = ManualClock::new();
    let sweep = Leftovers::new(
        store.clone(),
        Arc::new(SystemDisk),
        dir.path().to_owned(),
        Arc::new(clock.clone()),
    );
    let removed = sweep.bytes(4096);
    assert_eq!(removed.entries, 1);
    assert!(!closed.exists(), "the entry the store counted");
    assert!(earlier[0].exists(), "the entry left is not removed");
    assert_eq!(store.closed_bytes(), 0, "nor counted");
    assert_eq!(sweep.bytes(0).entries, 0, "nothing lacked, nothing removed");
    let removed = sweep.bytes(MIB);
    assert_eq!(removed.entries, 1);
    assert!(!earlier[0].exists(), "counted, then removed");
    let later = left(dir.path(), 1);
    assert_eq!(sweep.bytes(MIB).entries, 0, "not counted again at once");
    assert_eq!(sweep.count().entries, 0);
    assert!(later[0].exists());
    clock.advance(COUNT_EVERY_MS);
    assert_eq!(sweep.bytes(MIB).entries, 1, "counted once the time passed");
    assert!(!later[0].exists());
}

/// Asserts that the room of the sweep removes what the file system lacks of the free bytes asked,
/// and nothing on a file system that has them or whose space cannot be read, nor while another
/// removal runs (a fill refused beside it does not wait for it).
#[test]
fn the_room_of_the_sweep_removes_only_what_the_file_system_lacks() {
    let dir = TestDir::under(std::env::temp_dir(), "leftovers-room");
    let data = left(dir.path(), 2);
    let store = Arc::new(InProcStore::new(dir.path(), Some(BOOT)).unwrap());
    let disk = Arc::new(FakeDisk::new());
    disk.set_space(100 * MIB, 10 * MIB);
    let clock = Arc::new(ManualClock::new());
    let sweep = Leftovers::new(store, disk.clone(), dir.path().to_owned(), clock);
    assert_eq!(sweep.room(10 * MIB).entries, 0, "the free bytes are there");
    disk.set(Quirk::SpaceFails);
    assert_eq!(sweep.room(20 * MIB).entries, 0, "the space cannot be read");
    disk.set(Quirk::None);
    disk.set_space(100 * MIB, 10 * MIB);
    let busy = sweep.busy();
    assert_eq!(sweep.room(10 * MIB + 1).entries, 0, "another removal runs");
    drop(busy);
    assert!(data[0].exists());
    let removed = sweep.room(10 * MIB + 1);
    assert_eq!(removed.entries, 1);
    assert!(!data[0].exists(), "the oldest");
    assert!(data[1].exists());
}

/// Asserts that a read path that is not the evictor (another process holds the lock, as the
/// instance an update took over from does until it stops) removes the entries no process has
/// open for the free space kept in each pass, oldest first and no more than the file system lacks,
/// and evicts nothing else; with the floor free it removes none.
#[tokio::test]
async fn a_pass_without_the_evictor_lock_removes_entries_no_process_has_open_for_the_floor() {
    let dir = TestDir::under(std::env::temp_dir(), "leftovers-not-evictor");
    let (root, legacy) = (dir.path().join("cache"), dir.path().join("legacy"));
    let roomy = Arc::new(FakeDisk::new());
    roomy.set_space(100 * MIB, 50 * MIB);
    let first = stack::start(parts(&root, &legacy, roomy)).unwrap();
    first.first_take().await;
    assert!(first.is_evictor());
    let space = Arc::new(FakeDisk::new());
    space.set_space(100 * MIB, 10 * MIB);
    let second = stack::start(parts(&root, &legacy, space.clone())).unwrap();
    second.first_take().await;
    assert!(!second.is_evictor());
    let data = left(&root, 3);
    assert!(second.pass().is_none());
    assert!(data.iter().all(|data| data.exists()), "the floor is free");
    space.set_space(100 * MIB, 9 * MIB);
    assert!(second.pass().is_none(), "still not the evictor");
    assert!(!data[0].exists(), "the oldest gives way");
    assert!(data[1].exists() && data[2].exists(), "no more than lacked");
    drop(first);
}
