//! The budget a mount's holds lack, given back by the local cache that shares `local_cache.budget`
//! with the read path (a file without `[cache]`; `reserve.rs`, `Evicting::lend` in
//! `large/pass.rs`, `LocalCache::give_back`; Linux, the FUSE front): a real local cache and a real
//! read path over one directory, attached as the daemon attaches them (`stack::attach`), and trees
//! mounted through the real admission.
//!
//! The one budget is 10 MiB. The local cache holds objects of 1 MiB, `cas/o/k0` to `cas/o/k<n>`,
//! read in that order; at 8 of them it is at 80 percent, under its high mark of 90, so its own
//! passes let go of nothing. A pass of the read path's evictor then sets the budget of its bytes to
//! what the local cache leaves, 2 MiB, whose held limit (0.8 of it) is 1.6 MiB. A tree of `k` packs
//! of 1 MiB holds `k` MiB.

#![expect(
    clippy::expect_used,
    reason = "test helpers: the module is cfg(all(test, linux)), which allow-expect-in-tests does not see"
)]

use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use tierstore_evict::ReserveError;
use tierstore_fetch_api::clock::ManualClock;
use tierstore_fetch_api::fake::FakeUpstream;
use tierstore_journal::BootId;
use tierstore_limits::{Manager, Refusal, Resource, Row, Why};

use super::reserve::Lend;
use super::reserve_tests::{Listed, tree};
use super::testing::Served;
use super::{ServeError, Session};
use crate::server::local_cache::large::READ_BUFFERS;
use crate::server::local_cache::large::stack::{self, Held, Stack, StackParts};
use crate::server::local_cache::metrics::Evicted;
use crate::server::local_cache::testing::{Rig, pattern, wait_until};

const MIB: u64 = 1 << 20;

/// The one budget the local cache and the read path share.
const FULL: u64 = 10 * MIB;

/// A local cache of [`FULL`] bytes, with its high mark at 90 percent and its low mark at 80 and no
/// free floor, on a file system of 1 TiB all free, holding `objects` objects of 1 MiB read in
/// order, then `cas/o/k0` read again: the least recently used is `cas/o/k1`.
async fn local_cache(name: &str, objects: usize) -> Rig {
    let rig = Rig::with(name, |config| {
        config.budget = FULL;
        config.high_water = 90;
        config.low_water = 80;
        config.free_floor = 0;
    });
    rig.disk.set_space(1 << 40, 1 << 40);
    for n in 0..objects {
        let key = key(n);
        rig.put(&key, &pattern(MIB as usize)).await;
        assert_eq!(rig.get(&key).await.expect("read").len(), MIB as usize);
    }
    let _ = rig.get(&key(0)).await.expect("read again");
    assert_eq!(rig.cache.held(), (objects as u64 * MIB, objects));
    rig
}

/// The key of the `n`th object.
fn key(n: usize) -> String {
    format!("cas/o/k{n}")
}

/// The parts of a read path over the directory of `rig`'s cache, sharing its budget of [`FULL`]
/// when `shares`, on its file system, its loop's first pass an hour away.
fn parts(rig: &Rig, shares: bool) -> StackParts {
    let beside = shares.then(|| -> Held {
        let cache = rig.cache.clone();
        Arc::new(move || cache.held().0)
    });
    StackParts {
        root: rig.config.path.clone(),
        budget: FULL,
        beside,
        legacy: rig.config.path.clone(),
        upstream: Arc::new(FakeUpstream::new()),
        boot: Some(BootId([9; 16])),
        clock: Arc::new(ManualClock::new()),
        evict_every: Duration::from_secs(3600),
        tags: None,
        disk: rig.disk.clone(),
        free_floor: 0,
        read_buffers: READ_BUFFERS,
        limits: Manager::unlimited(),
        keep_until_named: false,
        before_count: None,
    }
}

/// The read path of [`parts`] sharing the budget of `rig`'s cache, attached to it as the daemon
/// attaches it, once its evictor holds the lock and one pass has set the budget of its bytes to
/// what the local cache leaves.
async fn read_path(rig: &Rig) -> Stack {
    let stack = stack::start(parts(rig, true)).expect("a read path");
    stack.first_take().await;
    assert!(stack.is_evictor());
    stack::attach(&rig.cache, &stack, true);
    assert!(stack.pass().is_some());
    stack
}

/// The row of the cache's bytes on the manager of `stack`.
fn row(stack: &Stack) -> Row {
    stack.store().limits().row(Resource::CacheDisk)
}

/// A mount of `tree` through the read path of `stack`, its source recorded first.
async fn mount(stack: &Stack, tree: &Listed) -> Result<Arc<Session>, ServeError> {
    let trees = stack.served();
    trees.known(tree.digest, &tree.path, tree.list.clone());
    trees.open(&tree.digest).await
}

/// The refusal of a mount for want of the bytes of its holds.
fn refused_bytes(mounted: Result<Arc<Session>, ServeError>) -> Refusal {
    match mounted {
        Err(ServeError::Refused(ReserveError::Budget(refusal))) => refusal,
        Err(other) => panic!("the mount was not refused for the bytes of its holds: {other}"),
        Ok(_) => panic!("the tree was mounted"),
    }
}

/// The refusal, at once, of a mount of `needed` bytes of holds with nothing held, against the
/// budget of 2 MiB the local cache's 8 MiB leave.
fn refused_at_once(needed: u64) -> Refusal {
    Refusal {
        resource: Resource::CacheDisk,
        budget: 2 * MIB * 800 / 1000,
        held: 0,
        needed,
        in_use: 0,
        why: Why::Full,
    }
}

/// Which of the objects `cas/o/k0` to `cas/o/k<n-1>` the local cache of `rig` still has a file of.
fn kept(rig: &Rig, n: usize) -> Vec<bool> {
    (0..n).map(|i| rig.has_file(&key(i))).collect()
}

/// Asserts that with the local cache at 8 MiB of the 10, all of it unheld, a mount whose holds of
/// 4 MiB are more than the 1.6 MiB the read path's budget leaves is admitted at once: the local
/// cache gives back the 3 MiB the budget lacks (to 5 MiB, whose held limit is the 4 MiB), its least
/// recently used objects (`k1` to `k3`; `k0` was read again), counted evictions for the budget,
/// and the budget of the read path's bytes follows what it holds after. Catches a read path that
/// lives on what the local cache leaves of the budget (the mount refused, `full`), a local cache
/// that gives back by the order of its fills rather than of use, and one that gives back more
/// than the holds lack.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mount_past_what_the_local_cache_leaves_is_admitted_with_its_least_recently_used_given_back()
 {
    let rig = local_cache("served-lend", 8).await;
    let stack = read_path(&rig).await;
    assert_eq!(
        row(&stack).budget,
        2 * MIB,
        "the budget is what the local cache leaves"
    );
    let session = mount(&stack, &tree("t", 4, "s", None))
        .await
        .expect("admitted");
    assert_eq!(
        kept(&rig, 8),
        [true, false, false, false, true, true, true, true]
    );
    assert_eq!(rig.cache.held(), (5 * MIB, 5));
    assert_eq!(rig.cache.counters().evictions(Evicted::Budget), 3);
    let row = row(&stack);
    assert_eq!((row.budget, row.in_use), (5 * MIB, 4 * MIB));
    drop(session);
}

/// Asserts that with every object of the local cache held (another name for each of its files, as
/// a job's tree links them), a mount past what the budget leaves is refused at once, `full`, with
/// the numbers of the budget the local cache leaves, and the local cache keeps every object.
/// Catches an admission that waits out its deadline for room nothing can give, one that evicts a
/// held object, and a refusal that names another budget than the one it was judged by.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mount_past_what_the_local_cache_leaves_is_refused_at_once_when_it_holds_all_it_has() {
    let rig = local_cache("served-lend-held", 8).await;
    for n in 0..8 {
        let elsewhere = rig.dir.path().join(format!("a-job-tree-file-{n}"));
        std::fs::hard_link(rig.file(&key(n)), elsewhere).expect("a link");
    }
    let stack = read_path(&rig).await;
    let refusal = refused_bytes(mount(&stack, &tree("t", 4, "s", None)).await);
    assert_eq!(refusal, refused_at_once(4 * MIB));
    assert_eq!(kept(&rig, 8), [true; 8]);
    assert_eq!(rig.cache.held(), (8 * MIB, 8));
    assert_eq!(row(&stack).budget, 2 * MIB);
}

/// Asserts that a mount whose holds the whole budget could not take (9 MiB, a budget of 11.25 MiB)
/// is refused at once and the local cache gives back nothing, though it holds nothing it may not
/// let go of: what the budget lacks (9.25 MiB) is more than it holds. Catches a local cache
/// emptied for a mount that is refused anyway.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mount_no_giving_back_could_admit_leaves_the_local_cache_whole() {
    let rig = local_cache("served-lend-beyond", 8).await;
    let stack = read_path(&rig).await;
    let refusal = refused_bytes(mount(&stack, &tree("t", 9, "s", None)).await);
    assert_eq!(refusal, refused_at_once(9 * MIB));
    assert_eq!(kept(&rig, 8), [true; 8]);
}

/// Asserts that a mount that fits what the local cache leaves (2 MiB of it leave 8, whose held
/// limit is 6.4) is admitted and the local cache gives back nothing. Catches a local cache that
/// gives back for every mount.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mount_that_fits_takes_nothing_of_the_local_cache() {
    let rig = local_cache("served-lend-fits", 2).await;
    let stack = read_path(&rig).await;
    assert_eq!(row(&stack).budget, 8 * MIB);
    let session = mount(&stack, &tree("t", 4, "s", None))
        .await
        .expect("admitted");
    assert_eq!(kept(&rig, 2), [true, true]);
    assert_eq!(rig.cache.held(), (2 * MIB, 2));
    drop(session);
}

/// Asserts that a read path that is not the evictor (the other side of a hand-over, whose budget
/// no pass of its moves) takes nothing of the local cache for a mount: its budget stays the whole.
/// Catches a process that evicts the local cache's objects while the other holds the role of
/// letting go, and one that moves a budget its passes do not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_path_that_is_not_the_evictor_takes_nothing_of_the_local_cache() {
    let rig = local_cache("served-lend-other", 8).await;
    let first = stack::start(parts(&rig, false)).expect("the evictor");
    first.first_take().await;
    assert!(first.is_evictor());
    let second = stack::start(parts(&rig, true)).expect("the other side");
    second.first_take().await;
    assert!(!second.is_evictor());
    assert!(second.lend_from(rig.cache.give_back()));
    let session = mount(&second, &tree("t", 4, "s", None))
        .await
        .expect("admitted");
    assert_eq!(kept(&rig, 8), [true; 8]);
    assert_eq!(row(&second).budget, FULL);
    drop(session);
}

/// Asserts that the local cache is asked to give back only by a read path that shares its budget,
/// once: a read path with a budget of its own (`[cache]`) attaches nothing, one that shares it
/// attaches once; and once the read path is gone the trees' ask gives back nothing, though the
/// budget it last set (2 MiB) lacks room for the 4 MiB asked (it does not keep the read path
/// alive). Catches the objects of a local cache with a budget of its own evicted for a read path's
/// mounts, and an ask that keeps the evictor past its stack.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_a_read_path_that_shares_the_budget_asks_the_local_cache_and_not_once_gone() {
    let rig = local_cache("served-lend-once", 8).await;
    let own = stack::start(parts(&rig, false)).expect("a read path");
    own.first_take().await;
    assert!(!own.lend_from(rig.cache.give_back()));
    let store = Arc::downgrade(own.store());
    drop(own);
    wait_until("the store is dropped", || store.upgrade().is_none()).await;
    // The lend alone is attached: the rest of `stack::attach` has the cache hold the read path's
    // trees and large objects, which keep its store.
    let stack = stack::start(parts(&rig, true)).expect("a read path");
    stack.first_take().await;
    assert!(stack.pass().is_some());
    assert!(stack.lend_from(rig.cache.give_back()));
    assert!(!stack.lend_from(rig.cache.give_back()), "attached once");
    assert_eq!(row(&stack).budget, 2 * MIB);
    let lend = stack.served().lend.attached().expect("attached");
    let store = Arc::downgrade(stack.store());
    drop(stack);
    wait_until("the store is dropped", || store.upgrade().is_none()).await;
    lend(4 * MIB);
    assert_eq!(kept(&rig, 8), [true; 8]);
}

/// Asserts that a mount whose holds fit the budget as it is asks nothing of what lends it and
/// sends nothing to the blocking pool: the ask, and the hop that carries it, are for a mount that
/// lacks room alone (counted, the asks by the hook and the hops by the trees).
/// Catches every mount paying for an ask (a hop to the shared blocking pool, the search of the
/// least budget, a wait on the local cache's pass) when nothing lacks.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mount_that_fits_asks_nothing_of_what_lends_the_budget() {
    let served = Served::new("served-lend-fits-no-ask", 1 << 30, 1 << 40);
    let asked = Arc::new(Mutex::new(Vec::new()));
    let lend: Lend = {
        let asked = asked.clone();
        Arc::new(move |n| asked.lock().expect("the asks").push(n))
    };
    assert!(served.trees.lend_with(lend));
    let a = tree("a", 4, "s", None);
    served.trees.known(a.digest, &a.path, a.list.clone());
    let session = served.trees.open(&a.digest).await.expect("admitted");
    assert_eq!(*asked.lock().expect("the asks"), Vec::<u64>::new());
    assert_eq!(served.trees.lend.hops(), 0);
    drop(session);
}

/// Asserts that each mount that lacks room asks for the bytes of its holds and those of the mounts
/// asked for and not yet through their admission. The budget is 1 MiB, so no mount here fits as it
/// is; each ask stands for what lends the budget by raising it to 1 GiB. While the ask of the first
/// tree of a job (4 MiB) has not returned, the second tree of the job asks for 7 MiB, its 3 and the
/// first's 4; once both are admitted and the budget is 1 MiB again, a third mount asks for its own
/// 2 MiB alone. Catches the trees of one job each given room for one of them, and a mount counted
/// pending past its admission.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mount_asks_for_the_holds_of_the_mounts_not_yet_admitted_too() {
    let served = Served::new("served-lend-pending", MIB, 1 << 40);
    let manager = served.store.limits().clone();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let (release, first_waits) = mpsc::channel::<()>();
    let first_waits = Mutex::new(Some(first_waits));
    let lend: Lend = {
        let (asked, manager) = (asked.clone(), manager.clone());
        Arc::new(move |n| {
            asked.lock().expect("the asks").push(n);
            let first = first_waits.lock().expect("the first").take();
            if let Some(waits) = first {
                let _ = waits.recv();
            }
            manager.set_budget(Resource::CacheDisk, 1 << 30);
        })
    };
    assert!(served.trees.lend_with(lend.clone()));
    assert!(!served.trees.lend_with(lend), "attached once");
    let asks = || asked.lock().expect("the asks").clone();
    let mount_at = |tree: &Listed, path: &str| {
        let (trees, digest, path) = (served.trees.clone(), tree.digest, path.to_owned());
        trees.known(digest, &path, tree.list.clone());
        tokio::spawn(async move { trees.open_for(&digest, Some(&path)).await })
    };
    let (a, b, c) = (
        tree("a", 4, "s", None),
        tree("b", 3, "s", None),
        tree("c", 2, "s", None),
    );
    let first = mount_at(&a, "job/0");
    wait_until("the first tree asked", || asks().len() == 1).await;
    let second = mount_at(&b, "job/1");
    wait_until("the second tree asked", || asks().len() == 2).await;
    assert_eq!(asks(), [4 * MIB, 7 * MIB]);
    release.send(()).expect("the first ask waits");
    let first = first.await.expect("ran").expect("admitted");
    let second = second.await.expect("ran").expect("admitted");
    manager.set_budget(Resource::CacheDisk, MIB);
    let third = mount_at(&c, "other/0")
        .await
        .expect("ran")
        .expect("admitted");
    assert_eq!(asks(), [4 * MIB, 7 * MIB, 2 * MIB]);
    assert_eq!(served.trees.lend.hops(), 3);
    drop((first, second, third));
}
