//! The cache's bytes while the two processes of a hand-over run at once over one directory, their
//! budgets split (`Manager::begin_overlap`): the bytes are the volume's, so their budget is not
//! split, and what is not enforced is stated here: each process's account counts only what it
//! holds, so the two together pass the budget with neither sweeping; the free floor of the volume,
//! which each process checks on its own, is the one guard across both, and each one's path of it
//! lets go of bytes: the evictor's through its lowered budget, the other's through its removal of
//! the closed entries no process has open. Neither removes an entry the other has open.

use std::sync::Arc;

use tierstore_fetch_api::clock::ManualClock;
use tierstore_fetch_api::entry::{Entry as _, EntryStore as _};
use tierstore_fetch_api::ids::PackId;
use tierstore_journal::FileKind;
use tierstore_limits::Resource::CacheDisk;
use tierstore_testkit::dir::TestDir;

use super::super::testing::FakeDisk;
use super::pass::Step::{CommitNow, Evict, RemoveClosed, TakeLock};
use super::pass_tests::pass_on;
use super::stack::Stack;
use super::stack_tests::written;
use super::testing::{MIB, generation, pack_id};

/// The pack of `key`.
fn pack(key: &str) -> PackId {
    pack_id(key, generation(1))
}

/// An open entry of `key` in the store of `stack` whose `cells` cells are published, its last use
/// at `stamp`: the path of its data file.
fn used_at(stack: &Stack, key: &str, cells: u32, stamp: u64) -> std::path::PathBuf {
    let data = written(stack, key, cells);
    stack.store().entry(&pack(key)).unwrap().touch(stamp, 0);
    data
}

/// Whether the entry of `key` is open in the store of `stack`.
fn open(stack: &Stack, key: &str) -> bool {
    stack.store().packs().contains(&pack(key))
}

/// What the account of the cache's bytes of `stack` holds, and its budget.
fn bytes(stack: &Stack) -> (u64, u64) {
    let row = stack.store().limits().row(CacheDisk);
    (row.held, row.budget)
}

/// Asserts, with the predecessor (the evictor) and the successor (not the evictor) over one
/// directory and one volume, their budgets split: the cache's bytes keep their budget of 100 MiB in
/// both; each account holds under 90 percent of it while the two together hold more than all of it,
/// and no pass of either lets go of anything while the volume keeps its free floor (what is not
/// enforced); once the volume lacks 10 MiB of its floor, the successor's pass removes the closed
/// entry no process has open and keeps the one the predecessor has open, and the predecessor's
/// pass sheds its own least recently used entry through the budget the floor lowers, keeping the
/// more recent one and never touching the successor's open entries. Catches a free floor that only the evictor checks
/// (the successor's closed entries would fill the volume beside it), a removal of an entry the
/// other process holds, and a split of the volume's bytes, which would halve the cache of both.
#[tokio::test]
async fn each_process_free_floor_path_evicts_during_overlap() {
    let dir = TestDir::under(std::env::temp_dir(), "tsoverlap-floor");
    let volume = Arc::new(FakeDisk::new());
    volume.set_space(1000 * MIB, 500 * MIB);
    let clock = || Arc::new(ManualClock::new());
    let old = pass_on(dir.path(), 100 * MIB, clock(), volume.clone()).await;
    let new = pass_on(dir.path(), 100 * MIB, clock(), volume.clone()).await;
    assert!(old.is_evictor() && !new.is_evictor());

    let closed = used_at(&old, "cas/o0", 20, 1_000);
    let _ = used_at(&old, "cas/o1", 30, 2_000);
    assert!(old.pass().is_some(), "the cells are committed");
    let in_use = old.store().entry(&pack("cas/o1")).unwrap();
    assert_eq!(old.store().drop_unused(), 1, "cas/o0 is closed");
    let _ = used_at(&old, "cas/o2", 30, 1_500);
    let theirs = [
        used_at(&new, "cas/n0", 40, 1_000),
        used_at(&new, "cas/n1", 40, 2_000),
    ];
    for stack in [&old, &new] {
        assert!(stack.store().limits().begin_overlap().is_some());
        assert_eq!(
            bytes(stack).1,
            100 * MIB,
            "the volume's bytes are not split"
        );
    }
    let (o, n) = (bytes(&old).0, bytes(&new).0);
    assert!(o < 90 * MIB && n < 90 * MIB, "{o} {n}");
    assert!(o + n > 100 * MIB, "together past the budget: {o} {n}");
    assert!(old.pass().is_some());
    assert!(new.pass().is_none(), "not the evictor");
    assert!(
        old.take_steps().is_empty(),
        "nothing goes with the floor free"
    );
    assert!(closed.exists());

    // The floor is 100 MiB, 10 percent of the volume: 10 MiB lacking.
    volume.set_space(1000 * MIB, 90 * MIB);
    assert!(new.pass().is_none());
    assert!(
        !closed.exists(),
        "the successor removed the entry no process has open"
    );
    assert!(open(&old, "cas/o1") && open(&old, "cas/o2"));
    let report = old.pass().unwrap();
    assert_eq!(
        old.take_steps(),
        [TakeLock, CommitNow, RemoveClosed, Evict],
        "the evictor sheds through its lowered budget"
    );
    assert!(report.entries_removed >= 1);
    assert!(!open(&old, "cas/o2"), "the least recently used entry goes");
    assert!(open(&old, "cas/o1"), "the more recently used entry stays");
    assert!(open(&new, "cas/n0") && open(&new, "cas/n1"));
    for data in &theirs {
        assert!(data.exists(), "the successor's open entries are kept");
    }
    assert!(in_use.path(FileKind::Data).exists());
    drop(in_use);
}
