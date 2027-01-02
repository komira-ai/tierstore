//! The holds of a job's trees as one admission (`jobs.rs`, `reserve.rs`, Linux, the FUSE front):
//! the bytes of the groups a mount holds are charged on `cache_disk`, an account of holds whose
//! limit is the low mark of the cache's budget (0.8 of it, with nothing that cannot go); a job
//! asks for every tree it names as one request, all or none.
//!
//! The cache's budget here is 10 MiB, so the held limit is 8 MiB; each tree is of packs of 1 MiB
//! (one group each), so a tree of `k` packs holds `k` MiB. The other budgets bound nothing.

#![expect(
    clippy::expect_used,
    reason = "test helpers: the module is cfg(all(test, linux)), which allow-expect-in-tests does not see"
)]

use std::sync::Arc;

use tierstore_evict::ReserveError;
use tierstore_limits::{Manager, Refusal, Resource, Why};
use tokio::task::JoinHandle;

use super::reserve::ADMIT_WAIT_MS;
use super::reserve_tests::{Listed, failed, none_open, tree};
use super::testing::Served;
use super::{OpenTimes, ServeError, Session};
use crate::blocking::WorkLane;
use crate::server::local_cache::testing::until;

const MIB: u64 = 1 << 20;

/// The cache's budget: the held limit is 0.8 of it.
const BUDGET: u64 = 10 * MIB;

/// Trees served over a store whose manager counts the holds of the cache's bytes, its room made on
/// the work lane.
fn served(name: &str) -> (Served, Manager) {
    let manager = Manager::builder().blocking(Arc::new(WorkLane)).build();
    (Served::on(name, BUDGET, 1 << 40, &manager), manager)
}

/// A mount of `tree` for the source at `path` (its job the path less its index), the source
/// recorded first, as a task of its own.
fn mount_at(
    served: &Served,
    tree: &Listed,
    path: &str,
) -> JoinHandle<Result<Arc<Session>, ServeError>> {
    let (trees, digest, path) = (served.trees.clone(), tree.digest, path.to_owned());
    trees.known(digest, &path, tree.list.clone());
    tokio::spawn(async move { trees.open_for(&digest, Some(&path)).await })
}

/// `tree` mounted for the source at `path`.
async fn mounted_at(served: &Served, tree: &Listed, path: &str) -> Arc<Session> {
    mount_at(served, tree, path)
        .await
        .expect("the mount ran")
        .expect("the tree is mounted")
}

/// Ends the session of `tree` held by the source at `path`.
fn end_at(served: &Served, path: &str, session: Arc<Session>) {
    assert!(served.trees.release(path));
    drop(session);
}

/// What a mount was refused for want of the bytes of its holds.
async fn refused_bytes(mounting: JoinHandle<Result<Arc<Session>, ServeError>>) -> Refusal {
    match failed(mounting).await {
        ServeError::Refused(ReserveError::Budget(refusal)) => refusal,
        other => panic!("the mount was not refused for the bytes of its holds: {other}"),
    }
}

/// Waits until `n` requests have joined the queue of `cache_disk`.
async fn waited(manager: &Manager, n: u64) {
    let joined = || manager.row(Resource::CacheDisk).waits == n;
    until("the jobs joined the queue of the cache's bytes", joined).await;
}

/// Asserts that at the held limit (6 of 8 MiB held) a job whose tree needs 3 MiB more waits, and
/// at its deadline is refused with the numbers: the limit, what is held and in use (the holds),
/// what it needed, in the admission's words; nothing of it is held or open. Catches a job admitted
/// past the held limit, and a refusal that names the bytes reserved rather than the holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn at_the_held_limit_a_job_needing_more_is_refused_with_the_numbers() {
    let (served, manager) = served("served-held-limit");
    let (a, b) = (tree("a", 6, "s", None), tree("b", 3, "s", None));
    let _first = mounted_at(&served, &a, "job-a/0").await;
    assert_eq!(served.trees.reserved(), 6 * MIB);
    let second = mount_at(&served, &b, "job-b/0");
    waited(&manager, 1).await;
    served.waits.clock().advance(ADMIT_WAIT_MS);
    let refusal = refused_bytes(second).await;
    let want = Refusal {
        resource: Resource::CacheDisk,
        budget: 8 * MIB,
        held: 6 * MIB,
        needed: 3 * MIB,
        in_use: 6 * MIB,
        why: Why::WaitedOut,
    };
    assert_eq!(refusal, want);
    assert_eq!(
        ServeError::Refused(ReserveError::Budget(refusal)).to_string(),
        format!(
            "the cache cannot hold the tree: cache_disk: budget {}, held {} ({} in use), needed \
             {}: the request waited for room and gave up",
            8 * MIB,
            6 * MIB,
            6 * MIB,
            3 * MIB
        )
    );
    assert!(none_open(&served, &b));
    assert_eq!(served.trees.reserved(), 6 * MIB);
}

/// Asserts that a job queued at the held limit is admitted once a holder releases: the end of the
/// first session lets its groups go, which grants the waiting job, and what is held is the new
/// tree's holds alone. Catches a job woken only by its deadline, and holds kept past their
/// session.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_queued_job_is_admitted_once_a_holder_releases() {
    let (served, manager) = served("served-held-release");
    let (a, b) = (tree("a", 6, "s", None), tree("b", 3, "s", None));
    let first = mounted_at(&served, &a, "job-a/0").await;
    let second = mount_at(&served, &b, "job-b/0");
    waited(&manager, 1).await;
    assert!(!second.is_finished());
    end_at(&served, "job-a/0", first);
    let session = second.await.expect("the mount ran").expect("admitted");
    assert!(session.tree().is_some());
    assert_eq!(served.trees.reserved(), 3 * MIB);
}

/// Asserts that the open of a session is timed in its parts on the trees' clock: a job queued at
/// the held limit while the clock moves 40 ms opens with an admission of 40 ms, and its mount
/// client's handshake and its pack opens waited for nothing (the clock did not move meanwhile); a
/// tree admitted at once has every part 0; and the parts are given once. Catches an admission
/// timed from the wrong instant, and the parts of one open sampled twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_parts_of_an_open_are_timed_on_the_trees_clock_and_given_once() {
    let (served, manager) = served("served-held-times");
    let (a, b) = (tree("a", 6, "s", None), tree("b", 3, "s", None));
    let at_once = OpenTimes {
        admit_ms: 0,
        holders_ms: Some(0),
        turn_ms: Some(0),
        packs_ms: 0,
    };
    let first = mounted_at(&served, &a, "job-a/0").await;
    assert_eq!(first.take_times(), Some(at_once));
    assert_eq!(first.take_times(), None, "given once");
    let second = mount_at(&served, &b, "job-b/0");
    waited(&manager, 1).await;
    served.clock.advance(40);
    end_at(&served, "job-a/0", first);
    let session = second.await.expect("the mount ran").expect("admitted");
    let queued = OpenTimes {
        admit_ms: 40,
        ..at_once
    };
    assert_eq!(session.take_times(), Some(queued));
}

/// Asserts that a job of two trees is never admitted half: its first tree waits, its second joins
/// the same request (the job needs 4 MiB); room for the first tree alone (3 MiB free) admits
/// neither, and room for both admits both. Catches a job that holds one tree while it waits for
/// another, and a second tree queued behind the first.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_two_tree_job_is_never_admitted_half() {
    let (served, manager) = served("served-held-half");
    let (x1, x2) = (tree("x1", 2, "s", None), tree("x2", 5, "s", None));
    let first_block = mounted_at(&served, &x1, "job-x/0").await;
    let second_block = mounted_at(&served, &x2, "job-x/1").await;
    let (a, b) = (tree("a", 2, "s", None), tree("b", 2, "s", None));
    let first = mount_at(&served, &a, "job/0");
    waited(&manager, 1).await;
    let second = mount_at(&served, &b, "job/1");
    let job_needs = || {
        served
            .trees
            .jobs
            .charge("job")
            .is_some_and(|c| c.get(Resource::CacheDisk) == 4 * MIB)
    };
    until("the second tree joined its job", job_needs).await;
    end_at(&served, "job-x/0", first_block);
    assert_eq!(served.trees.reserved(), 5 * MIB);
    assert!(!first.is_finished() && !second.is_finished());
    assert!(none_open(&served, &a) && none_open(&served, &b));
    assert_eq!(manager.row(Resource::CacheDisk).waits, 1);
    end_at(&served, "job-x/1", second_block);
    let (one, two) = (first.await, second.await);
    let one = one
        .expect("the mount ran")
        .expect("the first tree admitted");
    let two = two
        .expect("the mount ran")
        .expect("the second tree admitted");
    assert!(one.tree().is_some() && two.tree().is_some());
    assert_eq!(served.trees.reserved(), 4 * MIB);
}

/// Asserts that a source of a job whose request was granted is admitted at once while there is
/// room, and refused at once when there is none: it never waits behind its own job. Catches a
/// job that holds its first tree while its second waits in the queue (two such jobs wait on each
/// other).
/// Asserts that a tree added to a waiting job is told so when the mount that asked for the job
/// ends before the job is answered, and opens nothing.
///
/// Catches: the trees added to a job waiting forever once the mount that asked for it is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tree_added_to_a_job_is_told_when_the_mount_that_asked_for_it_ends() {
    let (served, manager) = served("served-held-asker");
    let block = mounted_at(&served, &tree("x", 7, "s", None), "job-x/0").await;
    let (a, b) = (tree("a", 2, "s", None), tree("b", 2, "s", None));
    let first = mount_at(&served, &a, "job/0");
    waited(&manager, 1).await;
    let second = mount_at(&served, &b, "job/1");
    let joined = || {
        served
            .trees
            .jobs
            .charge("job")
            .is_some_and(|c| c.get(Resource::CacheDisk) == 4 * MIB)
    };
    until("the second tree joined its job", joined).await;
    first.abort();
    let ended = first.await.map(|opened| opened.map(|_| ()));
    assert!(
        ended.is_err_and(|e| e.is_cancelled()),
        "the mount was ended"
    );
    let told = second.await.expect("the mount ran").map(|_| ());
    let Err(ServeError::Open(text)) = told else {
        panic!("not told: {told:?}");
    };
    assert_eq!(
        text,
        "the mount that asked for the tree's job ended before the job was answered"
    );
    assert!(none_open(&served, &a) && none_open(&served, &b));
    assert_eq!(served.trees.reserved(), 7 * MIB);
    end_at(&served, "job-x/0", block);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_jobs_later_source_is_admitted_or_refused_at_once_never_queued() {
    let (served, manager) = served("served-held-later");
    let (a, b, c) = (
        tree("a", 2, "s", None),
        tree("b", 2, "s", None),
        tree("c", 2, "s", None),
    );
    let _a = mounted_at(&served, &a, "job/0").await;
    let _b = mounted_at(&served, &b, "job/1").await;
    let x = tree("x", 3, "s", None);
    let _x = mounted_at(&served, &x, "job-x/0").await;
    assert_eq!(served.trees.reserved(), 7 * MIB);
    let refusal = refused_bytes(mount_at(&served, &c, "job/2")).await;
    let want = Refusal {
        resource: Resource::CacheDisk,
        budget: 8 * MIB,
        held: 7 * MIB,
        needed: 2 * MIB,
        in_use: 7 * MIB,
        why: Why::Full,
    };
    assert_eq!(refusal, want);
    assert_eq!(manager.row(Resource::CacheDisk).waits, 0);
    assert!(none_open(&served, &c));
}

/// Asserts that two jobs whose trees share every group are charged the groups once, and that after
/// the first job's session ends the groups stay charged until the second's ends. Catches a shared
/// group charged twice, and one released while a holder still reads it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_jobs_sharing_a_group_are_charged_it_once_until_the_second_ends() {
    let (served, _manager) = served("served-held-shared");
    let (a, b) = (tree("a", 3, "s", None), tree("a", 3, "t", None));
    let first = mounted_at(&served, &a, "job-1/0").await;
    let second = mounted_at(&served, &b, "job-2/0").await;
    assert_eq!(served.trees.reserved(), 3 * MIB);
    end_at(&served, "job-1/0", first);
    assert_eq!(served.trees.reserved(), 3 * MIB);
    end_at(&served, "job-2/0", second);
    assert_eq!(served.trees.reserved(), 0);
}
