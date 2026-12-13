//! What waits for what in attaching and detaching: no lock of the core is held across a request
//! to the node's cache, a manifest read or a write of the attachments file, and the settling of
//! the hold of a placed path keeps its order against the end of its tree. A request is held in
//! flight by the write role of the cache: the core of those tests calls a cache that is read-only
//! until the test gives it the role (every request but a touch and a report waits for it), and
//! what the cache holds is looked at after. A lock is looked at with a try, so that a test that
//! finds one held fails and does not wait.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::locks::PlaceLocks;
use super::placed::key_of;
use super::{AttachError, Core, Looked};
use crate::server::local_cache::testing::until as eventually;
use crate::server::local_cache::trees::Created;
use crate::server::local_cache::trees::testing::{Bench, fs_at};
use crate::server::local_cache::{LocalCache, Tick};
use crate::server::treefs::attach::Attachments;
use crate::server::treefs::ino;
use crate::server::treefs::live_testing::{Live, MOUNT};
use crate::server::treefs::locked;
use crate::server::treefs::testing::{Rig, TREE_IDLE, file, sample, until};
use crate::tree_manifest::TreeDigest;

const RUN: &str = "run-1";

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

/// A rig over the sample tree, attached by `RUN` (tree 1), with two more trees in the upstream.
struct Trees {
    rig: Rig,
    /// The core the test calls: the rig's.
    core: Arc<Core>,
    /// The digest of the sample tree.
    busy: String,
    /// The digests of the two other trees.
    other: String,
    fresh: String,
}

/// A rig over the sample tree, with two more trees in the upstream, and the digests of the three.
fn rig_of_three(name: &str) -> (Rig, [String; 3]) {
    let rig = Rig::new(name, sample());
    let (busy, other, fresh) = {
        let mut built = rig.upstream.built.lock().unwrap();
        let busy = built.root.clone();
        let other = built.add_tree(vec![("f", file(b"the other tree"))]);
        let fresh = built.add_tree(vec![("g", file(b"the fresh tree"))]);
        (busy, other, fresh)
    };
    (rig, [busy, other, fresh])
}

/// The three trees, assembled around `rig`: `busy` attached by `RUN`.
fn trees(name: &str) -> Trees {
    let (rig, [busy, other, fresh]) = rig_of_three(name);
    let core = Arc::clone(&rig.core);
    let _ = core.attach(&busy, RUN).unwrap();
    let set = |digest: &str| PlaceLocks::set_of(&TreeDigest::from_hex(digest).unwrap());
    assert_ne!(set(&busy), set(&other), "the trees are in one set of locks");
    Trees {
        rig,
        core,
        busy,
        other,
        fresh,
    }
}

/// Asserts that a detach takes the lock of the set of each tree it frees and of no other: a run
/// that attached nothing takes none, and a tree that another run still has takes none.
#[test]
fn a_detach_takes_the_set_lock_of_each_tree_it_frees_and_of_no_other() {
    let t = trees("tfs-life-locks");
    let core = &t.core;
    assert!(core.detach("nobody").is_none());
    assert_eq!(core.locks.settles_asked(), 0);
    let _ = core.attach(&t.busy, "run-2").unwrap();
    let _ = core.attach(&t.other, "run-2").unwrap();
    assert!(core.detach("run-2").is_some());
    assert_eq!(core.locks.settles_asked(), 1);
    assert!(core.detach(RUN).is_some());
    assert_eq!(core.locks.settles_asked(), 2);
}

/// Asserts, while the end of a tree is in flight (it waits for the lock of the tree's set, which
/// the test holds), what no other request waits for: the lifecycle lock is free, and a lookup that
/// attaches a new tree completes.
fn nothing_waits(t: &Trees) {
    let core = &t.core;
    assert!(
        core.lifecycle.try_lock().is_ok(),
        "the lifecycle lock is held across the end of a tree"
    );
    std::thread::scope(|scope| {
        let attach = scope.spawn(|| core.lookup(ino::TREES, &t.fresh));
        until(|| attach.is_finished());
        assert!(matches!(attach.join().unwrap(), Ok(Looked::Found(_))));
    });
}

/// Asserts that while the sweep of idle trees has the end of a tree in flight, the lifecycle lock
/// is free and a lookup that attaches a tree implicitly completes; and that the sweep then ends
/// the tree.
#[test]
fn an_idle_detach_holds_no_lock_but_its_trees_while_its_end_is_in_flight() {
    let t = trees("tfs-life-idle");
    let core = &t.core;
    assert!(core.lookup(ino::TREES, &t.other).is_ok());
    t.rig.clock.advance(TREE_IDLE);
    let other = TreeDigest::from_hex(&t.other).unwrap();
    std::thread::scope(|scope| {
        let lock = core.locks.settle(&other);
        let asked = core.locks.settles_asked();
        let sweep = scope.spawn(|| core.detach_idle());
        until(|| core.locks.settles_asked() == asked + 1);
        nothing_waits(&t);
        drop(lock);
        assert_eq!(sweep.join().unwrap(), 1);
    });
    assert!(!core.implicit().contains(&core.table.find(&other).unwrap()));
}

/// Asserts the same for the detach of a run: the end of its tree in flight holds up neither the
/// lifecycle lock nor a lookup that attaches a tree.
#[test]
fn a_detach_holds_no_lock_but_its_trees_while_its_end_is_in_flight() {
    let t = trees("tfs-life-detach");
    let core = &t.core;
    let _ = core.attach(&t.other, "run-2").unwrap();
    let other = TreeDigest::from_hex(&t.other).unwrap();
    std::thread::scope(|scope| {
        let lock = core.locks.settle(&other);
        let asked = core.locks.settles_asked();
        let detach = scope.spawn(|| core.detach("run-2"));
        until(|| core.locks.settles_asked() == asked + 1);
        nothing_waits(&t);
        drop(lock);
        assert_eq!(detach.join().unwrap().unwrap().failures.len(), 0);
    });
}

/// Asserts that a hold waits for the end of a detach decided before it, which runs with the
/// lifecycle lock released: the hold returns only after that end was let through, so no end of
/// this process follows the holds of a successor.
#[test]
fn a_hold_waits_for_the_end_of_a_detach_decided_before_it() {
    let t = trees("tfs-life-hold");
    let core = &t.core;
    let _ = core.attach(&t.other, "run-2").unwrap();
    let other = TreeDigest::from_hex(&t.other).unwrap();
    let let_through = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let lock = core.locks.settle(&other);
        let asked = core.locks.settles_asked();
        let detach = scope.spawn(|| core.detach("run-2"));
        until(|| core.locks.settles_asked() == asked + 1);
        let hold = scope.spawn(|| {
            core.hold(true);
            let_through.load(Ordering::SeqCst)
        });
        until(|| core.is_held());
        let_through.store(true, Ordering::SeqCst);
        drop(lock);
        assert!(
            hold.join().unwrap(),
            "the hold returned before the end was let through"
        );
        assert!(detach.join().unwrap().is_some());
    });
    core.hold(false);
}

/// Asserts that a hold that comes while the sweep of idle trees has the end of a tree in flight
/// returns once that end is let through, and the sweep ends too: the sweep's drop of idle trees,
/// which takes the lifecycle lock, does not wait for the hold that holds it while the hold waits
/// for the sweep's ends. Then, the hold let go, a lookup that attaches a tree is answered, as a
/// job's is after a hand-over that did not complete.
#[test]
fn a_hold_during_the_idle_sweeps_end_returns_and_the_sweep_ends() {
    let t = trees("tfs-life-hold-idle");
    let core = &t.core;
    assert!(core.lookup(ino::TREES, &t.other).is_ok());
    t.rig.clock.advance(TREE_IDLE);
    let other = TreeDigest::from_hex(&t.other).unwrap();
    std::thread::scope(|scope| {
        let lock = core.locks.settle(&other);
        let asked = core.locks.settles_asked();
        let sweep = scope.spawn(|| core.detach_idle());
        until(|| core.locks.settles_asked() == asked + 1);
        let hold = scope.spawn(|| core.hold(true));
        // The hold has the lifecycle lock, and waits for the sweep's end of the tree.
        until(|| core.is_held());
        drop(lock);
        until(|| hold.is_finished() && sweep.is_finished());
        hold.join().unwrap();
        assert_eq!(sweep.join().unwrap(), 1);
    });
    core.hold(false);
    assert!(matches!(
        core.lookup(ino::TREES, &t.fresh),
        Ok(Looked::Found(_))
    ));
}

/// Asserts that a tree attached again between the decision of a detach and its end is not ended:
/// it stays in memory, attached by the new run.
#[test]
fn a_tree_attached_again_before_its_end_is_not_ended() {
    let t = trees("tfs-life-again");
    let core = &t.core;
    let digest = TreeDigest::from_hex(&t.busy).unwrap();
    // The detach has decided and waits for the lock of the tree's set, which this holds.
    std::thread::scope(|scope| {
        let held = core.locks.settle(&digest);
        let asked = core.locks.settles_asked();
        let detach = scope.spawn(|| core.detach(RUN));
        until(|| core.locks.settles_asked() == asked + 1);
        assert!(core.attachments().is_empty());
        let _ = core.attach(&t.busy, "run-2").unwrap();
        drop(held);
        assert!(detach.join().unwrap().is_some());
    });
    assert_eq!(core.attachments(), [(digest, "run-2".to_owned())]);
    assert_eq!(core.trees_in_memory(), 1);
}

/// Asserts that an attach that is reading the tree's manifests holds no lock: the lifecycle lock is
/// free, so a hold of the table of tree numbers and the attachments file does not wait for it, and
/// the attach, which finishes after the hold, is refused as every attach after it is.
#[test]
fn an_attach_reading_manifests_holds_no_lifecycle_lock() {
    let rig = Rig::new("tfs-life-read", sample());
    let core = &rig.core;
    let fresh = {
        let mut built = rig.upstream.built.lock().unwrap();
        built.add_tree(vec![("g", file(b"the fresh tree"))])
    };
    rig.upstream.gate_manifests();
    std::thread::scope(|scope| {
        let _go = OnDrop(|| rig.upstream.permit_manifests(1_000));
        let attach = scope.spawn(|| core.attach(&fresh, RUN));
        rig.upstream.wait_for_manifest_fills(1);
        assert!(
            core.lifecycle.try_lock().is_ok(),
            "the lifecycle lock is held while the manifests are read"
        );
        core.hold(true);
        rig.upstream.permit_manifests(1_000);
        assert!(matches!(attach.join().unwrap(), Err(AttachError::Replaced)));
    });
    assert!(core.attachments().is_empty());
    core.hold(false);
    assert!(core.attach(&fresh, RUN).is_ok());
    assert_eq!(core.attachments().len(), 1);
}

/// Asserts that an attach refused while a successor takes over reads nothing: the upstream is not
/// asked for a manifest.
#[test]
fn an_attach_refused_while_held_reads_no_manifest() {
    let rig = Rig::new("tfs-life-held", sample());
    let root = rig.upstream.built.lock().unwrap().root.clone();
    rig.core.hold(true);
    assert!(matches!(
        rig.core.attach(&root, RUN),
        Err(AttachError::Replaced)
    ));
    assert!(rig.upstream.asked("fill").is_empty());
}

/// The names of the fs locations of the placement of the tests that look at placements: eight, so
/// that two are in different sets of locks whichever the placement's id is.
const PATHS: [&str; 8] = [
    "jobs", "jobs2", "jobs3", "jobs4", "jobs5", "jobs6", "jobs7", "jobs8",
];

/// A placement of the bench's tree at every one of [`PATHS`], and two of them whose trees are in
/// different sets of locks.
fn placed_paths(live: &Live) -> (Created, [&'static str; 2]) {
    let created = live.place(PATHS.iter().map(|path| fs_at(path)).collect());
    let id = created.placement.to_string();
    let set = |path: &str| PlaceLocks::set_of(&key_of(&id, path).unwrap());
    let first = PATHS[0];
    let second = PATHS
        .iter()
        .copied()
        .find(|path| set(path) != set(first))
        .expect("two paths in different sets of locks");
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

/// Asserts that the settling of the hold of a path waits for the end of its own tree, which holds
/// the lock of the tree's set: it is not made while that lock is held, and it makes the node's
/// hold again (which the test ended meanwhile) once the lock is let go.
#[tokio::test(flavor = "multi_thread")]
async fn the_hold_of_a_path_is_settled_under_the_lock_of_its_tree() {
    let live = Live::new("tfs-life-settle").await;
    let (created, [path, _]) = placed_paths(&live);
    let key = key_of(&created.placement.to_string(), path).unwrap();
    let (store, id) = (live.bench.store.clone(), created.placement.clone());
    live.on_core(move |core| {
        std::thread::scope(|scope| {
            let lock = core.locks.settle(&key);
            let lookup = scope.spawn(|| core.lookup(ino::ROOT, path));
            until(|| core.locks.settles_asked() == 2);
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
            let lock = core.locks.settle(&key);
            let lookup = scope.spawn(|| core.lookup(ino::ROOT, first));
            // The settling is in progress: it has taken its place in the hold's wait, and waits
            // for the lock.
            until(|| core.locks.settles_asked() == 2);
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
        let settles = core.locks.settles_asked();
        let _ = core.lookup(ino::ROOT, second);
        assert_eq!(core.locks.settles_asked(), settles);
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
            let lock = core.locks.unplace(&other);
            let lookup = scope.spawn(|| core.lookup(ino::ROOT, first));
            until(|| core.locks.placements_asked() == 1);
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

/// Asserts that the attachments file is written with the state lock free, at an attach, a detach
/// and a restore, and holds what the attachments were.
#[test]
fn the_attachments_file_is_written_with_the_state_lock_free() {
    let t = trees("tfs-life-file");
    let core = &t.core;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    *locked(&core.hooks.saving) = Some(Box::new(move |core: &Core| {
        locked(&log).push(core.state.try_lock().is_ok());
    }));
    let _ = core.attach(&t.other, "run-2").unwrap();
    assert!(core.detach("run-2").is_some());
    let fresh = TreeDigest::from_hex(&t.fresh).unwrap();
    core.restore(vec![(fresh, "run-3".to_owned())], 1);
    assert_eq!(*locked(&seen), [true, true, true]);
    let busy = TreeDigest::from_hex(&t.busy).unwrap();
    let saved = Attachments::saved(&t.rig.runtime).unwrap();
    assert_eq!(saved, [(busy, RUN.to_owned()), (fresh, "run-3".to_owned())]);
}

/// Asserts that an attach whose file cannot be written is rolled back, with the state lock free
/// again: a new attachment is gone, and an attachment that was there stays.
#[test]
fn an_attach_whose_file_cannot_be_written_is_rolled_back() {
    let t = trees("tfs-life-rollback");
    let core = &t.core;
    let busy = TreeDigest::from_hex(&t.busy).unwrap();
    std::fs::remove_dir_all(&t.rig.runtime).unwrap();
    let why = core.attach(&t.other, "run-2").unwrap_err();
    assert!(matches!(why, AttachError::File(_)), "{why}");
    assert_eq!(core.attachments(), [(busy, RUN.to_owned())]);
    let again = core.attach(&t.busy, RUN).unwrap_err();
    assert!(matches!(again, AttachError::File(_)), "{again}");
    assert_eq!(core.attachments(), [(busy, RUN.to_owned())]);
    assert!(core.state.try_lock().is_ok());
}

/// Asserts that a restore of a tree that is in memory already keeps that tree, and attaches it.
#[test]
fn a_restore_of_a_tree_in_memory_keeps_it() {
    let t = trees("tfs-life-restore");
    let core = &t.core;
    let before = core.tree(1).unwrap();
    let busy = TreeDigest::from_hex(&t.busy).unwrap();
    core.restore(vec![(busy, "run-4".to_owned())], 1);
    assert!(Arc::ptr_eq(&core.tree(1).unwrap(), &before));
    assert_eq!(core.attachments().len(), 2);
}
