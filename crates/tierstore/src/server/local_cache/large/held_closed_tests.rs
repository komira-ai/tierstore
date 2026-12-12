//! The entries of `packs-v2/` that no process has open and whose pack a holder holds by name
//! (section 5a.5 of `docs/design/resource-budgets.md`): each caller of
//! `InProcStore::remove_closed` passes over such an entry and removes the next one instead,
//! because the removal itself checks the holds: the pass of the evictor (`evict_for`), the take
//! of the evictor lock by a stack that was not the evictor (`take_lock`), and the room a stack
//! without the lock makes for the free floor (`Leftovers::bytes`). Once the holder ends, the entry
//! goes like any other.
//!
//! Catches: a let-go of the read path that deletes the files of a pack a running job will read
//! because no process has it open (after a restart or a hand-over, or once a let-go closed it).

use std::path::Path;

use tierstore_fetch_api::entry::{EntrySpec, EntryStore as _};
use tierstore_fetch_api::ids::HolderId;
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
fn older_held(stack: &Stack) -> (std::path::PathBuf, std::path::PathBuf) {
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
    let space = disk(100 * MIB, 10 * MIB);
    let mut second_parts = parts(&root, 64 * MIB, &legacy, &upstream);
    second_parts.disk = space.clone();
    let second = stack::start(second_parts).unwrap();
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
    assert!(first.is_evictor());
    let space = disk(100 * MIB, 10 * MIB);
    let mut second_parts = parts(&root, 64 * MIB, &legacy, &upstream);
    second_parts.disk = space.clone();
    let second = stack::start(second_parts).unwrap();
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
/// closed entry, 17 MiB in a cache of 16 MiB, is held by name (its second group, its last MiB), so
/// the pass removes nothing of the bytes past the budget it wants gone, and holds are admitted up
/// to the low mark (80% of the budget) less those bytes and less the group held, a byte more
/// refused with those numbers. Once
/// the holder ends, the next pass removes the entry and the whole low mark is admitted again.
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
    let older = closed(&stack, "cas/a", 17, 10);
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
    assert!(stack.pass().is_some());
    assert!(kept(&older), "held by name");

    let stuck = stack.store().closed_bytes() - budget;
    let row = limits.row(CacheDisk);
    let low = row.budget * 800 / 1000;
    assert_eq!(row.budget, budget);
    let all = low - stuck - in_use;
    let over = limits
        .try_reserve(&Charge::of(CacheDisk, all + 1))
        .unwrap_err();
    let want = Over {
        resource: CacheDisk,
        budget: low - stuck,
        held: row.held,
        needed: all + 1,
        in_use,
    };
    assert_eq!(over, want);
    drop(limits.try_reserve(&Charge::of(CacheDisk, all)).unwrap());

    assert_eq!(stack.store().drop_holder(HOLDER), 1);
    assert!(stack.pass().is_some());
    assert!(!kept(&older), "removed once its holder ended");
    assert!(limits.try_reserve(&Charge::of(CacheDisk, low + 1)).is_err());
    drop(limits.try_reserve(&Charge::of(CacheDisk, low)).unwrap());
}
