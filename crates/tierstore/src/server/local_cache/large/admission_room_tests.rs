//! The admission of the read path asks the local cache beside it, on the same file system, for
//! room before it refuses a tree for `enospc` ([`stack::attach`]): the cache lets go of the objects
//! nothing uses, the least recently used first, as many as the file system lacks, and never one
//! that another name holds.

use std::io;
use std::path::Path;
use std::sync::{Arc, Weak};

use tierstore_evict::ReserveError;
use tierstore_metrics::labels::AdmissionReason;
use tierstore_testkit::dir::TestDir;

use super::super::testing::{Rig, pattern};
use super::stack::{self, Stack};
use super::stack_tests::{holding, parts};
use crate::server::local_cache::metrics::Evicted;
use crate::server::local_cache::{Disk, Inner, Space, SystemDisk, locked};

/// The bytes of each object of the local cache.
const OBJECT: usize = 50;

/// The objects of the local cache, the least recently used first.
const KEYS: [&str; 5] = ["cas/b/k0", "cas/b/k1", "cas/b/k2", "cas/b/k3", "cas/b/k4"];

/// The size of the file system the cache and the read path share.
const TOTAL: u64 = 1000;

/// What it has free once the objects are in the cache.
const FREE: u64 = 150;

/// The file system the local cache and the read path share, as the read path sees it: `FREE` bytes
/// free when the cache holds its objects, and each byte the cache lets go of free again, one for
/// one. (The local cache's own disk says `FREE` throughout: a pass for room reads the free space
/// once, before it lets go of anything.)
struct Shared {
    cache: Weak<Inner>,
    held: u64,
}

impl Disk for Shared {
    fn space(&self, _path: &Path) -> io::Result<Space> {
        let inner = self.cache.upgrade().expect("the cache");
        let now = locked(&inner.index).bytes();
        Ok(Space {
            total: TOTAL,
            free: FREE + self.held - now,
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

/// A local cache in a directory called `name` that holds the objects of [`KEYS`], used in that
/// order, on a file system of [`TOTAL`] bytes with [`FREE`] free and a floor of 10 percent; and a
/// read path beside it on the same file system with no entry, attached to it as on the same file
/// system when `shared`.
async fn beside(name: &str, shared: bool) -> (Rig, Stack, TestDir) {
    let rig = Rig::with(name, |config| {
        config.budget = TOTAL;
        config.high_water = 90;
        config.low_water = 50;
        config.critical = 100;
        config.free_floor = 10;
    });
    rig.disk.set_space(TOTAL, TOTAL);
    for key in KEYS {
        rig.put(key, &pattern(OBJECT)).await;
        assert_eq!(rig.get(key).await.unwrap().len(), OBJECT);
    }
    rig.disk.set_space(TOTAL, FREE);
    let held = rig.cache.held().0;
    assert_eq!(held, 250);
    let dir = TestDir::under(std::env::temp_dir(), &format!("{name}-stack"));
    let (root, legacy) = (dir.path().join("new"), dir.path().join("cache"));
    let mut stack_parts = parts(&root, 1 << 30, &legacy, &holding(&[]));
    stack_parts.disk = Arc::new(Shared {
        cache: Arc::downgrade(&rig.cache.inner),
        held,
    });
    let stack = stack::start(stack_parts).unwrap();
    stack.first_take().await;
    stack::attach(&rig.cache, &stack, shared);
    (rig, stack, dir)
}

/// The refusals of the read path's admission for `enospc`, as its families on `/metricz` say them
/// (none said is none).
fn enospc(stack: &Stack) -> u64 {
    let text = stack.large().metrics();
    let line = "tierstore_admission_refusals_total{reason=\"enospc\"} ";
    (text.lines())
        .find_map(|said| said.strip_prefix(line))
        .map_or(0, |count| count.parse().unwrap())
}

/// Asserts that a tree the file system is short of is admitted once the local cache beside the
/// read path has let go of as many of its oldest objects as the file system lacks: with 150 free
/// and 100 reserved, a tree of 150 lacks 100, which are the two objects used longest ago (`k0`,
/// `k1`); the others stay, the two are counted as evictions for the floor, and no refusal is
/// counted. Catches an admission that refuses every mount with `enospc` while the object cache
/// on the same file system holds bytes nothing uses.
#[tokio::test]
async fn the_admission_of_the_read_path_asks_the_local_cache_for_room() {
    let (rig, stack, _dir) = beside("tsadmit-room", true).await;
    let admission = stack.served().admission();
    let _running = admission.reserve(100).unwrap();
    assert!(rig.has_file(KEYS[0]), "the first fits: nothing let go of");

    let tree = admission.reserve(150).unwrap();
    assert_eq!(tree.bytes(), 150);
    assert_eq!(admission.held_bytes(), 250);
    for key in &KEYS[..2] {
        assert!(!rig.has_file(key), "{key} let go of");
    }
    for key in &KEYS[2..] {
        assert!(rig.has_file(key), "{key} kept");
    }
    assert_eq!(rig.cache.held(), (150, 3));
    assert_eq!(rig.cache.counters().evictions(Evicted::Floor), 2);
    assert_eq!(enospc(&stack), 0);
}

/// Asserts that an object another name holds (a link count over one: a tree uses it) is never let
/// go of for the room: with the oldest object linked, the next two go in its place; and that with
/// every object linked the tree is refused with `enospc`, counted once, and nothing is let go of.
#[tokio::test]
async fn the_room_never_lets_go_of_an_object_another_name_holds() {
    let (rig, stack, dir) = beside("tsadmit-room-linked", true).await;
    let link = |n: usize| {
        let to = dir.path().join(format!("tree-{n}"));
        std::fs::hard_link(rig.file(KEYS[n]), to).unwrap();
    };
    link(0);
    let admission = stack.served().admission();
    let _running = admission.reserve(100).unwrap();
    let _tree = admission.reserve(150).unwrap();
    assert!(rig.has_file(KEYS[0]), "linked: kept");
    assert!(!rig.has_file(KEYS[1]) && !rig.has_file(KEYS[2]));
    assert_eq!(rig.cache.held(), (150, 3));

    for n in 3..KEYS.len() {
        link(n);
    }
    let e = admission.reserve(100).unwrap_err();
    assert!(matches!(
        e,
        ReserveError::Enospc {
            estimate: 100,
            held: 250,
            available: 250
        }
    ));
    assert_eq!(rig.cache.held(), (150, 3), "nothing in use let go of");
    assert_eq!(enospc(&stack), 1);
    assert_eq!(admission.held_bytes(), 250);
}

/// Asserts that a read path whose `packs-v2/` is on another file system than the local cache asks
/// it for no room: the room of the cache frees nothing there, so the tree is refused and every
/// object stays.
#[tokio::test]
async fn a_read_path_on_another_file_system_asks_the_local_cache_for_no_room() {
    let (rig, stack, _dir) = beside("tsadmit-room-elsewhere", false).await;
    let admission = stack.served().admission();
    let e = admission.reserve(200).unwrap_err();
    assert_eq!(e.reason(), Some(AdmissionReason::Enospc));
    assert_eq!(rig.cache.held(), (250, 5));
    assert_eq!(enospc(&stack), 1);
}

/// Asserts that the room the read path asks of a local cache that is gone does nothing, and does
/// not keep the cache alive: the read path's trees are the cache's, so a room that held it would
/// keep both for the life of the process.
#[tokio::test]
async fn the_room_of_a_local_cache_that_is_gone_does_nothing() {
    let (rig, stack, _dir) = beside("tsadmit-room-gone", false).await;
    let other = rig.reopen();
    let inner = Arc::downgrade(&other.inner);
    stack::attach(&other, &stack, true);
    drop(other);
    assert!(
        inner.upgrade().is_none(),
        "the room does not hold the cache"
    );
    let e = stack.served().admission().reserve(200).unwrap_err();
    assert_eq!(e.reason(), Some(AdmissionReason::Enospc));
    assert_eq!(rig.cache.held(), (250, 5));
}
