//! The evictor's pass of the read path (`pass.rs`), kept out of `stack.rs`: the start's file
//! stays short of the cap of 1000 lines with room for what the start gains, and the pass is read
//! where it is changed. The steps of each eviction are recorded in the order they are made
//! (`Stack::take_steps`): the take of the lock, the commit of the cells published so far, the
//! removal of closed entries, the eviction of the open ones. The evictor's clock is injected and
//! its volume is a fake whose space the tests set ([`pass_on`]).

use std::path::Path;
use std::sync::Arc;

use tierstore_fetch_api::clock::ManualClock;
use tierstore_testkit::dir::TestDir;

use super::super::testing::FakeDisk;
use super::pass::Step::{self, CommitNow, Evict, RemoveClosed, TakeLock};
use super::stack::{self, Stack};
use super::stack_tests::{disk, holding, parts, written};
use super::testing::MIB;

/// The steps of the eviction of a process that holds the lock, in their order.
const HOLDER: [Step; 4] = [TakeLock, CommitNow, RemoveClosed, Evict];

/// A read path at `dir/new` with `budget`, whose evictor runs on `clock` over the volume `disk`,
/// started and past its first take of the lock: the pass of the tests of the evictor.
pub(super) async fn pass_on(
    dir: &Path,
    budget: u64,
    clock: Arc<ManualClock>,
    disk: Arc<FakeDisk>,
) -> Stack {
    let (root, legacy) = (dir.join("new"), dir.join("cache"));
    let mut stack_parts = parts(&root, budget, &legacy, &holding(&[]));
    stack_parts.clock = clock;
    stack_parts.disk = disk;
    let stack = stack::start(stack_parts).unwrap();
    stack.first_take().await;
    stack
}

/// Asserts that `stack.rs` is under 900 lines: the evictor's pass, its eviction, its target and
/// the room it makes for a writer live in `pass.rs`. Catches a pass moved back into the start's
/// file, which would leave it with no room under the cap of 1000 lines.
#[test]
fn stack_rs_is_under_900_lines() {
    let lines = include_str!("stack.rs").lines().count();
    assert!(lines < 900, "stack.rs has {lines} lines");
}

/// Asserts that a pass of the evictor that finds the cache's bytes past 90 percent of the budget
/// makes its steps in the order the read path has always made them: the lock, the commit, the
/// removal of closed entries, the eviction of open ones; that the first take of the lock at the
/// start records none (it is not a pass); that a second pass past 90 percent, with the lock held
/// already, makes the same four; and that a pass under it makes none. Catches a commit moved after
/// the removal (a round of the committer would then write the journal of a removed entry), and a
/// removal of closed entries moved after the eviction of open ones (a cell a read may want would
/// go first).
#[tokio::test]
async fn a_pass_runs_the_same_sequence_before_and_after() {
    let dir = TestDir::under(std::env::temp_dir(), "tspass-order");
    let clock = Arc::new(ManualClock::new());
    let stack = pass_on(dir.path(), 8 * MIB, clock, disk(1 << 40, 1 << 39)).await;
    assert!(stack.is_evictor());
    assert!(stack.take_steps().is_empty());
    let _ = (written(&stack, "cas/a", 4), written(&stack, "cas/b", 4));
    assert!(stack.pass().is_some());
    assert_eq!(stack.take_steps(), HOLDER);
    let _ = written(&stack, "cas/c", 4);
    assert!(stack.pass().is_some());
    assert_eq!(stack.take_steps(), HOLDER);
    assert!(stack.pass().is_some());
    assert!(stack.take_steps().is_empty(), "under 90 percent");
}

/// Asserts that the room a writer asks for runs the eviction of a pass, with the same steps in
/// the same order. Catches a room that skips the commit or the removal of closed entries.
#[tokio::test]
async fn a_room_request_runs_the_same_sequence_as_a_pass() {
    let dir = TestDir::under(std::env::temp_dir(), "tspass-room");
    let clock = Arc::new(ManualClock::new());
    let stack = pass_on(dir.path(), 8 * MIB, clock, disk(100 * MIB, 10 * MIB)).await;
    let room = stack.room();
    room(11 * MIB);
    assert_eq!(stack.take_steps(), HOLDER);
}

/// Asserts that a pass, and a room, of a process that cannot take the lock (another process holds
/// it) stop after the take: no commit, no removal of closed entries through the evictor, no
/// eviction. Catches a process without the lock that commits or evicts the store the evictor
/// owns.
#[tokio::test]
async fn a_pass_without_the_lock_stops_after_the_take() {
    let dir = TestDir::under(std::env::temp_dir(), "tspass-loser");
    let volume = disk(100 * MIB, 10 * MIB);
    let (one, two) = (Arc::new(ManualClock::new()), Arc::new(ManualClock::new()));
    let first = pass_on(dir.path(), 8 * MIB, one, volume.clone()).await;
    let second = pass_on(dir.path(), 8 * MIB, two, volume).await;
    assert!(first.is_evictor());
    assert!(!second.is_evictor());
    assert!(second.pass().is_none());
    assert_eq!(second.take_steps(), [TakeLock]);
    second.room()(11 * MIB);
    assert_eq!(second.take_steps(), [TakeLock]);
    assert!(first.take_steps().is_empty());
}

/// Asserts that the read path [`pass_on`] builds judges the volume it is given: on a volume of
/// 100 MiB with 7 MiB free, 3 MiB short of its floor of 10 percent, an empty store's target is 0;
/// with the floor free it is the budget. Catches a helper that drops the fake volume for the
/// default one, on which the tests of the free floor would pass for the wrong reason.
#[tokio::test]
async fn pass_on_judges_the_volume_it_is_given() {
    let dir = TestDir::under(std::env::temp_dir(), "tspass-volume");
    let volume = disk(100 * MIB, 7 * MIB);
    let clock = Arc::new(ManualClock::new());
    let stack = pass_on(dir.path(), 8 * MIB, clock, volume.clone()).await;
    assert_eq!(stack.target(), 0);
    volume.set_space(100 * MIB, 10 * MIB);
    assert_eq!(stack.target(), 8 * MIB);
}
