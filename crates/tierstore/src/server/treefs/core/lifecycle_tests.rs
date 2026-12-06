//! What waits for what in attaching and detaching: no lock of the core is held across a request
//! to the node's cache or a read of a tree, and the settling of the hold of a placement keeps its
//! order against the end of the attachment of its tree. A request is held in flight by the write
//! role of the cache: the core of some of those tests calls a cache that is read-only until the
//! test gives it the role (every request but a report waits for it), and what the cache holds is
//! looked at after. A lock is looked at with a try, so that a test that finds one held fails and
//! does not wait.

use std::sync::Arc;
use std::time::Duration;

use super::placed::key_of;
use super::places::PlaceLocks;
use super::{Errno, Looked};
use crate::server::local_cache::testing::until as eventually;
use crate::server::local_cache::trees::Created;
use crate::server::local_cache::trees::testing::{Bench, fs_at};
use crate::server::local_cache::{LocalCache, Tick};
use crate::server::treefs::ino;
use crate::server::treefs::live_testing::{Live, MOUNT};
use crate::server::treefs::testing::{Rig, file, sample, until};

/// How long the core of a placed test waits for the write role: longer than the test.
const LONG: Duration = Duration::from_secs(30);

/// Runs `action` when dropped: lets the requests that a test holds go on even when the test
/// fails, so that no thread waits for ever.
struct OnDrop<F: FnMut()>(F);

impl<F: FnMut()> Drop for OnDrop<F> {
    fn drop(&mut self) {
        (self.0)();
    }
}

/// Asserts that a lookup that is reading a tree holds no lock: the lifecycle lock is free, so a
/// hold of the table of tree numbers does not wait for it, and the lookup, which finishes after
/// the hold, finds no number for the tree and is `EIO`, as every lookup of a tree that has none is
/// after it, and attaches nothing.
#[test]
fn a_lookup_reading_a_tree_holds_no_lifecycle_lock() {
    let rig = Rig::new("tfs-life-read", sample());
    let core = &rig.core;
    let fresh = {
        let mut built = rig.upstream.built.lock().unwrap();
        built.add_tree(vec![("g", file(b"the fresh tree"))])
    };
    rig.upstream.gate_manifests();
    std::thread::scope(|scope| {
        let _go = OnDrop(|| rig.upstream.permit_manifests(1_000));
        let lookup = scope.spawn(|| core.lookup_digest(&fresh));
        rig.upstream.wait_for_manifest_fills(1);
        assert!(
            core.lifecycle.try_lock().is_ok(),
            "the lifecycle lock is held while the tree is read"
        );
        core.hold(true);
        rig.upstream.permit_manifests(1_000);
        assert_eq!(lookup.join().unwrap(), Err(Errno::Io));
    });
    assert!(core.implicit().is_empty());
    core.hold(false);
    assert!(core.lookup_digest(&fresh).is_ok());
    assert_eq!(core.implicit(), [1]);
}

/// The names of the fs locations of the placement of the tests that look at placements: eight, so
/// that two are in different sets of trees whichever the placement's id is.
const PATHS: [&str; 8] = [
    "jobs", "jobs2", "jobs3", "jobs4", "jobs5", "jobs6", "jobs7", "jobs8",
];

/// A placement of the bench's tree at every one of [`PATHS`], and two of them whose trees are in
/// different sets of trees.
fn placed_paths(live: &Live) -> (Created, [&'static str; 2]) {
    let created = live.place(PATHS.iter().map(|path| fs_at(path)).collect());
    let id = created.placement.to_string();
    let set = |path: &str| PlaceLocks::set_of(&key_of(&id, path).unwrap());
    let first = PATHS[0];
    let second = PATHS
        .iter()
        .copied()
        .find(|path| set(path) != set(first))
        .expect("two paths in different sets of trees");
    (created, [first, second])
}

/// The runs of the mount that hold the placement `created`.
fn held(live: &Live, created: &Created) -> usize {
    live.bench
        .store
        .placement(&created.placement)
        .expect("a placement")
        .attachments
}

/// A cache that is read-only (another instance holds the lock of its directory) until it ticks.
fn read_only(bench: &Bench) -> LocalCache {
    let _holder = bench.rig.locked();
    bench.rig.locked()
}

/// Asserts that while the lookups of two placed paths wait for the node's answer to where their
/// paths are, the lifecycle lock is free and the round trips of the two are in flight together,
/// neither holding up the other; once the cache takes the write role both are answered, and the
/// node holds the placement for the mount.
#[tokio::test(flavor = "multi_thread")]
async fn the_hold_settled_for_one_placed_path_does_not_hold_up_another_path() {
    let live = Live::in_process_with("tfs-life-place", read_only, LONG).await;
    let (created, paths) = placed_paths(&live);
    let watching = live.cache.mode_watchers();
    let lookups = paths.map(|path| {
        let core = Arc::clone(&live.core);
        tokio::task::spawn_blocking(move || core.lookup(ino::ROOT, path))
    });
    eventually("both lookups wait for the write role", || {
        live.cache.mode_watchers() >= watching + 2
    })
    .await;
    assert!(
        live.core.lifecycle.try_lock().is_ok(),
        "the lifecycle lock is held across the round trips"
    );
    assert_eq!(held(&live, &created), 0);
    assert_eq!(live.cache.tick().unwrap(), Tick::Took);
    for lookup in lookups {
        assert!(matches!(lookup.await.unwrap(), Ok(Looked::Found(_))));
    }
    assert_eq!(held(&live, &created), 1);
}

/// Asserts that the settling of the hold of a path waits for the end of an attachment of its own
/// tree, which holds the lock of the tree's set: it is not made while that lock is held, and it makes the node's
/// hold again (which the test ended meanwhile) once the lock is let go.
#[tokio::test(flavor = "multi_thread")]
async fn the_hold_of_a_path_is_settled_under_the_lock_of_its_tree() {
    let live = Live::new("tfs-life-settle").await;
    let (created, [path, _]) = placed_paths(&live);
    let key = key_of(&created.placement.to_string(), path).unwrap();
    let (store, id) = (live.bench.store.clone(), created.placement.clone());
    live.on_core(move |core| {
        std::thread::scope(|scope| {
            let lock = core.places.settling(&key);
            let lookup = scope.spawn(|| core.lookup(ino::ROOT, path));
            until(|| core.places.settlings_asked() == 2);
            // Asked: the first `place` and the attach are done, and the settling waits.
            assert!(!lookup.is_finished());
            assert!(store.detach(&id, MOUNT));
            drop(lock);
            assert!(matches!(lookup.join().unwrap(), Ok(Looked::Found(_))));
        });
        assert_eq!(store.placement(&id).unwrap().attachments, 1);
    })
    .await;
}

/// Asserts that a hold waits for the settling of the hold of a placed path in progress (waiting
/// for the lock of its tree's set), and that a lookup after the hold settles nothing: the
/// successor does.
#[tokio::test(flavor = "multi_thread")]
async fn a_hold_waits_for_a_settling_in_progress_and_none_is_settled_after_it() {
    let live = Live::new("tfs-life-hold-place").await;
    let (created, [first, second]) = placed_paths(&live);
    let key = key_of(&created.placement.to_string(), first).unwrap();
    let (store, id) = (live.bench.store.clone(), created.placement.clone());
    live.on_core(move |core| {
        std::thread::scope(|scope| {
            let lock = core.places.settling(&key);
            let lookup = scope.spawn(|| core.lookup(ino::ROOT, first));
            // The settling is in progress: it has taken its place in the hold's wait, and waits
            // for the lock.
            until(|| core.places.settlings_asked() == 2);
            assert!(store.detach(&id, MOUNT));
            let hold = scope.spawn(|| core.hold(true));
            until(|| core.is_held());
            assert!(
                !hold.is_finished(),
                "the hold returned with a settling in flight"
            );
            drop(lock);
            hold.join().unwrap();
            assert!(matches!(lookup.join().unwrap(), Ok(Looked::Found(_))));
        });
        // The settling made the hold again before the hold returned.
        assert_eq!(store.placement(&id).unwrap().attachments, 1);
        // After the hold, a lookup settles nothing: it takes no lock of a tree's set, and the
        // node's hold is the one its own `place` made.
        assert!(store.detach(&id, MOUNT));
        let settles = core.places.settlings_asked();
        let _ = core.lookup(ino::ROOT, second);
        assert_eq!(core.places.settlings_asked(), settles);
        assert_eq!(store.placement(&id).unwrap().attachments, 1);
        core.hold(false);
    })
    .await;
}

/// Asserts that the `place` of a settling is made under the lock of its placement, which every
/// location of the placement shares: it waits while an `unplace` decided for another location
/// holds the lock.
#[tokio::test(flavor = "multi_thread")]
async fn the_hold_of_a_placement_is_placed_under_the_lock_of_the_placement() {
    let live = Live::new("tfs-life-placement").await;
    let (created, [first, second]) = placed_paths(&live);
    let other = key_of(&created.placement.to_string(), second).unwrap();
    let (store, id) = (live.bench.store.clone(), created.placement.clone());
    live.on_core(move |core| {
        std::thread::scope(|scope| {
            let lock = core.places.unplace(&other);
            let lookup = scope.spawn(|| core.lookup(ino::ROOT, first));
            until(|| core.places.placements_asked() == 1);
            // Asked: the first `place` and the attach are done, and the settling waits.
            assert!(!lookup.is_finished());
            assert!(store.detach(&id, MOUNT));
            drop(lock);
            assert!(matches!(lookup.join().unwrap(), Ok(Looked::Found(_))));
        });
        assert_eq!(store.placement(&id).unwrap().attachments, 1);
    })
    .await;
}

/// Asserts that a hold waits for the giving back of the hold of a placement by a detach decided
/// before it, which runs with the lifecycle lock released: the hold returns only after the node's
/// hold was ended, so no `unplace` of this process follows the holds of a successor. The detach
/// waits for the lock of the placement, which a `place` in flight holds.
#[tokio::test(flavor = "multi_thread")]
async fn a_hold_waits_for_the_unplace_of_a_detach_decided_before_it() {
    let live = Live::new("tfs-life-hold-detach").await;
    let (created, [first, _]) = placed_paths(&live);
    let key = key_of(&created.placement.to_string(), first).unwrap();
    let (store, id) = (live.bench.store.clone(), created.placement.clone());
    live.on_core(move |core| {
        let Ok(Looked::Found(root)) = core.lookup(ino::ROOT, first) else {
            panic!("the placement is looked up");
        };
        let number = ino::split(root.attr.ino).0;
        assert_eq!(store.placement(&id).unwrap().attachments, 1);
        std::thread::scope(|scope| {
            // A `place` of the placement in flight: the `unplace` of the detach waits for it.
            let place = core.places.placement(&key);
            let settled = core.places.settlings_asked();
            let detach = scope.spawn(|| core.detach_tree(number));
            until(|| core.places.settlings_asked() == settled + 1);
            let hold = scope.spawn(|| core.hold(true));
            until(|| core.is_held());
            assert!(
                !hold.is_finished(),
                "the hold returned before the node's hold was given back"
            );
            assert_eq!(store.placement(&id).unwrap().attachments, 1);
            drop(place);
            hold.join().unwrap();
            detach.join().unwrap();
        });
        // Given back before the hold returned.
        assert_eq!(store.placement(&id).unwrap().attachments, 0);
        core.hold(false);
    })
    .await;
}
