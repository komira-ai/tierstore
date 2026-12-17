//! The tree lists the preparations hold in memory, admitted by their bytes (the resource
//! `tree_lists` of the process's resource manager): a preparation learns the size of its tree's
//! list from the store's answer before it holds any of it, and is then admitted whole by that
//! size, waits in the manager's bounded queue in the order of arrival holding nothing of its list,
//! or is refused with the numbers of the account. The lists are held back by the test's gate on
//! the bodies of their reads, after the first half: the size is known, and the read is not done.

use std::sync::Arc;

use tierstore_limits::{Charge, Manager, Resource, Row};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::lists::CONFIGURED;
use super::names::SourceId;
use super::prepare::run;
use super::sources::Stage;
use super::testing::{AGENT, Rig, sidecar_key_of, sidecar_of, source};
use super::timings::Kept;
use super::waits::Doing;
use crate::server::local_cache::testing::until;
use crate::server::local_cache::trees::TreesConfig;
use crate::{ListEntry, ListKind, Mode, TreeList};

/// The keys of the L2 sidecars, whose reads the tests hold.
const SIDECARS: &str = "cas/l2/";

/// The keys of the tree lists.
const LISTS: &str = "cas/l/";

/// A tree of one empty file, `f<i>`: another tree for each `i`, whose list and sidecar are of
/// one size for every `i` of one digit.
fn tree(i: u32) -> TreeList {
    TreeList {
        entries: vec![ListEntry {
            path: format!("f{i}"),
            kind: ListKind::File {
                mode: Mode::new(0o644).expect("a mode"),
                size: 0,
                source: None,
                sha256: None,
            },
        }],
    }
}

/// The bytes of the L2 sidecar of [`tree`] `i`: what its preparation is admitted for.
fn sidecar_bytes(rig: &Rig, i: u32) -> u64 {
    let v2 = tree(i).encode_v2().expect("a list to encode");
    sidecar_of(&rig.bench.pack, &v2).len() as u64
}

/// The source `run`/0 of the tests' agent.
fn id(run: &str) -> SourceId {
    SourceId {
        agent: AGENT.to_owned(),
        run: run.to_owned(),
        index: 0,
        attempt: 0,
    }
}

/// A preparation a test began: its stage, what it does, and its task.
struct Begun {
    seen: watch::Receiver<Stage>,
    kept: Kept,
    task: JoinHandle<()>,
}

impl Begun {
    /// What the preparation does now.
    fn doing(&self) -> Doing {
        self.kept.progress.get().0
    }
}

/// Begins the preparation of the source `js.<i>` with the tree list `key`, on a task of its own.
fn begin(rig: &Rig, i: u32, key: &str) -> Begun {
    let (job, seen) = rig.provider.hold(id(&format!("js.{i}")), key);
    let kept = Arc::clone(&job.timings);
    let task = tokio::spawn(run(Arc::clone(&rig.provider.shared), job));
    Begun { seen, kept, task }
}

/// Puts [`tree`] `i` (its version 2 list and its sidecar) and begins its preparation for the
/// source `js.<i>`.
async fn begin_tree(rig: &Rig, i: u32) -> Begun {
    let key = rig.put_list_v2(&tree(i)).await;
    begin(rig, i, &key)
}

/// The account of the tree lists in the rig's resource manager.
fn lists(rig: &Rig) -> Row {
    rig.bench.store.limits().row(Resource::TreeLists)
}

/// The reads of a list held at the test's gate after the first half of their body.
fn at_gate(rig: &Rig) -> u64 {
    rig.bench.rig.tamper.mid_body.at_gate()
}

/// The preparations that read their list or make their tree now, as `/metricz` shows them.
fn preparing(rig: &Rig) -> u64 {
    rig.provider.shared.counts.preparing()
}

/// Waits until the preparation `begun` ends, and asserts the stage it ends on.
async fn ends(begun: Begun, stage: &Stage) {
    begun.task.await.expect("the preparation");
    assert_eq!(&*begun.seen.borrow(), stage);
}

/// A manager whose budget of tree lists is `budget` bytes, its queues of `queue` requests at most.
fn manager(budget: u64, queue: usize) -> Manager {
    Manager::builder()
        .budget(Resource::TreeLists, budget, "test")
        .queue_limit(queue)
        .build()
}

/// Asserts that with a budget of two lists, two preparations are admitted and read theirs while a
/// third and a fourth wait, holding nothing and reading nothing of theirs; that a release of the
/// first admits the third, the first to arrive, and not the fourth; and that a release of the
/// second admits the fourth. Each placed its tree in the end, and nothing is held after. Catches a
/// count of preparations instead of their bytes, a waiting preparation that reads its list, and
/// a queue that is not first in, first out.
#[tokio::test]
async fn past_a_budget_of_two_lists_the_others_wait_and_are_admitted_in_their_order() {
    let size = sidecar_bytes(&Rig::new("prov-lists-size").await, 1);
    let rig = Rig::limited("prov-lists-order", manager(2 * size, 1024)).await;
    for i in 1..=4 {
        assert_eq!(sidecar_bytes(&rig, i), size);
    }
    let gate = rig.bench.rig.tamper.mid_body.hold_under(SIDECARS);
    let first = begin_tree(&rig, 1).await;
    until("the first reads its list", || at_gate(&rig) == 1).await;
    let second = begin_tree(&rig, 2).await;
    until("the second reads its list", || at_gate(&rig) == 2).await;
    let third = begin_tree(&rig, 3).await;
    until("the third waits", || lists(&rig).waits == 1).await;
    let fourth = begin_tree(&rig, 4).await;
    until("the fourth waits", || lists(&rig).waits == 2).await;
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
    let row = lists(&rig);
    assert_eq!(
        (row.held, row.in_use, row.refusals),
        (2 * size, 2 * size, 0)
    );
    assert_eq!((at_gate(&rig), preparing(&rig)), (2, 2));
    assert_eq!((first.doing(), second.doing()), (Doing::Read, Doing::Read));
    assert_ne!(third.doing(), Doing::Read);
    assert_ne!(fourth.doing(), Doing::Read);

    rig.provider.release(source("js.1", 0)).expect("released");
    ends(first, &Stage::Released).await;
    until("the third is admitted and reads its list", || {
        third.doing() == Doing::Read && at_gate(&rig) == 2
    })
    .await;
    assert_ne!(fourth.doing(), Doing::Read);
    assert_eq!(lists(&rig).held, 2 * size);

    rig.provider.release(source("js.2", 0)).expect("released");
    ends(second, &Stage::Released).await;
    until("the fourth is admitted and reads its list", || {
        fourth.doing() == Doing::Read && at_gate(&rig) == 2
    })
    .await;
    gate.add_permits(16);
    ends(third, &Stage::Placed).await;
    ends(fourth, &Stage::Placed).await;
    let row = lists(&rig);
    assert_eq!((row.held, row.waits, row.refusals), (0, 2, 0));
    assert_eq!(preparing(&rig), 0);
}

/// Asserts that with a budget of two lists and a queue of one, a fourth preparation, which finds
/// the third waiting, is refused at once with the numbers of the account, word for word, and
/// counted; it holds nothing, and the third is still admitted when one of the two is released.
/// Catches a queue with no bound, and a refusal that does not say the budget, what is held and
/// what was needed.
#[tokio::test]
async fn a_preparation_past_the_bound_of_the_queue_is_refused_with_the_numbers() {
    let size = sidecar_bytes(&Rig::new("prov-lists-size-2").await, 1);
    let rig = Rig::limited("prov-lists-bound", manager(2 * size, 1)).await;
    let gate = rig.bench.rig.tamper.mid_body.hold_under(SIDECARS);
    let first = begin_tree(&rig, 1).await;
    until("the first reads its list", || at_gate(&rig) == 1).await;
    let second = begin_tree(&rig, 2).await;
    until("the second reads its list", || at_gate(&rig) == 2).await;
    let third = begin_tree(&rig, 3).await;
    until("the third waits", || lists(&rig).waits == 1).await;

    let fourth = begin_tree(&rig, 4).await;
    let budget = 2 * size;
    let why = format!(
        "the tree list was not admitted: tree_lists: budget {budget}, held {budget} ({budget} in \
         use), needed {size}: the queue of requests that wait for it is full (1 waiting, limit 1)"
    );
    ends(fourth, &Stage::Unmade(why)).await;
    let row = lists(&rig);
    assert_eq!((row.held, row.waits, row.refusals), (budget, 1, 1));

    rig.provider.release(source("js.1", 0)).expect("released");
    ends(first, &Stage::Released).await;
    until("the third is admitted", || third.doing() == Doing::Read).await;
    gate.add_permits(16);
    ends(second, &Stage::Placed).await;
    ends(third, &Stage::Placed).await;
    assert_eq!(lists(&rig).held, 0);
}

/// Asserts that ten preparations of small lists all read theirs at once, past the eight a count of
/// preparations let in: the budget, not a count, bounds them. Catches a count of turns left in
/// front of the admission by bytes.
#[tokio::test]
async fn ten_small_lists_are_read_at_once() {
    let rig = Rig::new("prov-lists-ten").await;
    let sizes: u64 = (0..10).map(|i| sidecar_bytes(&rig, i)).sum();
    let gate = rig.bench.rig.tamper.mid_body.hold_under(SIDECARS);
    let mut begun = Vec::new();
    for i in 0..10 {
        begun.push(begin_tree(&rig, i).await);
    }
    until("ten read their lists at once", || at_gate(&rig) == 10).await;
    assert_eq!(preparing(&rig), 10);
    assert_eq!(lists(&rig).held, sizes);
    assert!(begun.iter().all(|one| one.doing() == Doing::Read));
    gate.add_permits(16);
    for one in begun {
        ends(one, &Stage::Placed).await;
    }
    assert_eq!((lists(&rig).held, lists(&rig).waits), (0, 0));
}

/// Asserts that a release of a source whose preparation waits for admission ends it at once,
/// released, with nothing held for it then or after the release of the list that held the room
/// (no grant is left to a preparation that is gone). Catches a waiter that leaves its place in the
/// queue, or a grant, behind.
#[tokio::test]
async fn a_release_ends_a_preparation_that_waits_for_admission() {
    let size = sidecar_bytes(&Rig::new("prov-lists-size-3").await, 1);
    let rig = Rig::limited("prov-lists-release", manager(size, 1024)).await;
    let gate = rig.bench.rig.tamper.mid_body.hold_under(SIDECARS);
    let first = begin_tree(&rig, 1).await;
    until("the first reads its list", || at_gate(&rig) == 1).await;
    let second = begin_tree(&rig, 2).await;
    until("the second waits", || lists(&rig).waits == 1).await;

    rig.provider.release(source("js.2", 0)).expect("released");
    ends(second, &Stage::Released).await;
    assert_eq!(lists(&rig).held, size);
    rig.provider.release(source("js.1", 0)).expect("released");
    ends(first, &Stage::Released).await;
    let row = lists(&rig);
    assert_eq!((row.held, row.waits, row.refusals), (0, 1, 0));
    drop(gate);
}

/// Asserts that a preparation that waits for admission when the process stops fails with the
/// reason, and holds nothing. Catches a wait that a stop does not end.
#[tokio::test]
async fn a_preparation_that_waits_for_admission_fails_when_the_process_stops() {
    let size = sidecar_bytes(&Rig::new("prov-lists-size-4").await, 1);
    let limits = manager(size, 1024);
    let full = limits.fixed(Charge::of(Resource::TreeLists, size));
    let rig = Rig::limited("prov-lists-halt", limits).await;
    let waiting = begin_tree(&rig, 1).await;
    until("the preparation waits", || lists(&rig).waits == 1).await;
    rig.provider.halt();
    ends(
        waiting,
        &Stage::Failed("the provider is stopping".to_owned()),
    )
    .await;
    assert_eq!(lists(&rig).held, size);
    drop(full);
}

/// Asserts that a preparation begun once the process stopped fails with the reason though the
/// room is there, and reads and holds nothing. Catches a stop that only a wait in the queue sees.
#[tokio::test]
async fn a_preparation_begun_after_the_process_stops_fails() {
    let rig = Rig::new("prov-lists-stopped").await;
    rig.provider.halt();
    let begun = begin_tree(&rig, 1).await;
    ends(begun, &Stage::Failed("the provider is stopping".to_owned())).await;
    let row = lists(&rig);
    assert_eq!((row.held, row.waits), (0, 0));
    assert_eq!(preparing(&rig), 0);
}

/// Asserts that a tree with no sidecar is admitted by the size of its list: the read of the
/// sidecar that finds none holds nothing, and the list is held, while it is read, for its own
/// bytes. Catches a list read for want of a sidecar that is not counted.
#[tokio::test]
async fn a_list_read_for_want_of_a_sidecar_is_admitted_by_its_own_size() {
    let rig = Rig::new("prov-lists-fallback").await;
    let bytes = tree(5).encode_v2().expect("a list to encode");
    let key = rig.put_bytes(&bytes).await;
    let gate = rig.bench.rig.tamper.mid_body.hold_under(LISTS);
    let begun = begin(&rig, 5, &key);
    until("the list is read", || at_gate(&rig) == 1).await;
    assert_eq!(lists(&rig).held, bytes.len() as u64);
    assert_eq!(begun.doing(), Doing::Read);
    gate.add_permits(4);
    ends(begun, &Stage::Placed).await;
    assert_eq!(lists(&rig).held, 0);
}

/// Asserts that a preparation whose list is found of another size once it was admitted (the
/// object was written again while it waited) fails with both sizes and holds nothing, so that the
/// next `Mount` begins it again. Catches a list read past what it was admitted for.
#[tokio::test]
async fn a_list_of_another_size_once_admitted_fails_and_holds_nothing() {
    let size = sidecar_bytes(&Rig::new("prov-lists-size-5").await, 1);
    let limits = manager(4 * size, 1024);
    let full = limits.fixed(Charge::of(Resource::TreeLists, 4 * size));
    let rig = Rig::limited("prov-lists-resized", limits).await;
    let gate = rig.bench.rig.tamper.mid_body.hold_under(SIDECARS);
    let key = rig.put_list_v2(&tree(1)).await;
    let sidecar = sidecar_key_of(&key);
    let waiting = begin(&rig, 1, &key);
    until("the preparation waits", || lists(&rig).waits == 1).await;
    rig.bench
        .rig
        .replace(&sidecar, &vec![7u8; 2 * size as usize])
        .await;
    drop(full);
    let why = format!(
        "the L2 sidecar {sidecar} was {size} bytes and is {} bytes once admitted",
        2 * size
    );
    ends(waiting, &Stage::Failed(why)).await;
    assert_eq!(lists(&rig).held, 0);
    drop(gate);
}

/// Asserts that `trees.tree_lists_bytes`, when the file sets it, is the budget the preparations
/// are admitted by, its source the key, in place of the budget read at start; and that a file
/// that leaves it out keeps the budget read at start. Catches a configured budget that is read
/// and not applied.
#[tokio::test]
async fn a_configured_budget_of_tree_lists_is_the_budget() {
    let configured = TreesConfig {
        tree_lists_bytes: Some(300 << 20),
        ..TreesConfig::default()
    };
    let limits = manager(1 << 30, 1024);
    let rig = Rig::limited_with("prov-lists-configured", configured, limits).await;
    let row = lists(&rig);
    assert_eq!((row.budget, row.source.as_str()), (300 << 20, CONFIGURED));

    let rig = Rig::limited("prov-lists-unset", manager(1 << 30, 1024)).await;
    let row = lists(&rig);
    assert_eq!((row.budget, row.source.as_str()), (1 << 30, "test"));
}
