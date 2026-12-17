//! The cache's bytes as a criterion of the process's resource manager (`limits.rs`, `pass.rs`):
//! a pass lets go of nothing at or under 90 percent of the budget and down to 80 percent past it,
//! through the evictor as the manager's shedder; the free floor moves the budget; a reservation
//! of the cache's bytes and a writer's room are made inline through the same manager; the order of
//! what goes (closed entries left by an earlier process, then in the order they closed, then
//! unheld open entries by the stamp of their lease, then cold groups of held ones); and a process
//! without the evictor lock. The evictor's clock is injected and its volume is a fake whose space
//! the tests set ([`pass_on`]); no loop runs a pass by itself.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use hyper::StatusCode;
use tierstore_fetch_api::clock::ManualClock;
use tierstore_fetch_api::entry::{Entry as _, EntrySpec, EntryStore as _};
use tierstore_fetch_api::ids::{HolderId, PackId};
use tierstore_journal::FileKind;
use tierstore_limits::Resource::CacheDisk;
use tierstore_limits::{Charge, Row};
use tierstore_testkit::dir::TestDir;

use super::super::testing::FakeDisk;
use super::pass::Step::{self, CommitNow, Evict, RemoveClosed, TakeLock};
use super::pass_tests::pass_on;
use super::stack::{self, Stack};
use super::stack_tests::{Front, disk, gone, holding, parts, settled, written};
use super::testing::{MIB, generation, object, pack_id};

/// The steps of the eviction the manager has the evictor make, in their order.
const SHED: [Step; 4] = [TakeLock, CommitNow, RemoveClosed, Evict];

/// The holder of the tests that hold groups of an entry.
const HOLDER: HolderId = HolderId(7);

/// A read path at `dir/new` with a budget of `budget` bytes, on a volume of 1 TiB, half free,
/// past its first take of the lock.
async fn node(dir: &Path, budget: u64) -> Stack {
    let clock = Arc::new(ManualClock::new());
    pass_on(dir, budget, clock, disk(1 << 40, 1 << 39)).await
}

/// The pack of `key`.
fn pack(key: &str) -> PackId {
    pack_id(key, generation(1))
}

/// An open entry of `key` in the store of `stack` whose `cells` cells are published, its last use
/// at `stamp` (the stamp of its lease on the manager): its pack.
fn used_at(stack: &Stack, key: &str, cells: u32, stamp: u64) -> PackId {
    let _ = written(stack, key, cells);
    stack.store().entry(&pack(key)).unwrap().touch(stamp, 0);
    pack(key)
}

/// Whether the entry of `key` is open in the store of `stack`.
fn open(stack: &Stack, key: &str) -> bool {
    stack.store().packs().contains(&pack(key))
}

/// The row of the cache's bytes on the manager of `stack`.
fn row(stack: &Stack) -> Row {
    stack.store().limits().row(CacheDisk)
}

/// Asserts that a pass with the cache's bytes at 85 percent of the budget commits, removes and
/// evicts nothing, though they are near the budget, and gives an empty report. Catches a pass that
/// evicts towards the budget every second, as the pass before the manager's marks did.
#[tokio::test]
async fn a_pass_at_85_percent_evicts_nothing() {
    let dir = TestDir::under(std::env::temp_dir(), "tssweep-85");
    let stack = node(dir.path(), 20 * MIB).await;
    used_at(&stack, "cas/a", 9, 1_000);
    used_at(&stack, "cas/b", 8, 2_000);
    assert_eq!(row(&stack).held, 17 * MIB);
    let report = stack.pass().unwrap();
    assert!(stack.take_steps().is_empty());
    assert_eq!((report.entries_removed, report.cells_punched), (0, 0));
    assert_eq!(row(&stack).held, 17 * MIB);
    assert!(open(&stack, "cas/a") && open(&stack, "cas/b"));
}

/// Asserts that a pass with the cache's bytes at 91 percent of the budget lets go of the least
/// recently used entries until they are at 80 percent at most: of seven entries of 13 MiB on a
/// budget of 100 MiB, the oldest goes and the rest stay. Catches a sweep down to the budget or to
/// the high mark (nothing would go), and one that goes past the low mark.
#[tokio::test]
async fn a_pass_at_91_percent_evicts_to_under_80() {
    let dir = TestDir::under(std::env::temp_dir(), "tssweep-91");
    let stack = node(dir.path(), 100 * MIB).await;
    let keys: Vec<String> = (0..7).map(|n| format!("cas/k{n}")).collect();
    for (n, key) in (0..).zip(&keys) {
        used_at(&stack, key, 13, 1_000 + n);
    }
    assert_eq!(row(&stack).held, 91 * MIB);
    let report = stack.pass().unwrap();
    assert_eq!(stack.take_steps(), SHED);
    assert_eq!(report.entries_removed, 1);
    assert_eq!(row(&stack).held, 78 * MIB);
    assert!(!open(&stack, &keys[0]));
    assert!(keys[1..].iter().all(|key| open(&stack, key)));
}

/// Asserts that the sweep starts past 90 percent, not at it: at exactly 90 percent a pass does
/// nothing; one cell more and it lets go down to 80 percent at most. The admission limit of the
/// cache's bytes is their whole budget, so a fill is never refused between the two marks. Catches
/// a sweep that starts at the high mark (every fill at 90 percent would evict), and one that waits
/// for the budget.
#[tokio::test]
async fn a_pass_at_exactly_90_percent_does_not_start_a_sweep_and_91_does() {
    let dir = TestDir::under(std::env::temp_dir(), "tssweep-90");
    let stack = node(dir.path(), 100 * MIB).await;
    for n in 0..9_u64 {
        used_at(&stack, &format!("cas/k{n}"), 10, 1_000 + n);
    }
    assert_eq!(row(&stack).held, 90 * MIB);
    assert!(stack.pass().is_some());
    assert!(stack.take_steps().is_empty());
    assert_eq!(row(&stack).held, 90 * MIB);
    used_at(&stack, "cas/last", 1, 2_000);
    let report = stack.pass().unwrap();
    assert_eq!(stack.take_steps(), SHED);
    assert_eq!(report.entries_removed, 2);
    assert_eq!(row(&stack).held, 71 * MIB);
    assert!(!open(&stack, "cas/k0") && !open(&stack, "cas/k1"));
    assert!(open(&stack, "cas/k2") && open(&stack, "cas/last"));
}

/// Asserts that the free floor moves the budget: a volume 10 MiB short of its floor lowers a
/// budget of 100 MiB to what the cache holds less those 10 MiB (40 MiB), so a cache at half the
/// budget is swept, to 80 percent of the lowered budget; once the volume has room again the budget
/// is back and a pass does nothing. Catches a floor that removes only what the volume lacks while
/// the marks stay where they were, and a budget left lowered.
#[tokio::test]
async fn free_floor_lowering_the_budget_triggers_a_sweep_even_below_90_percent_of_the_old_budget() {
    let dir = TestDir::under(std::env::temp_dir(), "tssweep-floor");
    let volume = Arc::new(FakeDisk::new());
    volume.set_space(1000 * MIB, 500 * MIB);
    let stack = pass_on(
        dir.path(),
        100 * MIB,
        Arc::new(ManualClock::new()),
        volume.clone(),
    )
    .await;
    for n in 0..5_u64 {
        used_at(&stack, &format!("cas/k{n}"), 10, 1_000 + n);
    }
    assert!(stack.pass().is_some());
    assert!(stack.take_steps().is_empty(), "50 percent, the floor free");
    // The floor is 100 MiB, 10 percent of the volume: 10 MiB lacking.
    volume.set_space(1000 * MIB, 90 * MIB);
    let report = stack.pass().unwrap();
    assert_eq!(row(&stack).budget, 40 * MIB);
    assert_eq!(stack.take_steps(), SHED);
    assert_eq!(report.entries_removed, 2);
    assert_eq!(row(&stack).held, 30 * MIB);
    volume.set_space(1000 * MIB, 500 * MIB);
    assert!(stack.pass().is_some());
    assert_eq!(row(&stack).budget, 100 * MIB);
    assert!(stack.take_steps().is_empty());
}

/// Asserts the order of the eviction: whole unheld entries go least recently used first by the
/// stamp of their lease on the manager (an entry opened later but last used earlier goes first),
/// and every one of them goes before a cold group of an entry a holder holds, though that entry
/// was last used before them all; the held group stays. The hold of that group (16 MiB, in use)
/// is counted once (section 5a.4): its cells are on disk, so the account holds the cells alone,
/// and those are what the sweep brings to the low mark (32 MiB), so one cold group of 16 cells is
/// punched, not the 18 cells that an account with the hold counted a second time would ask for.
/// Catches a second order of recency (the order the entries were opened, or of their packs), a
/// held entry punched while unheld ones are left, and a hold counted as bytes of the volume twice.
#[tokio::test]
async fn unheld_entries_go_before_groups_of_held_entries_in_stamp_order() {
    let dir = TestDir::under(std::env::temp_dir(), "tssweep-order");
    let stack = node(dir.path(), 40 * MIB).await;
    used_at(&stack, "cas/x", 18, 3_000);
    used_at(&stack, "cas/y", 18, 2_000);
    used_at(&stack, "cas/z", 1, 4_000);
    assert!(stack.pass().is_some());
    assert!(!open(&stack, "cas/y"), "last used before cas/x");
    assert!(open(&stack, "cas/x") && open(&stack, "cas/z"));
    assert_eq!(row(&stack).held, 19 * MIB);
    let big = used_at(&stack, "cas/big", 34, 1_000);
    let spec = EntrySpec {
        pack: big.clone(),
        size: 34 * MIB,
    };
    assert_eq!(stack.store().hold_groups(HOLDER, &spec, &[0]).unwrap(), 1);
    let report = stack.pass().unwrap();
    assert_eq!(report.entries_removed, 2);
    assert!(!open(&stack, "cas/x") && !open(&stack, "cas/z"));
    assert!(open(&stack, "cas/big"));
    assert_eq!(report.cells_punched, 16);
    // 18 MiB of cells, the held group's 16 among them: its hold (16 MiB, in use) adds nothing.
    assert_eq!(row(&stack).in_use, 16 * MIB);
    assert_eq!(row(&stack).held, 18 * MIB);
    let info = stack.store().entries();
    assert_eq!(info.len(), 1);
    assert_eq!(info[0].counts.used(), 18);
    assert_eq!(stack.store().drop_holder(HOLDER), 1);
}

/// Asserts that a reservation of the cache's bytes that would take them past the budget has room
/// made inline, through the evictor, and is granted, with no pass: the least recently used entry
/// goes, just enough for the reservation. Catches a reservation refused while unused entries hold
/// the bytes it lacks, and room made down to the low mark.
#[tokio::test]
async fn a_fill_that_would_pass_the_budget_makes_room_inline_and_succeeds() {
    let dir = TestDir::under(std::env::temp_dir(), "tssweep-fill");
    let stack = node(dir.path(), 10 * MIB).await;
    used_at(&stack, "cas/a", 4, 1_000);
    used_at(&stack, "cas/b", 4, 2_000);
    let limits = stack.store().limits().clone();
    let reserved = limits.reserve(&Charge::of(CacheDisk, 4 * MIB));
    assert!(reserved.is_ok(), "{reserved:?}");
    assert_eq!(stack.take_steps(), SHED);
    assert!(!open(&stack, "cas/a") && open(&stack, "cas/b"));
    assert_eq!(row(&stack).held, 8 * MIB);
    drop(reserved);
    assert_eq!(row(&stack).held, 4 * MIB);
}

/// Asserts that a writer's room and a fill's reservation are made by the same manager, on the one
/// account of the cache's bytes: the reservation makes room through the evictor, and the room the
/// writer then asks (1 MiB more free than the volume has) is made through it too, counting the
/// reservation in what the account holds. Catches a room that evicts on its own, beside the
/// manager (the two would not see each other's bytes).
#[tokio::test]
async fn a_put_room_request_and_a_fill_ask_the_same_manager() {
    let dir = TestDir::under(std::env::temp_dir(), "tssweep-same");
    let clock = Arc::new(ManualClock::new());
    let stack = pass_on(dir.path(), 10 * MIB, clock, disk(100 * MIB, 10 * MIB)).await;
    for (n, key) in (0..).zip(["cas/a", "cas/b", "cas/c", "cas/d"]) {
        used_at(&stack, key, 2, 1_000 + n);
    }
    let limits = stack.store().limits().clone();
    let reserved = limits.reserve(&Charge::of(CacheDisk, 4 * MIB)).unwrap();
    assert_eq!(stack.take_steps(), SHED);
    assert!(!open(&stack, "cas/a"));
    assert_eq!(row(&stack).held, 10 * MIB);
    stack.room()(11 * MIB);
    assert_eq!(stack.take_steps(), SHED);
    assert!(!open(&stack, "cas/b"));
    assert!(open(&stack, "cas/c") && open(&stack, "cas/d"));
    assert_eq!(
        row(&stack).held,
        8 * MIB,
        "4 MiB of cells and the reservation"
    );
    drop(reserved);
}

/// Asserts that the closed entries go in the order they always went: the entries an earlier
/// process left, oldest written first, then the entries this process closed, in the order it
/// closed them, until the cache's bytes are at 80 percent at most. Catches a sweep that removes
/// closed entries in another order (by size, or the newest first), or skips the entries left.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remove_closed_order_is_unchanged() {
    let dir = TestDir::under(std::env::temp_dir(), "tssweep-closed");
    // 2.25 MiB: two entries of 1 MiB fit at the take; four pass 90 percent, and the low mark
    // (1.8 MiB) keeps one.
    let budget = 9 * MIB / 4;
    let earlier = node(dir.path(), budget).await;
    let mut left = Vec::new();
    for (key, seconds) in [("cas/left1", 10), ("cas/left2", 20)] {
        left.push(written(&earlier, key, 1));
        assert_eq!(earlier.store().let_go_unused().unwrap(), 1);
        let file = std::fs::File::options()
            .write(true)
            .open(&left[left.len() - 1])
            .unwrap();
        file.set_modified(UNIX_EPOCH + Duration::from_secs(seconds))
            .unwrap();
    }
    let store = Arc::downgrade(earlier.store());
    drop(earlier);
    gone(store).await;
    let stack = node(dir.path(), budget).await;
    assert!(stack.is_evictor());
    assert!(
        left.iter().all(|data| data.exists()),
        "both fit at the take"
    );
    let mut own = Vec::new();
    for key in ["cas/c1", "cas/c2"] {
        own.push(written(&stack, key, 1));
        assert_eq!(stack.store().let_go_unused().unwrap(), 1);
    }
    assert!(stack.pass().is_some());
    assert!(
        !left[0].exists() && !left[1].exists(),
        "the entries left go first"
    );
    assert!(!own[0].exists(), "then the first closed");
    assert!(own[1].exists(), "the last closed is kept");
    assert!(row(&stack).held <= budget * 4 / 5);
}

/// Asserts that a process without the evictor lock (the other side of a hand-over) lets go of no
/// cache bytes however far past 90 percent its account is: its pass gives no report and makes no
/// step but the take of the lock, its entries stay, and its sweep is not left backed off; once the
/// evictor is gone, its next pass takes the lock and sweeps down to 80 percent. Catches a process
/// that evicts the store another process owns, one that fails its pass, and one that stops
/// sweeping the cache's bytes after it found the lock held.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_process_without_the_write_role_does_not_evict_and_does_not_error() {
    let dir = TestDir::under(std::env::temp_dir(), "tssweep-loser");
    let first = node(dir.path(), 10 * MIB).await;
    let second = node(dir.path(), 10 * MIB).await;
    assert!(first.is_evictor() && !second.is_evictor());
    used_at(&second, "cas/a", 5, 1_000);
    used_at(&second, "cas/b", 5, 2_000);
    assert!(second.pass().is_none());
    let steps = second.take_steps();
    assert!(!steps.is_empty() && steps.iter().all(|step| *step == TakeLock));
    assert!(open(&second, "cas/a") && open(&second, "cas/b"));
    assert_eq!(row(&second).held, 10 * MIB);
    assert!(!row(&second).sweep_stuck);
    assert!(first.take_steps().is_empty());
    let store = Arc::downgrade(first.store());
    drop(first);
    gone(store).await;
    assert!(second.pass().is_some());
    assert!(second.is_evictor());
    assert!(!open(&second, "cas/a") && open(&second, "cas/b"));
    assert_eq!(row(&second).held, 5 * MIB);
}

/// Asserts that the files of the closed entries count toward the marks as the cells of the open
/// ones do: two closed entries at about 60 percent of the budget are kept, and a third that takes
/// the account past 90 percent has the oldest removed. Catches a sweep that judges the open
/// entries alone (closed entries would fill the volume unswept).
#[tokio::test]
async fn closed_bytes_count_toward_the_marks() {
    let dir = TestDir::under(std::env::temp_dir(), "tssweep-closed-marks");
    let stack = node(dir.path(), 10 * MIB).await;
    let mut data = Vec::new();
    for (key, cells) in [("cas/a", 3), ("cas/b", 3)] {
        data.push(written(&stack, key, cells));
        assert_eq!(stack.store().let_go_unused().unwrap(), 1);
    }
    assert!(stack.pass().is_some());
    assert!(stack.take_steps().is_empty());
    data.push(written(&stack, "cas/c", 4));
    assert_eq!(stack.store().let_go_unused().unwrap(), 1);
    assert!(stack.store().entries().is_empty());
    assert!(row(&stack).held >= 10 * MIB, "the files of the three");
    assert!(stack.pass().is_some());
    assert_eq!(stack.take_steps(), SHED);
    assert!(!data[0].exists(), "the oldest closed goes");
    assert!(data[1].exists() && data[2].exists());
    assert!(row(&stack).held <= 8 * MIB);
    assert_eq!(row(&stack).held, stack.store().closed_bytes());
}

/// Asserts that an idle node's passes, with the cache's bytes under 90 percent, make no step of
/// the eviction and list none of the store's entries, and commit only what fills published: the
/// first pass commits the cells of the fill before it (its journal grows), and the passes after
/// it, with nothing published since, commit nothing (the journal stays as it is). Catches a pass
/// that takes the lock, commits and evicts every second whatever the cache holds.
#[tokio::test]
async fn an_idle_node_does_not_commit_every_second() {
    let dir = TestDir::under(std::env::temp_dir(), "tssweep-idle");
    let a = object(2 * MIB, 4);
    let upstream = holding(&[("cas/a", &a, generation(4))]);
    let (root, legacy) = (dir.path().join("new"), dir.path().join("cache"));
    let stack = stack::start(parts(&root, 64 * MIB, &legacy, &upstream)).unwrap();
    stack.first_take().await;
    let front = Front::over("tssweep-idle-front", &stack);
    front.holds(&[("cas/a", &a)]).await;
    assert_eq!(front.get("cas/a").await, (StatusCode::OK, a.to_vec()));
    settled(&stack).await;
    let journal = || {
        let entry = (stack.store().entry(&pack_id("cas/a", generation(4)))).unwrap();
        std::fs::metadata(entry.path(FileKind::Journal))
            .unwrap()
            .len()
    };
    let scans = stack.scans();
    let before = journal();
    assert!(stack.pass().is_some());
    let committed = journal();
    assert!(committed > before, "the fill's cells committed");
    for _ in 0..3 {
        assert!(stack.pass().is_some());
    }
    assert_eq!(journal(), committed, "nothing more committed");
    assert!(stack.take_steps().is_empty());
    assert_eq!(stack.scans(), scans);
}
