//! The requests of the core during a live update: from the `ready` of a hand-over to this process
//! until it takes the write role, a request waits for the hand-over whatever its `fetch_timeout`,
//! and its `fetch_timeout` counts from the hand-over's end. The clock is paused and moves when
//! every task waits, so no test waits for real time. A request waits as long as it watches the
//! mode of the cache: its task drops its receiver before it answers.

use std::sync::Arc;
use std::time::Duration;

use tierstore_fetch_api::entry::{EntrySpec, EntryStore as _};
use tierstore_fetch_api::ids::PackId;
use tierstore_fetch_api::list::ListL2 as _;
use tierstore_list::TreeListL2;
use tokio::runtime::Handle;
use tokio::time::Instant;

use super::super::Missed;
use super::{LONG, in_process, off_runtime};
use crate::TreeDigest;
use crate::server::local_cache::pack_testing::Pack;
use crate::server::local_cache::served::testing::Served;
use crate::server::local_cache::testing::{Rig, until};
use crate::server::local_cache::{Mode, Tick};
use crate::server::provider::testing::{list_of, sidecar_of};

/// The `fs.fetch_timeout` of these tests: far shorter than the hand-overs they make.
const FETCH: Duration = Duration::from_secs(1);

/// A hand-over sixty times as long as [`FETCH`]: node-02's lasted 4 min 16 s against its 60 s.
const HAND_OVER: Duration = Duration::from_secs(60);

/// Asserts that a request made while a hand-over to this process is under way waits for it past
/// its `fetch_timeout`, and is answered once the cache takes the write role, with the whole of its
/// `fetch_timeout` left for its work: after a hand-over sixty times as long as `fetch_timeout`
/// the request has not ended, and once the cache is read-write its work, which takes half of
/// `fetch_timeout`, is answered. Catches the update in which the lookups beneath the mount fail
/// with `EIO` while the write role has not moved yet, because they waited only `fetch_timeout`.
#[tokio::test(start_paused = true)]
async fn a_request_during_a_hand_over_waits_for_it_past_its_fetch_timeout() {
    let rig = Rig::new("tfs-in-handover");
    let holder = rig.locked();
    let taking = rig.locked();
    assert_eq!(taking.mode(), Mode::ReadOnly);
    taking.promise_write_role();
    let watchers = taking.mode_watchers();
    let over = in_process(&taking, None, FETCH);
    let asked = tokio::spawn(off_runtime(move || {
        over.call(FETCH, async { tokio::time::sleep(FETCH / 2).await })
    }));
    until("the request watches the mode of the cache", || {
        taking.mode_watchers() > watchers
    })
    .await;
    tokio::time::sleep(HAND_OVER).await;
    assert_eq!(
        taking.mode_watchers(),
        watchers + 1,
        "the request waits for the hand-over"
    );
    drop(holder);
    assert_eq!(taking.tick().unwrap(), Tick::Took);
    assert!(
        !taking.is_promised(),
        "the promise ends with the write role"
    );
    assert_eq!(asked.await.unwrap(), Ok(()));
    assert_eq!(taking.mode_watchers(), watchers);
}

/// Asserts that a hand-over whose take fails ends the wait for it: a request that waited past its
/// `fetch_timeout` for the hand-over then waits as on any read-only cache, for its `fetch_timeout`
/// from the end of the promise, and fails `read-only`. Catches a request that waits for ever
/// once the handed lock could not be taken.
#[tokio::test(start_paused = true)]
async fn a_hand_over_whose_take_fails_leaves_the_request_its_fetch_timeout() {
    let rig = Rig::new("tfs-in-handover-failed");
    let _holder = rig.locked();
    let taking = rig.locked();
    taking.promise_write_role();
    let watchers = taking.mode_watchers();
    let over = in_process(&taking, None, FETCH);
    let asked = tokio::spawn(off_runtime(move || over.writer()));
    until("the request watches the mode of the cache", || {
        taking.mode_watchers() > watchers
    })
    .await;
    tokio::time::sleep(HAND_OVER).await;
    assert_eq!(
        taking.mode_watchers(),
        watchers + 1,
        "the request waits for the hand-over"
    );
    taking.end_promise();
    assert!(!taking.is_promised());
    // Ended twice: the second end changes nothing.
    taking.end_promise();
    tokio::time::sleep(FETCH / 2).await;
    assert_eq!(
        taking.mode_watchers(),
        watchers + 1,
        "the request waits its fetch_timeout from the end of the promise"
    );
    assert_eq!(asked.await.unwrap(), Err(Missed::ReadOnly));
    assert_eq!(taking.mode(), Mode::ReadOnly);
}

/// Asserts that a request that began before the promise of the write role, and finds it at the
/// end of its `fetch_timeout`, waits on for the hand-over: it has not ended a hand-over later,
/// and is answered once the cache takes the write role. Catches a request made in the moment
/// between the mount's take and the promise, which would fail as on any read-only cache.
#[tokio::test(start_paused = true)]
async fn a_request_begun_before_the_promise_waits_on_for_the_hand_over() {
    let rig = Rig::new("tfs-in-handover-late");
    let holder = rig.locked();
    let taking = rig.locked();
    let watchers = taking.mode_watchers();
    let over = in_process(&taking, None, FETCH);
    let tasks = || Handle::current().metrics().num_alive_tasks();
    let before = tasks();
    let asked = tokio::spawn(off_runtime(move || over.writer()));
    until("the request's task is spawned", || tasks() > before + 1).await;
    // The request's task runs while this one sleeps, and the clock moves only once it waits:
    // its wait for the write role began before the promise.
    tokio::time::sleep(FETCH / 2).await;
    assert_eq!(taking.mode_watchers(), watchers + 1);
    taking.promise_write_role();
    tokio::time::sleep(HAND_OVER).await;
    assert_eq!(
        taking.mode_watchers(),
        watchers + 1,
        "the request waits for the hand-over"
    );
    drop(holder);
    assert_eq!(taking.tick().unwrap(), Tick::Took);
    assert_eq!(asked.await.unwrap(), Ok(()));
}

/// Asserts that the open of the session of a tree the read path knows with no session open (one
/// the process before this one placed, recorded after a hand-over) waits for the write role while
/// a hand-over to this process is under way, opening nothing meanwhile, and opens the session once
/// the cache takes the write role. Catches an open that went to the read path at once, while the
/// process before still held the tree's packs, and failed the open of the file with `EIO`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_open_of_a_served_session_during_a_hand_over_waits_for_it() {
    let rig = Rig::new("tfs-in-handover-served");
    let holder = rig.locked();
    let taking = rig.locked();
    taking.promise_write_role();
    let served = Served::in_process("tfs-in-handover-served-trees", 1 << 30, 1 << 40);
    assert!(taking.serve_trees(served.trees.clone()));
    let pack = Pack::new("cas/pack/one", &[1000, 2000, 3000]);
    let v2 = list_of(&pack).encode_v2().expect("a list");
    let list = Arc::new(TreeListL2::open(sidecar_of(&pack, &v2)).expect("a list"));
    let at = (TreeDigest::of(&v2), "jobs");
    assert!(served.trees.inherited(at, list, || true));
    let watchers = taking.mode_watchers();
    let over = in_process(&taking, None, LONG);
    let opening = tokio::spawn(off_runtime(move || over.open_served("jobs").map(|_| ())));
    until("the open watches the mode of the cache", || {
        taking.mode_watchers() > watchers
    })
    .await;
    assert!(
        served.trees.at("jobs").is_none(),
        "a session was opened before the hand-over ended"
    );
    drop(holder);
    assert_eq!(taking.tick().unwrap(), Tick::Took);
    assert_eq!(opening.await.unwrap(), Ok(()));
    assert!(served.trees.at("jobs").is_some());
}

/// Asserts that the open of a served session whose pack the process before still holds (the
/// entry of a pack a fill of its engine still writes stays locked until that process exits) is
/// tried again every `PAUSE` on the paused clock: with the pack held throughout it is refused
/// naming the open of the tree, not as an open with no answer, once `fs.fetch_timeout` would
/// pass, after the tries of more than half of it; with the pack let go after the first refusal
/// it opens the session. Catches the READs a hand-over left to this process answered `EIO` in the
/// moment before the process before ended.
#[tokio::test(start_paused = true)]
async fn the_open_of_a_served_session_tries_again_while_the_process_before_holds_a_pack() {
    const HELD: Duration = Duration::from_secs(5);
    let rig = Rig::new("tfs-in-held-pack");
    let cache = rig.locked();
    let before = Served::in_process("tfs-in-held-pack-before", 1 << 30, 1 << 40);
    let served = before.beside_in_process(1 << 30, 1 << 40);
    assert!(cache.serve_trees(served.trees.clone()));
    let pack = Pack::new("cas/pack/one", &[1000, 2000, 3000]);
    let v2 = list_of(&pack).encode_v2().expect("a list");
    let list = Arc::new(TreeListL2::open(sidecar_of(&pack, &v2)).expect("a list"));
    let spec = EntrySpec {
        pack: PackId {
            key: list.pack_record(0).expect("a pack").key,
            root: list.pack_root(0).expect("its root"),
        },
        size: list.pack_record(0).expect("a pack").pack_size,
    };
    assert!(
        served
            .trees
            .inherited((TreeDigest::of(&v2), "jobs"), list, || true)
    );
    let held = before
        .store
        .open(&spec)
        .expect("the entry the process before holds");
    let over = Arc::new(in_process(&cache, None, HELD));

    let began = Instant::now();
    let open = Arc::clone(&over);
    let refused = off_runtime(move || open.open_served("jobs").err()).await;
    let why = refused.expect("refused while the pack is held");
    assert!(
        why.starts_with(
            "the session of the tree at jobs was not opened: the tree could not be opened: "
        ),
        "{why}"
    );
    let tried = Instant::now() - began;
    assert!(tried > HELD / 2 && tried < HELD, "{tried:?}");
    assert!(served.trees.at("jobs").is_none());

    let tasks = || Handle::current().metrics().num_alive_tasks();
    let idle = tasks();
    let open = Arc::clone(&over);
    let opening = tokio::spawn(off_runtime(move || open.open_served("jobs").map(|_| ())));
    until("the open's task is spawned", || tasks() > idle + 1).await;
    // The first try runs while this task sleeps, and is refused: the clock moves only once the
    // open waits for its next try.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    drop(held);
    assert_eq!(before.store.drop_unused(), 1, "the process before lets go");
    assert_eq!(opening.await.unwrap(), Ok(()));
    assert!(served.trees.at("jobs").is_some());
}
