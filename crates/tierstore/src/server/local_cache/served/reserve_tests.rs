//! The admission of a tree's mount as a whole (`reserve.rs`, Linux, the FUSE front): one request
//! of the resource manager for every hold of the mount, admitted at once, after unused entries
//! are let go of, or after a wait in the manager's bounded queue; refused with its numbers when
//! it cannot fit, when the queue is full or at its deadline; and the pool of its entries' charge
//! that the mount server's opens of the tree draw on.
//!
//! Each tree here is of packs of 1 MiB (its manifest gives every pack but one of [`Pack`] zero
//! cells), so a mount needs [`PER_PACK`] descriptors a pack; the manager's other budgets bound
//! nothing unless a test sets one.

#![expect(
    clippy::expect_used,
    reason = "test helpers: the module is cfg(all(test, linux)), which allow-expect-in-tests does not see"
)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use tierstore_entry::inproc::{FDS_PER_ENTRY, open_charge};
use tierstore_fetch_api::entry::{Entry as _, EntryError, EntrySpec, EntryStore as _};
use tierstore_fetch_api::ids::PackId;
use tierstore_fetch_api::list::ListL2 as _;
use tierstore_limits::{Blocking as _, Manager, Owner, Refusal, Resource, Why};
use tierstore_list::TreeListL2;
use tokio::task::JoinHandle;

use super::reserve::{ADMIT_WAIT_MS, CLIENT_FDS_PER_PACK};
use super::testing::Served;
use super::{FIRST_HOLDER, ServeError, Session};
use crate::blocking::WorkLane;
use crate::server::local_cache::pack_testing::Pack;
use crate::server::local_cache::testing::until;
use crate::server::provider::testing::sidecar_of;
use crate::{BlobSource, ListEntry, ListKind, Mode, TreeDigest, TreeList};

/// The descriptors a mount needs for each pack of its tree: its entry's and the client's view's.
const PER_PACK: u64 = FDS_PER_ENTRY + CLIENT_FDS_PER_PACK;

const MIB: usize = 1 << 20;

/// A tree as a source holds it: its digest, its manifest and the path of the source.
pub(super) struct Listed {
    pub(super) digest: TreeDigest,
    pub(super) list: Arc<TreeListL2<Vec<u8>>>,
    pub(super) path: String,
}

impl Listed {
    /// The ids of the tree's packs.
    fn packs(&self) -> Vec<PackId> {
        (0..self.list.pack_count())
            .map(|n| PackId {
                key: self.list.pack_record(n).expect("a pack").key,
                root: self.list.pack_root(n).expect("a root"),
            })
            .collect()
    }
}

/// The tree of `packs` files of 10 bytes, each at the start of a pack of its own, `cas/<name>/<i>`,
/// with a directory `dir` that makes trees of the same packs differ, held by the source
/// `<name>-<dir>`. Its packs are 1 MiB each, but the pack of `big`, which is its bytes.
pub(super) fn tree(name: &str, packs: usize, dir: &str, big: Option<&Pack>) -> Listed {
    let mode = Mode::new(0o644).expect("a mode");
    let mut entries: Vec<ListEntry> = (0..packs)
        .map(|i| ListEntry {
            path: format!("f{i}"),
            kind: ListKind::File {
                mode,
                size: 10,
                source: Some(BlobSource {
                    key: Arc::from(format!("cas/{name}/{i}")),
                    offset: 0,
                }),
                sha256: Some(TreeDigest::of(&[0u8; 10])),
            },
        })
        .collect();
    entries.push(ListEntry {
        path: dir.to_owned(),
        kind: ListKind::Dir {
            mode: Mode::new(0o755).expect("a mode"),
        },
    });
    let v2 = TreeList { entries }.encode_v2().expect("a list to encode");
    let zeros = Pack::new("cas/none", &[1]);
    let list = TreeListL2::open(sidecar_of(big.unwrap_or(&zeros), &v2)).expect("a list");
    let digest = TreeDigest::of(&v2);
    Listed {
        digest,
        list: Arc::new(list),
        path: format!("{name}-{dir}"),
    }
}

/// A manager whose budget of descriptors is `descriptors`, its room made on the work lane, whose
/// queues hold `queue` requests at most.
fn manager(descriptors: u64, queue: usize) -> Manager {
    Manager::builder()
        .budget(Resource::Descriptors, descriptors, "test")
        .blocking(Arc::new(WorkLane))
        .queue_limit(queue)
        .build()
}

/// Trees served over a store and an admission charging `manager`.
fn served(name: &str, manager: &Manager) -> Served {
    Served::on(name, 1 << 30, 1 << 40, manager)
}

/// A mount of `tree`, the source of it recorded first, as a task of its own.
fn mount(served: &Served, tree: &Listed) -> JoinHandle<Result<Arc<Session>, ServeError>> {
    let trees = served.trees.clone();
    let digest = tree.digest;
    trees.known(digest, &tree.path, tree.list.clone());
    tokio::spawn(async move { trees.open(&digest).await })
}

/// `tree` mounted.
async fn mounted(served: &Served, tree: &Listed) -> Arc<Session> {
    mount(served, tree)
        .await
        .expect("the mount ran")
        .expect("the tree is mounted")
}

/// Why a mount failed.
pub(super) async fn failed(mounting: JoinHandle<Result<Arc<Session>, ServeError>>) -> ServeError {
    match mounting.await.expect("the mount ran") {
        Ok(_) => panic!("the tree was mounted"),
        Err(error) => error,
    }
}

/// What a mount was refused, by the manager for want of a resource other than the tree's bytes.
async fn refused(mounting: JoinHandle<Result<Arc<Session>, ServeError>>) -> Refusal {
    match failed(mounting).await {
        ServeError::Admit(refusal) => refusal,
        other => panic!("the mount was not refused by the manager: {other}"),
    }
}

/// A refusal's numbers, but what of the held is in use.
fn numbers(refusal: &Refusal) -> (Resource, u64, u64, u64, Why) {
    (
        refusal.resource,
        refusal.budget,
        refusal.held,
        refusal.needed,
        refusal.why,
    )
}

/// The descriptors `manager` holds.
fn descriptors(manager: &Manager) -> u64 {
    manager.held(Resource::Descriptors)
}

/// Whether no entry of any pack of `tree` is open.
pub(super) fn none_open(served: &Served, tree: &Listed) -> bool {
    tree.packs().iter().all(|p| served.store.entry(p).is_none())
}

/// The holders of each pack of `tree`.
fn holders(served: &Served, tree: &Listed) -> Vec<u32> {
    tree.packs()
        .iter()
        .map(|p| served.store.entry(p).map_or(0, |e| e.holders()))
        .collect()
}

/// Whether every entry of `tree` is open and unused as the store's let-go reads it: no holder,
/// and no reference to it but the store's map (and this look's). A holder count of 0 alone is
/// not that: the session's end drops its holder in the store at once, while the mount server
/// keeps its handles of the packs, each a reference to its entry, until its own end of the
/// holder, which runs on its connection's task after.
fn unused(served: &Served, tree: &Listed) -> bool {
    tree.packs().iter().all(|p| {
        served
            .store
            .entry(p)
            .is_some_and(|e| e.holders() == 0 && Arc::strong_count(&e) == 2)
    })
}

/// Ends the session of `tree`: its source released and the last handle of it dropped.
pub(super) fn end(served: &Served, tree: &Listed, session: Arc<Session>) {
    assert!(served.trees.release(&tree.path));
    drop(session);
}

/// Waits until `n` requests have joined a queue of descriptors of `manager`.
async fn waited(manager: &Manager, n: u64) {
    let joined = || manager.row(Resource::Descriptors).waits == n;
    until("the mounts joined the queue of descriptors", joined).await;
}

/// Asserts that of two mounts each needing 60% of the descriptors, the first is admitted and the
/// second waits in the manager's queue holding nothing and opening no entry of its tree: what is
/// held is the first mount's alone. Catches a mount that opens the packs that fit and is refused
/// part way, and one refused at once while the first holds the budget.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_mounts_each_needing_60_percent_the_second_waits_and_neither_opens_part() {
    let manager = manager(25, 1024);
    let served = served("served-reserve-60", &manager);
    let (a, b) = (tree("a", 3, "s", None), tree("b", 3, "s", None));
    let _first = mounted(&served, &a).await;
    let second = mount(&served, &b);
    waited(&manager, 1).await;
    assert_eq!(descriptors(&manager), 3 * PER_PACK);
    assert!(none_open(&served, &b), "the waiting mount opened a pack");
    assert!(!second.is_finished());
    assert_eq!(manager.row(Resource::Descriptors).refusals, 0);
    second.abort();
}

/// Asserts that a mount that asks more descriptors than the budget holds with nothing else held is
/// refused at once, `full`, with the resource, the budget, what is held and what the whole mount
/// needed (the entries' and the client's view's of both packs), counted; nothing of it is held
/// and no entry of its tree is open. Catches a mount that waits out its deadline for a budget no
/// release can make, and one refused with the numbers of one pack.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mount_that_cannot_ever_fit_is_refused_naming_descriptors_budget_held_needed() {
    let manager = manager(2 * PER_PACK - 1, 1024);
    let served = served("served-reserve-never", &manager);
    let a = tree("a", 2, "s", None);
    let refusal = refused(mount(&served, &a)).await;
    let full = Refusal {
        resource: Resource::Descriptors,
        budget: 2 * PER_PACK - 1,
        held: 0,
        in_use: 0,
        needed: 2 * PER_PACK,
        why: Why::Full,
    };
    assert_eq!(refusal, full);
    assert_eq!(
        ServeError::Admit(refusal).to_string(),
        format!(
            "the mount of the tree was not admitted: descriptors: budget {}, held 0 (0 in use), \
             needed {}: every item that holds it is in use",
            2 * PER_PACK - 1,
            2 * PER_PACK
        )
    );
    let row = manager.row(Resource::Descriptors);
    assert_eq!((row.refusals, row.waits, row.held), (1, 0, 0));
    assert_eq!(served.trees.reserved(), 0);
    assert!(none_open(&served, &a));
    assert!(served.trees.at(&a.path).is_none());
}

/// Asserts that a mount that would wait in a queue already holding as many requests as its limit
/// is refused at once with `queue full`, the waiting count and the limit, and the resource's
/// numbers; the request that waits keeps its place. Catches an unbounded queue of mounts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queue_full_refuses_the_next_mount_with_queue_full_numbers() {
    let manager = manager(4 * PER_PACK, 1);
    let served = served("served-reserve-queue", &manager);
    let (a, b, c) = (
        tree("a", 3, "s", None),
        tree("b", 2, "s", None),
        tree("c", 2, "s", None),
    );
    let _first = mounted(&served, &a).await;
    let second = mount(&served, &b);
    waited(&manager, 1).await;
    let refusal = refused(mount(&served, &c)).await;
    let full = Why::QueueFull {
        waiting: 1,
        limit: 1,
    };
    assert_eq!(
        numbers(&refusal),
        (
            Resource::Descriptors,
            4 * PER_PACK,
            3 * PER_PACK,
            2 * PER_PACK,
            full
        )
    );
    assert!(none_open(&served, &c));
    assert!(!second.is_finished(), "the waiting mount keeps its place");
    second.abort();
}

/// Asserts that a mount waiting for the descriptors the first session holds is admitted once that
/// session ends (its source released, the last handle dropped), and opens every pack of its tree,
/// each held once. Catches a waiter woken by nothing but its deadline.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wait_ends_when_the_first_session_drops() {
    let manager = manager(5 * PER_PACK, 1024);
    let served = served("served-reserve-ends", &manager);
    let (a, b) = (tree("a", 3, "s", None), tree("b", 3, "s", None));
    let first = mounted(&served, &a).await;
    let second = mount(&served, &b);
    waited(&manager, 1).await;
    end(&served, &a, first);
    let session = second.await.expect("the mount ran").expect("admitted");
    assert!(session.tree().is_some());
    assert_eq!(holders(&served, &b), vec![1, 1, 1]);
}

/// Asserts that a mount that fits only once the entries of a session that ended are let go of
/// (the client's view's descriptors it gave back are not enough) is admitted, with no sweep of the
/// manager: the holder's end turns the entries unused, which wakes the waiting mount to make room;
/// the ended tree's entries are let go of and what is held is the new mount's alone. The budget is
/// one tree's charge, so the mount fits only once every entry of the ended tree is let go of.
/// Catches a store that turns entries unused without telling the manager, so that the mount waits
/// for a sweep or its deadline.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mount_that_fits_only_after_another_ends_is_admitted_without_a_sweep() {
    let manager = manager(3 * PER_PACK, 1024);
    let served = served("served-reserve-no-sweep", &manager);
    let (a, b) = (tree("a", 3, "s", None), tree("b", 3, "s", None));
    let first = mounted(&served, &a).await;
    let second = mount(&served, &b);
    waited(&manager, 1).await;
    end(&served, &a, first);
    let _session = second.await.expect("the mount ran").expect("admitted");
    assert!(
        none_open(&served, &a),
        "the ended tree's entries were let go of"
    );
    assert_eq!(descriptors(&manager), 3 * PER_PACK);
    assert_eq!(holders(&served, &b), vec![1, 1, 1]);
}

/// Asserts that the mount of a tree whose entries' budget is held by entries no holder uses any
/// more (a session that ended, the mount server's end of its holder included) is admitted at
/// once, the unused entries let go of to make room: it never joins the queue. Catches a mount
/// that waits, or is refused, while unused entries hold the room it needs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mount_finding_the_budget_held_by_unused_entries_lets_them_go_and_is_admitted_at_once() {
    let manager = manager(3 * PER_PACK, 1024);
    let served = served("served-reserve-unused", &manager);
    let (a, b) = (tree("a", 3, "s", None), tree("b", 3, "s", None));
    let first = mounted(&served, &a).await;
    end(&served, &a, first);
    served.trees.holders_ended().await;
    let ended = || unused(&served, &a);
    until("the ended session's entries were unused", ended).await;
    assert_eq!(descriptors(&manager), 3 * FDS_PER_ENTRY);
    let _session = mounted(&served, &b).await;
    assert_eq!(manager.row(Resource::Descriptors).waits, 0);
    assert!(none_open(&served, &a));
    assert_eq!(descriptors(&manager), 3 * PER_PACK);
}

/// Asserts that a mount that waits until its deadline on the trees' timer is refused `waited out`
/// with the resource's numbers, counted, and opens nothing, while the session that held the room
/// stays. Catches a wait with no bound, and a refusal past the deadline answered as an error with
/// no numbers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn timeout_refuses_waited_out() {
    let manager = manager(5 * PER_PACK, 1024);
    let served = served("served-reserve-timeout", &manager);
    let (a, b) = (tree("a", 3, "s", None), tree("b", 3, "s", None));
    let _first = mounted(&served, &a).await;
    let second = mount(&served, &b);
    waited(&manager, 1).await;
    served.waits.clock().advance(ADMIT_WAIT_MS - 1);
    assert!(!second.is_finished());
    served.waits.clock().advance(1);
    let refusal = refused(second).await;
    assert_eq!(
        numbers(&refusal),
        (
            Resource::Descriptors,
            5 * PER_PACK,
            3 * PER_PACK,
            3 * PER_PACK,
            Why::WaitedOut
        )
    );
    assert_eq!(manager.row(Resource::Descriptors).refusals, 1);
    assert!(none_open(&served, &b));
    assert!(served.trees.at(&a.path).is_some());
}

/// Asserts that two trees of the same packs, each mounted, charge each pack's entry once: what is
/// held is the entries once and each session's view of the packs, though each mount was admitted
/// for the entries too; every entry has the two holders. Catches a pool kept whole by a mount
/// whose packs were open already.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_trees_sharing_all_packs_charge_the_entries_once() {
    let manager = manager(6 * PER_PACK, 1024);
    let served = served("served-reserve-shared", &manager);
    let (a, again) = (tree("a", 3, "one", None), tree("a", 3, "two", None));
    assert_ne!(a.digest, again.digest);
    let _first = mounted(&served, &a).await;
    let _second = mounted(&served, &again).await;
    assert_eq!(
        descriptors(&manager),
        3 * FDS_PER_ENTRY + 2 * 3 * CLIENT_FDS_PER_PACK
    );
    assert_eq!(holders(&served, &a), vec![2, 2, 2]);
    assert_eq!(served.store.opens_beyond_pool(), 0);
}

/// Asserts that a mount whose tree fails to open (one pack is open at another size) leaves no
/// pool and gives back all it was admitted for: the holds of its tree are refused whole, so no
/// other pack of it is opened, and what stays held is the entry at the other size alone. Catches
/// a pool, a bytes reservation, or the entries of the other packs, left charged by a mount that
/// failed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pool_surplus_is_released_after_tree_open() {
    let manager = manager(100, 1024);
    let served = served("served-reserve-surplus", &manager);
    let a = tree("a", 3, "s", None);
    let first = a.packs()[0].clone();
    let other = EntrySpec {
        pack: first,
        size: 7,
    };
    let _in_use = served.store.open(&other).expect("the pack at another size");
    let error = failed(mount(&served, &a)).await;
    assert!(matches!(error, ServeError::Open(_)), "{error}");
    assert_eq!(manager.pooled(Owner(FIRST_HOLDER)), None);
    assert_eq!(descriptors(&manager), FDS_PER_ENTRY);
    assert_eq!(served.trees.reserved(), 0);
}

/// Asserts that once a tree is mounted, what is held is its entries and the client's view of its
/// packs, and nothing more: the pool is gone, no open went beyond it, and the tree's bytes are
/// reserved. Catches a pool left to the session's end, which holds the budget's room for nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_dups_remain_held_by_the_session() {
    let manager = manager(100, 1024);
    let served = served("served-reserve-dups", &manager);
    let a = tree("a", 3, "s", None);
    let _session = mounted(&served, &a).await;
    assert_eq!(manager.pooled(Owner(FIRST_HOLDER)), None);
    assert_eq!(descriptors(&manager), 3 * PER_PACK);
    assert_eq!(served.store.opens_beyond_pool(), 0);
    assert_eq!(served.trees.reserved(), 3 * MIB as u64);
}

/// Asserts that the charge a mount is admitted for covers what the opens of its packs draw: on a
/// budget of descriptors that holds exactly the estimate of a tree of packs of two sizes, the
/// mount is admitted and opens every pack within its pool, the memory of the larger pack's cells
/// included. Catches an estimate short of an open's charge.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn estimate_is_an_upper_bound_of_what_open_pack_draws() {
    let big = Pack::new("cas/a/0", &[16 * MIB, MIB, 1000]);
    let a = tree("a", 3, "s", Some(&big));
    let sizes = [big.bytes().len() as u64, MIB as u64, MIB as u64];
    let memory = |size: u64| open_charge(size).get(Resource::Memory);
    assert!(memory(sizes[0]) > memory(sizes[1]));
    let manager = manager(3 * PER_PACK, 1024);
    let served = served("served-reserve-estimate", &manager);
    let _session = mounted(&served, &a).await;
    assert_eq!(served.store.opens_beyond_pool(), 0);
    assert_eq!(holders(&served, &a), vec![1, 1, 1]);
    assert_eq!(descriptors(&manager), 3 * PER_PACK);
}

/// Asserts that a session's end releases what its mount holds: the tree's bytes and the client's
/// view's descriptors at once, and its entries' holds once the client hung up (the entries stay
/// charged, unused, until they are let go of). Catches a reservation kept past its session.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reservation_released_when_the_session_drops() {
    let manager = manager(100, 1024);
    let served = served("served-reserve-released", &manager);
    let a = tree("a", 3, "s", None);
    let session = mounted(&served, &a).await;
    end(&served, &a, session);
    assert_eq!(served.trees.reserved(), 0);
    served.trees.holders_ended().await;
    let unused = || holders(&served, &a) == vec![0, 0, 0];
    until("the ended session's holds were dropped", unused).await;
    assert_eq!(descriptors(&manager), 3 * FDS_PER_ENTRY);
}

/// Asserts that while a mount waits for room, the mounts of other trees go on: a mount of the tree
/// whose session is open is answered with it at once, the mount of a third tree reaches the
/// manager's queue (behind the waiting one, in its order), and a second mount of the waiting tree
/// joins no queue but waits for that tree's opening; once the first session ends, all three are
/// admitted, the two of one tree with one session. Catches a wait under a lock of every tree.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waiting_mount_does_not_block_a_different_tree() {
    let manager = manager(5 * PER_PACK, 1024);
    let served = served("served-reserve-others", &manager);
    let (a, b, c) = (
        tree("a", 3, "s", None),
        tree("b", 3, "s", None),
        tree("c", 1, "s", None),
    );
    let first = mounted(&served, &a).await;
    let second = mount(&served, &b);
    waited(&manager, 1).await;
    let again = mounted(&served, &a).await;
    assert!(Arc::ptr_eq(&first, &again));
    drop(again);
    let third = mount(&served, &c);
    waited(&manager, 2).await;
    let b_again = Listed {
        path: "b-again".to_owned(),
        ..tree("b", 3, "s", None)
    };
    let fourth = mount(&served, &b_again);
    let sleeping = || served.waits.clock().sleepers() == 3;
    until("the second mount of b waits for its opening", sleeping).await;
    assert_eq!(manager.row(Resource::Descriptors).waits, 2);
    end(&served, &a, first);
    let b_session = second.await.expect("the mount ran").expect("b admitted");
    let c_session = third.await.expect("the mount ran").expect("c admitted");
    let b_reused = fourth.await.expect("the mount ran").expect("b again");
    assert!(Arc::ptr_eq(&b_session, &b_reused));
    assert!(c_session.tree().is_some());
}

/// Asserts that a second mount of a tree whose first mount waits for room waits on the tree's
/// opening, not in the manager's queue, and once the first is admitted is answered with its
/// session. Catches two sessions of one tree, and a second mount that charges the tree again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn same_tree_second_mount_waits_on_the_opening_mutex_then_reuses_the_session() {
    let manager = manager(5 * PER_PACK, 1024);
    let served = served("served-reserve-same", &manager);
    let (a, b) = (tree("a", 3, "s", None), tree("b", 3, "s", None));
    let first = mounted(&served, &a).await;
    let second = mount(&served, &b);
    waited(&manager, 1).await;
    let b_again = Listed {
        path: "b-again".to_owned(),
        ..tree("b", 3, "s", None)
    };
    let third = mount(&served, &b_again);
    let sleeping = || served.waits.clock().sleepers() == 2;
    until("the second mount of b waits for its opening", sleeping).await;
    assert_eq!(manager.row(Resource::Descriptors).waits, 1);
    end(&served, &a, first);
    let session = second.await.expect("the mount ran").expect("admitted");
    let reused = third
        .await
        .expect("the mount ran")
        .expect("the same session");
    assert!(Arc::ptr_eq(&session, &reused));
    assert_eq!(holders(&served, &b), vec![1, 1, 1]);
}

/// Pauses each mount `served` admits, before its opens, until the test sends on the sender: the
/// flag is set once a mount is paused.
fn paused(served: &Served) -> (Arc<AtomicBool>, mpsc::Sender<()>) {
    let (asked, (go, wait)) = (Arc::new(AtomicBool::new(false)), mpsc::channel::<()>());
    let (flag, wait) = (asked.clone(), Mutex::new(wait));
    served.trees.jobs.pause_admitted(Arc::new(move || {
        flag.store(true, Ordering::SeqCst);
        let _ = crate::blocking::busy::parked(|| wait.lock().expect("the answer").recv());
    }));
    (asked, go)
}

/// Asserts that a second mount of a tree waits for the tree's opening until its own deadline at
/// most: with the first mount held once admitted, before its opens, the second is refused at its
/// deadline, naming the opening it waited for; the first, let go on, opens the tree. Catches an
/// unbounded wait for the opening.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_mount_of_a_tree_waits_for_its_opening_until_its_deadline_at_most() {
    let manager = manager(100, 1024);
    let served = served("served-reserve-opening", &manager);
    let (asked, go) = paused(&served);
    let a = tree("a", 2, "s", None);
    let first = mount(&served, &a);
    until("the mount was admitted", || asked.load(Ordering::SeqCst)).await;
    let again = Listed {
        path: "a-again".to_owned(),
        ..tree("a", 2, "s", None)
    };
    let second = mount(&served, &again);
    let sleeping = || served.waits.clock().sleepers() == 1;
    until("the second mount waits for the opening", sleeping).await;
    served.waits.clock().advance(ADMIT_WAIT_MS);
    match failed(second).await {
        ServeError::Open(why) => assert_eq!(
            why,
            "another mount of the tree was opening it until this one's deadline"
        ),
        other => panic!("the second mount was not refused at its deadline: {other}"),
    }
    go.send(()).expect("the mount let go on");
    let session = first.await.expect("the mount ran").expect("admitted");
    assert!(session.tree().is_some());
}

/// Asserts that an admitted mount opens every pack of its tree though plain opens filled the rest
/// of the budget meanwhile (refused once it is full): the mount's opens draw on its pool and none
/// is refused or reserves beyond it. Catches the opens of an admitted mount refused at a full
/// budget, answered as a pack the server does not know.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_open_pack_is_refused_unknown_pack_for_a_full_budget() {
    let manager = manager(3 * PER_PACK + 3 * FDS_PER_ENTRY + 1, 1024);
    let served = served("served-reserve-full", &manager);
    let (asked, go) = paused(&served);
    let a = tree("a", 3, "s", None);
    let mounting = mount(&served, &a);
    until("the mount was admitted", || asked.load(Ordering::SeqCst)).await;
    let spec = |i: u8| EntrySpec {
        pack: PackId {
            key: tierstore_fetch_api::ids::PackKey(format!("cas/other/{i}")),
            root: tierstore_fetch_api::ids::PackRoot::Digest([i; 32]),
        },
        size: 1,
    };
    let others: Vec<_> = (0..3)
        .map(|i| served.store.open(&spec(i)).expect("room beside the mount"))
        .collect();
    assert!(matches!(
        served.store.open(&spec(3)),
        Err(EntryError::Budget { .. })
    ));
    go.send(()).expect("the mount let go on");
    let _session = mounting.await.expect("the mount ran").expect("admitted");
    assert_eq!(holders(&served, &a), vec![1, 1, 1]);
    let refused = served.store.open_counts().refused;
    assert_eq!((refused, served.store.opens_beyond_pool()), (1, 0));
    drop(others);
}

/// Asserts that the work lane runs the manager's room-making off the runtime's threads, to its
/// end though the request that asked for it gave up: the job blocks until the test answers it,
/// which it does only after it dropped the request's future. Catches room-making on the thread
/// that polls the mount, and a cancelled let-go.
#[tokio::test(flavor = "current_thread")]
async fn the_managers_room_making_runs_off_the_runtime_and_is_not_cancelled() {
    let (started, done) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
    );
    let (go, wait) = mpsc::channel::<()>();
    let (s, d) = (started.clone(), done.clone());
    let run = WorkLane.run(Box::new(move || {
        s.store(true, Ordering::SeqCst);
        let _ = crate::blocking::busy::parked(|| wait.recv());
        d.store(true, Ordering::SeqCst);
    }));
    until("the job started", || started.load(Ordering::SeqCst)).await;
    drop(run);
    go.send(()).expect("the job waits");
    until("the job ran to its end", || done.load(Ordering::SeqCst)).await;
}
