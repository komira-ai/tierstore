//! The entries of `packs-v2/` that no process has open and whose pack a holder holds by name
//! (section 5a.5 of `docs/design/resource-budgets.md`): each caller of
//! `InProcStore::remove_closed` passes over such an entry and removes the next one instead,
//! because the removal itself checks the holds: the evictor's shedder (`pass.rs`), the take
//! of the evictor lock by a stack that was not the evictor (`take_lock`), and the room a stack
//! without the lock makes for the free floor (`Leftovers::bytes`). Once the holder ends, the entry
//! goes like any other.
//!
//! Catches: a let-go of the read path that deletes the files of a pack a running job will read
//! because no process has it open (after a restart or a hand-over, or once a let-go closed it).

use std::path::{Path, PathBuf};

use tierstore_fetch_api::entry::{EntrySpec, EntryStore as _};
use tierstore_fetch_api::ids::HolderId;
use tierstore_journal::FileKind;
use tierstore_testkit::dir::TestDir;

use super::stack::{self, Stack};
use super::stack_tests::{closed, disk, holding, parts};
use super::testing::{MIB, generation, pack_id};

/// The holder of these tests.
const HOLDER: HolderId = HolderId(1);

/// The spec of the entry of 1 MiB of `key` that [`closed`] makes.
fn spec_of(key: &str) -> EntrySpec {
    EntrySpec {
        pack: pack_id(key, generation(1)),
        size: MIB,
    }
}

/// Two entries of 1 MiB in the store of `stack` that no process has open, `cas/a` the older and
/// held by name, `cas/b` the newer: their data files.
fn older_held(stack: &Stack) -> (PathBuf, PathBuf) {
    let older = closed(stack, "cas/a", 1, 10);
    let newer = closed(stack, "cas/b", 1, 20);
    assert_eq!(
        stack
            .store()
            .hold_groups(HOLDER, &spec_of("cas/a"), &[0])
            .unwrap(),
        1
    );
    assert!(stack.store().packs().is_empty(), "the hold opens nothing");
    (older, newer)
}

/// Makes an entry of `mib` MiB of `key` in the store of `stack` that no process has open, and
/// returns its data file. The data is written whole while the entry is open, so the let-go counts
/// the entry closed by the blocks of its data, journal and snapshot. ([`closed`] writes the data
/// after the let-go, so its entry is counted by its journal and snapshot alone.)
fn closed_whole(stack: &Stack, key: &str, mib: u64) -> PathBuf {
    let spec = EntrySpec {
        pack: pack_id(key, generation(1)),
        size: mib * MIB,
    };
    let entry = stack.store().open(&spec).unwrap();
    let data = stack
        .store()
        .entry(&spec.pack)
        .unwrap()
        .path(FileKind::Data);
    std::fs::write(&data, vec![1_u8; usize::try_from(mib * MIB).unwrap()]).unwrap();
    drop(entry);
    assert_eq!(stack.store().let_go_unused_past(0, usize::MAX).unwrap(), 1);
    data
}

/// Whether the entry whose data file is `data` has a file left.
fn kept(data: &Path) -> bool {
    data.exists()
}

/// Asserts that the pass of the evictor, 1 MiB short of the floor, passes over the older entry,
/// which a holder holds by name, and removes the newer one for the room; once the holder ends,
/// the next pass removes the older one.
#[tokio::test]
async fn the_pass_of_the_evictor_keeps_an_entry_held_by_name() {
    let dir = TestDir::under(std::env::temp_dir(), "held-closed-pass");
    let (root, legacy) = (dir.path().join("new"), dir.path().join("cache"));
    let space = disk(100 * MIB, 10 * MIB);
    let mut stack_parts = parts(&root, 64 * MIB, &legacy, &holding(&[]));
    stack_parts.disk = space.clone();
    let stack = stack::start(stack_parts).unwrap();
    stack.first_take().await;
    assert!(stack.is_evictor());
    let (older, newer) = older_held(&stack);
    space.set_space(100 * MIB, 9 * MIB);
    assert!(stack.pass().is_some());
    assert!(kept(&older), "held by name");
    assert!(!kept(&newer), "the next gives the room");
    assert_eq!(stack.store().drop_holder(HOLDER), 1);
    assert!(stack.pass().is_some());
    assert!(!kept(&older), "removed once its holder ended");
}

/// Asserts that a stack that takes the evictor lock when the process that held it is gone passes
/// over the entry held by name in the removal of its take and of its first pass, and removes the
/// newer one for what the floor lacks.
#[tokio::test]
async fn the_take_of_the_evictor_lock_keeps_an_entry_held_by_name() {
    let dir = TestDir::under(std::env::temp_dir(), "held-closed-take");
    let (root, legacy) = (dir.path().join("new"), dir.path().join("cache"));
    let upstream = holding(&[]);
    let first = stack::start(parts(&root, 64 * MIB, &legacy, &upstream)).unwrap();
    first.first_take().await;
    let space = disk(100 * MIB, 10 * MIB);
    let mut second_parts = parts(&root, 64 * MIB, &legacy, &upstream);
    second_parts.disk = space.clone();
    let second = stack::start(second_parts).unwrap();
    second.first_take().await;
    assert!(!second.is_evictor());
    let (older, newer) = older_held(&second);
    space.set_space(100 * MIB, 9 * MIB);
    drop(first);
    assert!(second.pass().is_some(), "the lock is taken");
    assert!(second.is_evictor());
    assert!(kept(&older), "held by name");
    assert!(!kept(&newer), "the next gives the room");
}

/// Asserts that a stack without the evictor lock, short of its floor, makes room from the entries
/// no process has open past the one held by name: it removes the newer and keeps the held older.
#[tokio::test]
async fn the_room_of_a_stack_without_the_lock_keeps_an_entry_held_by_name() {
    let dir = TestDir::under(std::env::temp_dir(), "held-closed-room");
    let (root, legacy) = (dir.path().join("new"), dir.path().join("cache"));
    let upstream = holding(&[]);
    let first = stack::start(parts(&root, 64 * MIB, &legacy, &upstream)).unwrap();
    first.first_take().await;
    assert!(first.is_evictor());
    let space = disk(100 * MIB, 10 * MIB);
    let mut second_parts = parts(&root, 64 * MIB, &legacy, &upstream);
    second_parts.disk = space.clone();
    let second = stack::start(second_parts).unwrap();
    second.first_take().await;
    let (older, newer) = older_held(&second);
    space.set_space(100 * MIB, 9 * MIB);
    assert!(second.pass().is_none(), "not the evictor");
    assert!(kept(&older), "held by name");
    assert!(!kept(&newer), "the next gives the room");
    drop(first);
}

/// Asserts that the closed entries a pass does not need to remove lower nothing of the held
/// limit: under its target, the pass leaves them, and holds up to the low mark (80% of the cache's
/// budget, less the 1 MiB group already held) are admitted, and one byte more is not.
///
/// Catches: every closed entry left after a pass counted as what cannot go, so a cache that keeps
/// many entries no one holds refuses every mount.
#[tokio::test]
async fn closed_entries_a_pass_leaves_lower_nothing_of_the_held_limit() {
    use tierstore_limits::{Charge, Resource::CacheDisk};
    let dir = TestDir::under(std::env::temp_dir(), "held-closed-limit");
    let (root, legacy) = (dir.path().join("new"), dir.path().join("cache"));
    let mut stack_parts = parts(&root, 64 * MIB, &legacy, &holding(&[]));
    stack_parts.disk = disk(100 * MIB, 10 * MIB);
    let stack = stack::start(stack_parts).unwrap();
    let (older, newer) = older_held(&stack);
    assert!(stack.pass().is_some());
    assert!(
        kept(&older) && kept(&newer),
        "under its target, the pass removes nothing"
    );
    let limits = stack.store().limits();
    let low = limits.row(CacheDisk).budget * 800 / 1000;
    let over = limits.try_reserve(&Charge::of(CacheDisk, low - MIB + 1));
    assert!(over.is_err(), "{over:?}");
    let all = limits.try_reserve(&Charge::of(CacheDisk, low - MIB));
    assert!(all.is_ok(), "{all:?}");
}

/// Asserts that what a pass wants and cannot remove lowers the held limit by that much: the one
/// closed entry, its 17 MiB of data written before the let-go, is counted closed by the blocks its
/// files take (the data, its journal and its snapshot: at least 17 MiB) in a cache of 16 MiB, and a
/// holder holds it by name (its second group, its last MiB), so the account holds the closed bytes
/// alone (the held MiB is among the entry's files, counted once) with the MiB in use; the pass,
/// past the high mark, wants removed what the cache's bytes are past the low mark (80% of the
/// budget; the bytes are the closed bytes, no held group missing), removes none of it,
/// and measures all of it as what cannot go; holds are then admitted up to the low mark less those
/// bytes and less the group held, a byte more refused with those numbers. Once the holder ends,
/// the next pass removes the entry and the whole low mark is admitted again.
///
/// Catches: a pass that measures nothing that cannot go, so holds are admitted past what the
/// cache can let go of, and a measure that stays once the entry can go.
#[tokio::test]
async fn what_a_pass_cannot_remove_lowers_the_held_limit_until_it_can() {
    use tierstore_limits::{Charge, Over, Resource::CacheDisk};
    let dir = TestDir::under(std::env::temp_dir(), "held-closed-stuck");
    let (root, legacy) = (dir.path().join("new"), dir.path().join("cache"));
    let budget = 16 * MIB;
    let stack = stack::start(parts(&root, budget, &legacy, &holding(&[]))).unwrap();
    let older = closed_whole(&stack, "cas/a", 17);
    let closed_bytes = stack.store().closed_bytes();
    assert!(
        closed_bytes >= 17 * MIB,
        "counted by the blocks of its data, journal and snapshot: {closed_bytes}"
    );
    let spec = EntrySpec {
        pack: pack_id("cas/a", generation(1)),
        size: 17 * MIB,
    };
    assert_eq!(stack.store().hold_groups(HOLDER, &spec, &[1]).unwrap(), 1);
    let limits = stack.store().limits();
    let in_use = limits.row(CacheDisk).in_use;
    assert_eq!(
        in_use, MIB,
        "the group held, the entry's last MiB, is in use"
    );
    assert_eq!(
        limits.row(CacheDisk).held,
        closed_bytes,
        "the held MiB is among the entry's files: counted once"
    );
    assert!(stack.pass().is_some());
    assert!(kept(&older), "held by name");
    assert_eq!(
        stack.store().closed_bytes(),
        closed_bytes,
        "nothing removed"
    );

    // What the pass wanted removed: what the bytes (the closed bytes alone: the account, no held
    // group missing) were past the low mark, no entry open.
    let row = limits.row(CacheDisk);
    assert_eq!(row.budget, budget);
    let low = row.budget * 800 / 1000;
    let stuck = closed_bytes.checked_sub(low).unwrap();
    assert!(
        stuck >= 4 * MIB,
        "17 MiB and more past 80% of 16 MiB: {stuck}"
    );
    let lowered = low.checked_sub(stuck).unwrap();
    let all = lowered.checked_sub(in_use).unwrap();
    let over = limits
        .try_reserve(&Charge::of(CacheDisk, all + 1))
        .unwrap_err();
    let want = Over {
        resource: CacheDisk,
        budget: lowered,
        held: row.held,
        needed: all + 1,
        in_use,
    };
    assert_eq!(over, want);
    drop(limits.try_reserve(&Charge::of(CacheDisk, all)).unwrap());

    assert_eq!(stack.store().drop_holder(HOLDER), 1);
    assert!(stack.pass().is_some());
    assert!(!kept(&older), "removed once its holder ended");
    assert_eq!(stack.store().closed_bytes(), 0);
    assert!(limits.try_reserve(&Charge::of(CacheDisk, low + 1)).is_err());
    drop(limits.try_reserve(&Charge::of(CacheDisk, low)).unwrap());
}

/// Asserts that what cannot go is said to be nothing again by the first pass that has nothing to
/// let go of: the file system 2 MiB short of its floor lowers the budget of a 64 MiB cache to
/// its bytes less 2 MiB (the one closed entry of 17 MiB, its last MiB held by name and among its
/// files: the account), which the account passes by more than 10 percent, so the pass wants some
/// of the entry removed, cannot, and lowers the held limit under the low mark of that budget; once
/// the file system has its floor again, the budget is 64 MiB, the entry is under its high mark,
/// the pass lets go of nothing, and holds are admitted up to the
/// whole low mark (80% of 64 MiB) again.
///
/// Catches: a measure of what cannot go that only a pass that lets go of something can change,
/// so an entry stuck once lowers the held limit until the cache is next past its high mark.
#[tokio::test]
async fn what_cannot_go_is_nothing_again_after_a_pass_with_nothing_to_let_go() {
    use tierstore_limits::{Charge, Resource::CacheDisk};
    let dir = TestDir::under(std::env::temp_dir(), "held-closed-reset");
    let (root, legacy) = (dir.path().join("new"), dir.path().join("cache"));
    let space = disk(1000 * MIB, 500 * MIB);
    let mut stack_parts = parts(&root, 64 * MIB, &legacy, &holding(&[]));
    stack_parts.disk = space.clone();
    let stack = stack::start(stack_parts).unwrap();
    let older = closed_whole(&stack, "cas/a", 17);
    let spec = EntrySpec {
        pack: pack_id("cas/a", generation(1)),
        size: 17 * MIB,
    };
    assert_eq!(stack.store().hold_groups(HOLDER, &spec, &[1]).unwrap(), 1);
    let limits = stack.store().limits();
    let all = Charge::of(CacheDisk, 64 * MIB);

    let bytes = stack.store().closed_bytes();
    assert_eq!(
        limits.row(CacheDisk).held,
        bytes,
        "the bytes, the held MiB among them counted once"
    );
    space.set_space(1000 * MIB, 98 * MIB);
    assert!(stack.pass().is_some());
    assert!(kept(&older), "held by name");
    let budget = limits.row(CacheDisk).budget;
    assert_eq!(budget, bytes - 2 * MIB);
    let lowered = limits.try_reserve(&all).unwrap_err().budget;
    assert!(lowered < budget * 800 / 1000, "{lowered} of {budget}");

    space.set_space(1000 * MIB, 500 * MIB);
    assert!(stack.pass().is_some());
    assert!(kept(&older), "nothing to let go of");
    assert_eq!(limits.row(CacheDisk).budget, 64 * MIB);
    let low = 64 * MIB * 800 / 1000;
    assert_eq!(limits.try_reserve(&all).unwrap_err().budget, low);
    assert_eq!(stack.store().drop_holder(HOLDER), 1);
}

/// Asserts that a pass that can remove nothing of the one closed entry, held by name, past the
/// high mark reports the cache's bytes stuck, having asked the evictor once, and lowers the held
/// limit by what cannot go; that the passes after it, each asking the evictor once more, stay
/// stuck and keep the held limit lowered, since nothing changed; and that once the holder ends,
/// the next pass removes the entry and is stuck no more.
///
/// Catches: a sweep never reported stuck because the evictor's measure of what cannot go, the same
/// at each pass, ends the back-off of the pass that measures it.
#[tokio::test]
async fn a_closed_entry_held_by_name_keeps_the_sweep_stuck_pass_after_pass_until_its_holder_ends() {
    use super::pass::Step::{CommitNow, Evict, RemoveClosed, TakeLock};
    use tierstore_limits::{Charge, Resource::CacheDisk};
    let dir = TestDir::under(std::env::temp_dir(), "held-closed-backs-off");
    let (root, legacy) = (dir.path().join("new"), dir.path().join("cache"));
    let stack = stack::start(parts(&root, 16 * MIB, &legacy, &holding(&[]))).unwrap();
    stack.first_take().await;
    let older = closed_whole(&stack, "cas/a", 17);
    let spec = EntrySpec {
        pack: pack_id("cas/a", generation(1)),
        size: 17 * MIB,
    };
    assert_eq!(stack.store().hold_groups(HOLDER, &spec, &[1]).unwrap(), 1);
    let limits = stack.store().limits();
    let all = Charge::of(CacheDisk, 16 * MIB);
    let low = 16 * MIB * 800 / 1000;
    let _ = stack.take_steps();

    assert!(stack.pass().is_some());
    assert_eq!(
        stack.take_steps(),
        [TakeLock, CommitNow, RemoveClosed, Evict]
    );
    assert!(kept(&older), "held by name");
    assert!(limits.row(CacheDisk).sweep_stuck);
    let lowered = limits.try_reserve(&all).unwrap_err().budget;
    assert!(lowered < low, "{lowered} of {low}");

    for _ in 0..2 {
        assert!(stack.pass().is_some());
        assert_eq!(
            stack.take_steps(),
            [TakeLock, CommitNow, RemoveClosed, Evict]
        );
        assert!(limits.row(CacheDisk).sweep_stuck);
        assert_eq!(limits.try_reserve(&all).unwrap_err().budget, lowered);
    }

    assert_eq!(stack.store().drop_holder(HOLDER), 1);
    assert!(stack.pass().is_some());
    assert!(!kept(&older), "removed once its holder ended");
    assert!(!limits.row(CacheDisk).sweep_stuck);
    assert_eq!(limits.try_reserve(&all).unwrap_err().budget, low);
}
