//! The open entries of a started read path ([`stack::start`]) with no bound of their own: an entry
//! nothing uses stays open until the budget of descriptors passes its high mark, where a pass lets
//! go of the least recently used down to the low mark; a pass folds in place, with no pressure, an
//! entry idle for the idle age or with a long journal, so journals stay short; after the hand-over
//! a pass lets go of every unused entry; and the limit the read path shows of its open entries is
//! the descriptors' budget over an entry's descriptors. The evictor's clock is moved by hand.
//!
//! Catches: a count of entries kept open when unused (1024 before), which closed and opened again
//! every second the packs a node used now and then; a budget past its high mark that no pass brings
//! down; an idle entry whose journal and last use stay unfolded for as long as it is open, so a
//! crash replays them all; an idle fold that closes the entry; a hand-over whose later passes keep
//! entries locked from the instance that took over; a limit shown that is not the budget's.

use std::sync::Arc;

use tierstore_entry::inproc::{FDS_PER_ENTRY, IDLE_FOLD_MS, JOURNAL_FOLD_BYTES};
use tierstore_fetch_api::clock::ManualClock;
use tierstore_fetch_api::entry::{Entry, EntrySpec, EntryStore as _};
use tierstore_fetch_api::ids::{CellRun, PackId};
use tierstore_journal::FileKind;
use tierstore_journal::format::{HEADER_LEN, RECORD_LEN, Snapshot};
use tierstore_limits::{Manager, Resource};
use tierstore_testkit::dir::TestDir;

use super::super::testing::wait_until;
use super::stack::{self, Stack};
use super::stack_tests::{Front, holding, parts};
use super::testing::{MIB, generation, pack_id};

/// The time of the first use of these tests, on the evictor's clock.
const T: u64 = 5_000;

/// The pack of key `k<n>`.
fn nth(n: u64) -> PackId {
    pack_id(&format!("k{n:05}"), generation(1))
}

/// A started stack in a scratch directory called `name`, whose budget of `packs-v2/` is `budget`
/// bytes, charging its entries on `limits`, its evictor's clock `clock`; and the directory.
async fn started(
    name: &str,
    budget: u64,
    limits: &Manager,
    clock: &ManualClock,
) -> (Stack, TestDir) {
    let dir = TestDir::under(std::env::temp_dir(), name);
    let (root, legacy) = (dir.path().join("new"), dir.path().join("cache"));
    let mut stack_parts = parts(&root, budget, &legacy, &holding(&[]));
    stack_parts.limits = limits.clone();
    stack_parts.clock = Arc::new(clock.clone());
    let stack = stack::start(stack_parts).unwrap();
    stack.first_take().await;
    (stack, dir)
}

/// Opens the entry of `pack`, `size` bytes, in the store of `stack`.
fn open(stack: &Stack, pack: &PackId, size: u64) -> Arc<dyn Entry> {
    let spec = EntrySpec {
        pack: pack.clone(),
        size,
    };
    stack.store().open(&spec).unwrap()
}

/// The snapshot on disk of the open entry of `pack` in the store of `stack`.
fn snapshot(stack: &Stack, pack: &PackId) -> Snapshot {
    let path = stack.store().entry(pack).unwrap().path(FileKind::Snapshot);
    Snapshot::decode(&std::fs::read(path).unwrap()).unwrap()
}

/// The length of the journal of the open entry of `pack` in the store of `stack`.
fn journal(stack: &Stack, pack: &PackId) -> u64 {
    let path = stack.store().entry(pack).unwrap().path(FileKind::Journal);
    std::fs::metadata(path).unwrap().len()
}

/// Claims, publishes and commits `cell` of `entry`, a whole cell of ones: one record of its
/// journal.
fn commit_cell(entry: &Arc<dyn Entry>, cell: u32) {
    let claimed = entry.claim(CellRun {
        first: cell,
        count: 1,
    });
    for claimed in claimed {
        entry.publish(claimed, &vec![1; MIB as usize]).unwrap();
    }
    entry.commit_batch().unwrap();
}

/// Asserts that entries nothing uses stay open while their descriptors are under the budget's
/// high mark (90%), and that once they pass it a pass lets go of the least recently used until
/// they are at its low mark (80%) at most, keeping the most recently used. (That they stay open
/// past the 1024 the pass used to keep is `open_bound_tests.rs`'s.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn idle_entries_are_kept_open_until_90_percent_of_the_budget() {
    let limits = Manager::builder()
        .budget(Resource::Descriptors, 150 * FDS_PER_ENTRY, "test")
        .build();
    let clock = ManualClock::new();
    let (stack, _dir) = started("tsidle-kept", 8 * MIB, &limits, &clock).await;
    let use_of = |n: u64| open(&stack, &nth(n), MIB).touch(1_000 + n, 0);
    for n in 0..130 {
        use_of(n);
    }
    assert!(stack.pass().is_some());
    assert_eq!(
        stack.store().packs().len(),
        130,
        "none let go under the high mark"
    );
    for n in 130..140 {
        use_of(n);
    }
    assert!(stack.pass().is_some());
    let mut kept = stack.store().packs();
    kept.sort();
    let budget = limits.row(Resource::Descriptors).budget;
    let low = budget * 8 / 10;
    assert!(
        (kept.len() as u64) * FDS_PER_ENTRY <= low,
        "{} entries kept, the low mark {low} descriptors",
        kept.len()
    );
    assert!(kept.len() < 130, "some let go: {}", kept.len());
    let expected: Vec<PackId> = (140 - kept.len() as u64..140).map(nth).collect();
    assert_eq!(kept, expected, "the most recently used kept");
}

/// Asserts that a pass with no pressure folds in place an entry nothing has used for the idle age,
/// and not one millisecond before: the snapshot then records its last use, its journal is a header
/// alone, and it stays open; a later pass does not fold it again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_entry_idle_past_the_idle_age_is_folded_without_pressure() {
    let clock = ManualClock::new();
    let (stack, _dir) = started("tsidle-age", 8 * MIB, &Manager::unlimited(), &clock).await;
    clock.advance(T);
    let pack = nth(0);
    open(&stack, &pack, MIB).touch(T, 0);
    clock.advance(IDLE_FOLD_MS - 1);
    assert!(stack.pass().is_some());
    assert_eq!(snapshot(&stack, &pack).epoch, 0, "not yet idle for the age");
    clock.advance(1);
    assert!(stack.pass().is_some());
    let folded = snapshot(&stack, &pack);
    assert_eq!((folded.epoch, folded.last_use), (1, T));
    assert_eq!(journal(&stack, &pack), HEADER_LEN as u64);
    assert_eq!(stack.store().packs(), vec![pack.clone()], "kept open");
    clock.advance(IDLE_FOLD_MS);
    assert!(stack.pass().is_some());
    assert_eq!(snapshot(&stack, &pack).epoch, 1, "not folded again");
}

/// Asserts that a pass with no pressure folds in place an entry nothing uses whose journal reached
/// the bound, however recently it was used, and not one whose journal is a record short of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_entry_with_a_long_journal_is_folded_without_pressure() {
    let clock = ManualClock::new();
    let (stack, _dir) = started("tsidle-journal", 1 << 30, &Manager::unlimited(), &clock).await;
    clock.advance(T);
    let records = (JOURNAL_FOLD_BYTES - HEADER_LEN as u64) / RECORD_LEN as u64;
    let cells = u32::try_from(records).unwrap();
    let pack = nth(0);
    let entry = open(&stack, &pack, u64::from(cells) * MIB);
    for cell in 0..cells - 1 {
        commit_cell(&entry, cell);
    }
    entry.touch(T, 0);
    drop(entry);
    assert!(stack.pass().is_some());
    assert_eq!(snapshot(&stack, &pack).epoch, 0, "a record short");
    let entry = open(&stack, &pack, u64::from(cells) * MIB);
    commit_cell(&entry, cells - 1);
    drop(entry);
    assert_eq!(journal(&stack, &pack), JOURNAL_FOLD_BYTES);
    assert!(stack.pass().is_some());
    assert_eq!(snapshot(&stack, &pack).epoch, 1, "folded at the bound");
    assert_eq!(journal(&stack, &pack), HEADER_LEN as u64);
    assert_eq!(stack.store().packs(), vec![pack], "kept open");
}

/// Asserts that a pass whose idle fold fails (a directory where the entry's new snapshot would be
/// written) lets go of the entry, unfolded, and goes on to its eviction; and that the next open of
/// the pack replays it into an entry whose commits work.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pass_whose_idle_fold_fails_lets_go_of_the_entry_and_goes_on() {
    let clock = ManualClock::new();
    let (stack, _dir) = started("tsidle-fails", 8 * MIB, &Manager::unlimited(), &clock).await;
    clock.advance(T);
    let pack = nth(0);
    open(&stack, &pack, MIB).touch(T, 0);
    let blocker = stack
        .store()
        .entry(&pack)
        .unwrap()
        .path(FileKind::SnapshotTemp);
    std::fs::create_dir(&blocker).unwrap();
    std::fs::write(blocker.join("x"), b"x").unwrap();
    clock.advance(IDLE_FOLD_MS);
    assert!(stack.pass().is_some(), "the pass went on to its eviction");
    assert_eq!(stack.store().packs(), Vec::new(), "let go of");
    std::fs::remove_dir_all(&blocker).unwrap();
    let again = open(&stack, &pack, MIB);
    commit_cell(&again, 0);
}

/// Asserts that after the hand-over a pass still lets go of every entry nothing uses any more,
/// however many (more than a batch of the let-go), and keeps the one still in use until its use
/// ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hand_over_pass_still_lets_go_of_every_unused_entry() {
    let clock = ManualClock::new();
    let (stack, _dir) = started("tsidle-hand", 8 * MIB, &Manager::unlimited(), &clock).await;
    let mut in_use: Vec<Arc<dyn Entry>> = (0..150).map(|n| open(&stack, &nth(n), MIB)).collect();
    stack.served().hand_over();
    wait_until("the hand-over's let-go is done", || {
        !stack.served().letting_go()
    })
    .await;
    assert_eq!(stack.store().packs().len(), 150, "kept while in use");
    let last = in_use.pop().unwrap();
    drop(in_use);
    assert!(stack.pass().is_some());
    assert_eq!(
        stack.store().packs(),
        vec![nth(149)],
        "every unused one let go"
    );
    drop(last);
    assert!(stack.pass().is_some());
    assert!(stack.store().packs().is_empty());
}

/// Asserts that the limit of the open entries on `/metricz` is the budget of descriptors over the
/// descriptors of an entry, and follows the budget when it moves; the count of the open entries
/// and of the opens refused are shown beside it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_entries_open_limit_family_follows_the_descriptor_budget() {
    let limits = Manager::builder()
        .budget(Resource::Descriptors, 1_000 * FDS_PER_ENTRY, "test")
        .build();
    let clock = ManualClock::new();
    let (stack, _dir) = started("tsidle-limit", 8 * MIB, &limits, &clock).await;
    let front = Front::over("tsidle-limit-front", &stack);
    let page = front.page();
    for line in [
        "tierstore_cache_entries_open 0\n",
        "tierstore_cache_entries_open_limit 1000\n",
        "tierstore_cache_entries_open_refused_total 0\n",
    ] {
        assert!(page.contains(line), "{line} in {page}");
    }
    limits.set_budget(Resource::Descriptors, 2_500 * FDS_PER_ENTRY);
    let page = front.page();
    assert!(
        page.contains("tierstore_cache_entries_open_limit 2500\n"),
        "{page}"
    );
}
