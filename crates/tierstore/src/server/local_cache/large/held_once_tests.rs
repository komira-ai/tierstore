//! A held group counted once on the cache's bytes (section 5a.4 of
//! `docs/design/resource-budgets.md`, step H7): what the account of `cache_disk` holds is what is
//! on disk (the cells of the open entries and the files of the closed ones) plus the bytes of the
//! held groups not present yet, so a held group whose cells are on disk counts once, by its
//! cells, and one not fetched yet counts by its size. Held is never below in use (the held
//! groups, each at its size).
//!
//! The evictor's clock is injected and its volume is a fake with room to spare; no loop runs a
//! pass by itself.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use tierstore_fetch_api::entry::{Entry as _, EntryError, EntrySpec, EntryStore as _};
use tierstore_fetch_api::ids::{CellRun, HolderId, PackId};
use tierstore_limits::Resource::CacheDisk;
use tierstore_limits::{Charge, Refusal, Row, Why};
use tierstore_testkit::dir::TestDir;

use super::held_sweep_tests::{STUCK_LINE, shared, shed_times};
use super::stack::{self, Stack};
use super::stack_tests::{holding, parts, written};
use super::testing::{MIB, generation, pack_id};

/// The holder of the job whose tree holds the groups.
const HOLDER: HolderId = HolderId(7);

/// The holder of a job that comes once the cache holds the first job's groups.
const NEXT: HolderId = HolderId(8);

/// The pack of `key`.
fn pack(key: &str) -> PackId {
    pack_id(key, generation(1))
}

/// The spec of the pack of `key`, of `mib` MiB.
fn spec(key: &str, mib: u64) -> EntrySpec {
    EntrySpec {
        pack: pack(key),
        size: mib * MIB,
    }
}

/// The row of the cache's bytes on the manager of `stack`.
fn row(stack: &Stack) -> Row {
    stack.store().limits().row(CacheDisk)
}

/// Opens the pack `key` of `cells` cells in the store of `stack` and publishes the cells of
/// `runs` (each its first cell and its count), as fills do. Nothing holds the entry or uses it
/// once this returns.
fn published(stack: &Stack, key: &str, cells: u32, runs: &[(u32, u32)]) {
    let spec = spec(key, u64::from(cells));
    let _ = stack.store().open(&spec).unwrap();
    let entry = stack.store().entry(&spec.pack).unwrap();
    for &(first, count) in runs {
        for cell in entry.claim(CellRun { first, count }) {
            entry.publish(cell, &vec![7; MIB as usize]).unwrap();
        }
    }
}

/// The bytes on disk of the store of `stack`: the cells of its open entries that count as use,
/// each a whole cell, and the files of its closed entries.
fn on_disk(stack: &Stack) -> u64 {
    let cells: u64 = stack
        .store()
        .entries()
        .iter()
        .map(|info| info.counts.used())
        .sum();
    cells * MIB + stack.store().closed_bytes()
}

/// A read path at `dir/new` with a budget of 100 MiB, past its first take of the lock.
async fn hundred(dir: &Path) -> Stack {
    let (root, legacy) = (dir.join("new"), dir.join("cache"));
    let stack = stack::start(parts(&root, 100 * MIB, &legacy, &holding(&[]))).unwrap();
    stack.first_take().await;
    stack
}

/// Asserts that a cache at 60 percent of its budget whose every group is held and present reads
/// 60 percent, not 120: the account holds the 60 MiB of cells once, its holds the same 60 MiB in
/// use; a pass does not sweep (no step of the evictor, the sweep not stuck, nothing let go of);
/// and a new job that fits under the low mark is admitted: its hold of a 16 MiB group not
/// present yet adds its 16 MiB, and a reservation of 4 MiB more, which brings the account to
/// 80 MiB, is admitted with no room asked of the evictor.
///
/// Catches a held group counted twice, by its cells and by its hold, which reads a cache at 60
/// percent as 120, starts the sweep from 90 percent and reports it stuck while the disk has room.
#[tokio::test]
async fn a_cache_at_60_percent_held_and_present_reads_60_and_is_not_swept() {
    let dir = TestDir::under(std::env::temp_dir(), "tsheld-once-60");
    let stack = hundred(dir.path()).await;
    let _ = written(&stack, "cas/held", 60);
    // Four groups: three of 16 cells and the last of 12.
    let held = stack
        .store()
        .hold_groups(HOLDER, &spec("cas/held", 60), &[0, 1, 2, 3])
        .unwrap();
    assert_eq!(held, 4);
    let at_hold = row(&stack);
    assert_eq!((at_hold.held, at_hold.in_use), (60 * MIB, 60 * MIB));
    let _ = stack.take_steps();

    let report = stack.pass().unwrap();
    assert!(
        stack.take_steps().is_empty(),
        "no sweep under the high mark"
    );
    assert_eq!((report.entries_removed, report.cells_punched), (0, 0));
    let after = row(&stack);
    assert_eq!((after.held, after.in_use), (60 * MIB, 60 * MIB));
    assert!(!after.sweep_stuck);
    assert_eq!(on_disk(&stack), 60 * MIB);

    let next = stack
        .store()
        .hold_groups(NEXT, &spec("cas/next", 16), &[0])
        .unwrap();
    assert_eq!(next, 1);
    let both = row(&stack);
    assert_eq!(
        (both.held, both.in_use),
        (76 * MIB, 76 * MIB),
        "the new group, not present, counts by its size"
    );
    let more = stack
        .store()
        .limits()
        .reserve(&Charge::of(CacheDisk, 4 * MIB))
        .unwrap();
    assert!(
        stack.take_steps().is_empty(),
        "no room asked of the evictor"
    );
    assert_eq!(row(&stack).held, 80 * MIB);
    drop(more);

    let _ = stack.pass().unwrap();
    assert!(stack.take_steps().is_empty());
    assert!(!row(&stack).sweep_stuck);
    assert_eq!(row(&stack).held, 76 * MIB);
}

/// Asserts that a held group half present counts its present half by its cells and its missing
/// half by the hold: the pack of two groups has 8 of the 16 cells of group 0 and 4 of group 1 on
/// disk, and only group 0 is held, so the account holds the 12 MiB of cells and the 8 MiB of
/// group 0 still missing (20 MiB), with 16 MiB in use. Once the missing half is fetched and a pass
/// has run, the account holds the 20 MiB of cells and nothing more; once the holder ends, the
/// cells alone.
///
/// Catches the held group's present half counted twice (28 MiB), and the cells of a group that is
/// not held taken off what the hold counts.
#[tokio::test]
async fn a_held_group_half_present_counts_only_its_missing_half() {
    let dir = TestDir::under(std::env::temp_dir(), "tsheld-once-half");
    let stack = hundred(dir.path()).await;
    published(&stack, "cas/half", 32, &[(0, 8), (16, 4)]);
    assert_eq!(
        stack
            .store()
            .hold_groups(HOLDER, &spec("cas/half", 32), &[0])
            .unwrap(),
        1
    );
    let half = row(&stack);
    assert_eq!(on_disk(&stack), 12 * MIB);
    assert_eq!(
        (half.held, half.in_use),
        (20 * MIB, 16 * MIB),
        "12 MiB on disk and the 8 MiB of the held group not present yet"
    );

    published(&stack, "cas/half", 32, &[(8, 8)]);
    let _ = stack.pass().unwrap();
    let whole = row(&stack);
    assert_eq!(on_disk(&stack), 20 * MIB);
    assert_eq!((whole.held, whole.in_use), (20 * MIB, 16 * MIB));

    assert_eq!(stack.store().drop_holder(HOLDER), 1);
    let ended = row(&stack);
    assert_eq!((ended.held, ended.in_use), (20 * MIB, 0));
}

/// The budget of the read path while the local cache beside it holds nothing.
const FULL: u64 = 120 * MIB;

/// What the local cache beside comes to hold: the budget of the read path falls to 100 MiB.
const BESIDE: u64 = 20 * MIB;

/// Asserts that once only held groups remain above the low mark the sweep reports the cache's
/// bytes stuck, with numbers that add up to the bytes on disk plus the held bytes missing: a
/// pack of 96 MiB held whole (admitted under the low mark of 120 MiB, 96 MiB) with 75 of its cells
/// on disk, and a pack of 10 MiB no holder holds, least recently used; the local cache beside then
/// takes the budget to 100 MiB, with the account at 106 MiB (85 on disk, 21 missing). The first
/// pass lets go of the unheld pack and is not stuck; the second lets go of nothing and reports
/// stuck, on the row and on `/metricz`, the account at 96 MiB: the 75 MiB on disk and the 21 MiB
/// missing, as much as the holds in use. A new job's hold of 16 MiB is refused with those numbers.
/// Then 5 MiB more of the held pack arrive: a sweep outside a pass lets go of nothing and stays
/// stuck, and the next pass, which measures them present, still reads 96 MiB (80 on disk, 16
/// missing). Once the holder ends, the back-off ends and the account holds the 80 MiB of cells
/// alone.
///
/// Catches a sweep that reports stuck with a held amount of the cells plus every hold (171 MiB of
/// a disk holding 75), a refusal that prints it, and a fill measured within a sweep counted as a
/// let-go, which ends the back-off with nothing let go of.
#[tokio::test]
async fn only_held_groups_above_the_low_mark_report_stuck_with_disk_plus_missing() {
    let dir = TestDir::under(std::env::temp_dir(), "tsheld-once-stuck");
    let beside = Arc::new(AtomicU64::new(0));
    let stack = shared(dir.path(), &beside).await;
    assert_eq!(row(&stack).budget, FULL);
    published(&stack, "cas/held", 96, &[(0, 75)]);
    let _ = written(&stack, "cas/free", 10);
    let store = stack.store();
    store.entry(&pack("cas/free")).unwrap().touch(1_000, 0);
    store.entry(&pack("cas/held")).unwrap().touch(2_000, 0);
    let groups = [0, 1, 2, 3, 4, 5];
    assert_eq!(
        store
            .hold_groups(HOLDER, &spec("cas/held", 96), &groups)
            .unwrap(),
        6
    );
    let start = row(&stack);
    assert_eq!((start.held, start.in_use), (106 * MIB, 96 * MIB));
    let _ = stack.take_steps();

    beside.store(BESIDE, Ordering::SeqCst);
    let report = stack.pass().unwrap();
    assert_eq!(row(&stack).budget, 100 * MIB);
    assert_eq!(stack.take_steps(), shed_times(1));
    assert!(
        !store.packs().contains(&pack("cas/free")),
        "unheld: let go of"
    );
    assert_eq!(report.cells_punched, 0);
    assert!(!row(&stack).sweep_stuck, "the pass let go of 10 MiB");

    let _ = stack.pass().unwrap();
    let stuck = row(&stack);
    assert!(stuck.sweep_stuck);
    let metricz = store.limits().render();
    assert!(metricz.contains(STUCK_LINE), "{metricz}");
    let missing = 21 * MIB;
    assert_eq!(on_disk(&stack), 75 * MIB);
    assert_eq!(stuck.held, on_disk(&stack) + missing);
    assert_eq!((stuck.held, stuck.in_use), (96 * MIB, 96 * MIB));

    match store.hold_groups(NEXT, &spec("cas/next", 16), &[0]) {
        Err(EntryError::Budget {
            pack: refused,
            refusal,
        }) => {
            assert_eq!(refused, pack("cas/next"));
            let want = Refusal {
                resource: CacheDisk,
                budget: 80 * MIB,
                held: 96 * MIB,
                needed: 16 * MIB,
                in_use: 96 * MIB,
                why: Why::Full,
            };
            assert_eq!(*refusal, want);
            assert_eq!(
                refusal.to_string(),
                format!(
                    "cache_disk: budget {}, held {} ({} in use), needed {}: every item that \
                     holds it is in use",
                    80 * MIB,
                    96 * MIB,
                    96 * MIB,
                    16 * MIB
                )
            );
        }
        other => panic!("a hold past the held limit: {other:?}"),
    }

    // A fill into the held group between two passes: a sweep then, outside a pass, finds the
    // account past the low mark by the held groups alone, lets go of nothing, and stays stuck;
    // the next pass measures the fill as present, and the numbers add up again.
    published(&stack, "cas/held", 96, &[(75, 5)]);
    let _ = store.limits().sweep();
    assert!(row(&stack).sweep_stuck, "a fill is not a let-go");
    assert!(store.packs().contains(&pack("cas/held")));
    let _ = stack.pass().unwrap();
    let filled = row(&stack);
    assert!(filled.sweep_stuck);
    assert_eq!(on_disk(&stack), 80 * MIB);
    assert_eq!((filled.held, filled.in_use), (96 * MIB, 96 * MIB));

    assert_eq!(store.drop_holder(HOLDER), 1);
    let ended = row(&stack);
    assert!(!ended.sweep_stuck);
    assert_eq!((ended.held, ended.in_use), (80 * MIB, 0));
}
