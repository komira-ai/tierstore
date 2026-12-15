//! The sweep of the cache's bytes when held groups fill it past the low mark (section 5a.5 of
//! `docs/design/resource-budgets.md`, step H6): the sweep from 90% and the room made inline let
//! go of the unheld cells only, down to what the holds keep, and let go of no held group; once
//! only held groups are left above the low mark the sweep reports `cache_disk` stuck
//! (`tierstore_resource_sweep_stuck`), pass after pass, until a holder ends; a new
//! job's hold is refused with the numbers, or waits in the queue of the cache's bytes and is
//! refused with them when it gives up.
//!
//! The holds can pass the low mark only when the budget falls under them (the holds are admitted
//! against the low mark of the budget they are taken under): here the local cache beside the read
//! path grows on the budget the two share, from 120 MiB of the read path's to 100 MiB. The
//! evictor's clock is injected and its volume is a fake with room to spare; no loop runs a pass by
//! itself.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use tierstore_fetch_api::entry::{Entry as _, EntryError, EntrySpec, EntryStore as _};
use tierstore_fetch_api::ids::{HolderId, PackId};
use tierstore_limits::Resource::CacheDisk;
use tierstore_limits::{Charge, Refusal, Row, Why};
use tierstore_testkit::dir::TestDir;

use super::pass::Step::{self, CommitNow, Evict, RemoveClosed, TakeLock};
use super::stack::{self, Held, Stack};
use super::stack_tests::{holding, parts, written};
use super::testing::{MIB, generation, pack_id};
use crate::server::local_cache::testing::until;

/// The steps of one eviction the manager has the evictor make, in their order.
const SHED: [Step; 4] = [TakeLock, CommitNow, RemoveClosed, Evict];

/// The holder of the job whose tree holds the groups.
const HOLDER: HolderId = HolderId(7);

/// The holder of a job that comes once the cache is full of held groups.
const NEXT: HolderId = HolderId(8);

/// The budget of the read path while the local cache beside it holds nothing.
const FULL: u64 = 120 * MIB;

/// What the local cache beside comes to hold: the budget of the read path falls to 100 MiB.
const BESIDE: u64 = 20 * MIB;

/// The cells of the held pack: 85 MiB, its six groups (five of 16 cells and one of 5), all held.
const HELD_CELLS: u32 = 85;

/// The cells of the pack no holder holds.
const FREE_CELLS: u32 = 10;

/// The line of `/metricz` that says the sweep of the cache's bytes backs off.
pub(super) const STUCK_LINE: &str = "tierstore_resource_sweep_stuck{resource=\"cache_disk\"} 1\n";

/// The pack of `key`.
fn pack(key: &str) -> PackId {
    pack_id(key, generation(1))
}

/// The row of the cache's bytes on the manager of `stack`.
fn row(stack: &Stack) -> Row {
    stack.store().limits().row(CacheDisk)
}

/// Whether the entry of `key` is open in the store of `stack`.
fn open(stack: &Stack, key: &str) -> bool {
    stack.store().packs().contains(&pack(key))
}

/// The steps of `n` evictions, one after the other.
pub(super) fn shed_times(n: usize) -> Vec<Step> {
    SHED.repeat(n)
}

/// A read path at `dir/new` sharing a budget of [`FULL`] with a local cache beside it that holds
/// what `beside` says, on a volume of 1 TiB that is half free, past its first take of the lock.
pub(super) async fn shared(dir: &Path, beside: &Arc<AtomicU64>) -> Stack {
    let (root, legacy) = (dir.join("new"), dir.join("cache"));
    let mut stack_parts = parts(&root, FULL, &legacy, &holding(&[]));
    let held: Held = {
        let beside = beside.clone();
        Arc::new(move || beside.load(Ordering::SeqCst))
    };
    stack_parts.beside = Some(held);
    let stack = stack::start(stack_parts).unwrap();
    stack.first_take().await;
    stack
}

/// Asserts that every cell of the held pack is still counted and every one of its groups held.
fn held_whole(stack: &Stack) {
    let entry = stack.store().entry(&pack("cas/held")).unwrap();
    assert!((0..6).all(|group| entry.group_held(group)));
    let info = stack.store().entries();
    let held = info
        .iter()
        .find(|info| info.pack == pack("cas/held"))
        .unwrap();
    assert_eq!(held.counts.used(), u64::from(HELD_CELLS));
    assert_eq!(held.counts.present, HELD_CELLS);
}

/// A cache of 95 MiB under a budget of 120 MiB: the pack `cas/held`, its 85 MiB held whole by
/// [`HOLDER`] (admitted under the low mark of 120 MiB, 96 MiB), and the pack `cas/free` of
/// 10 MiB no holder holds, least recently used. No pass has run since the first take of the lock.
async fn ninety_five_of_a_hundred(dir: &Path) -> (Stack, Arc<AtomicU64>) {
    let beside = Arc::new(AtomicU64::new(0));
    let stack = shared(dir, &beside).await;
    let _ = written(&stack, "cas/held", HELD_CELLS);
    let _ = written(&stack, "cas/free", FREE_CELLS);
    stack
        .store()
        .entry(&pack("cas/free"))
        .unwrap()
        .touch(1_000, 0);
    stack
        .store()
        .entry(&pack("cas/held"))
        .unwrap()
        .touch(2_000, 0);
    let spec = EntrySpec {
        pack: pack("cas/held"),
        size: u64::from(HELD_CELLS) * MIB,
    };
    let groups = [0, 1, 2, 3, 4, 5];
    assert_eq!(
        stack.store().hold_groups(HOLDER, &spec, &groups).unwrap(),
        6
    );
    assert_eq!(row(&stack).in_use, 85 * MIB);
    (stack, beside)
}

/// The cache of [`ninety_five_of_a_hundred`] once the local cache beside it holds [`BESIDE`]:
/// the budget is 100 MiB, the cache at 95 percent of it with held groups making 85; two passes
/// have run, the first letting go of the unheld pack, the second finding only held groups left.
async fn stuck_at_85(dir: &Path) -> Stack {
    let (stack, beside) = ninety_five_of_a_hundred(dir).await;
    beside.store(BESIDE, Ordering::SeqCst);
    let _ = stack.pass().unwrap();
    let _ = stack.pass().unwrap();
    assert!(row(&stack).sweep_stuck);
    let _ = stack.take_steps();
    stack
}

/// Asserts that a cache at 95 percent of its budget with held groups making 85 percent is let go
/// of down to the held amount and no further: the first pass removes the unheld pack (10 MiB) and
/// punches no cell of a held group, though the cache is still 5 percent above the low mark, and
/// is not stuck (it let go of something); the second pass asks the evictor once, which lets go of
/// nothing, and reports the cache's bytes stuck, on the row and on `/metricz`; the third (each
/// pass sets the budget again, so the sweep looks once more) asks once, lets go of nothing, and
/// leaves the cache stuck. Catches a sweep that punches held groups to reach the low mark, and one
/// that never reports stuck because the evictor's own measure of what cannot go ends the back-off
/// of the pass that measures it.
#[tokio::test]
async fn at_95_percent_with_85_held_the_sweep_lets_go_of_the_unheld_only_and_reports_stuck() {
    let dir = TestDir::under(std::env::temp_dir(), "tsheld-sweep-95");
    let (stack, beside) = ninety_five_of_a_hundred(dir.path()).await;
    beside.store(BESIDE, Ordering::SeqCst);
    let report = stack.pass().unwrap();
    assert_eq!(row(&stack).budget, 100 * MIB);
    assert_eq!(stack.take_steps(), shed_times(2));
    assert!(!open(&stack, "cas/free"), "unheld: let go of");
    assert_eq!(report.cells_punched, 0);
    held_whole(&stack);
    assert_eq!(row(&stack).in_use, 85 * MIB);
    assert!(!row(&stack).sweep_stuck, "the pass let go of 10 MiB");

    let report = stack.pass().unwrap();
    assert_eq!(stack.take_steps(), shed_times(1));
    assert_eq!((report.entries_removed, report.cells_punched), (0, 0));
    held_whole(&stack);
    assert!(row(&stack).sweep_stuck);
    let metricz = stack.store().limits().render();
    assert!(metricz.contains(STUCK_LINE), "{metricz}");

    let report = stack.pass().unwrap();
    assert_eq!(stack.take_steps(), shed_times(1));
    assert_eq!((report.entries_removed, report.cells_punched), (0, 0));
    held_whole(&stack);
    assert!(row(&stack).sweep_stuck);
}

/// Asserts that with only held groups left above the low mark, room asked inline (for 16 MiB of
/// the cache's bytes) runs one eviction that lets go of no held group, finds nothing left, and
/// leaves the cache stuck; that a new job's hold of 16 MiB is refused at once with the numbers
/// (the held limit, 80 percent of 100 MiB, all that is held, the 85 MiB held, what it needed);
/// and that a job admitted through the queue waits in it, holding nothing, and is refused with the
/// same numbers when it gives up. Catches room made by punching held groups, a hold admitted past
/// the held limit, and a refusal without the numbers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_only_held_groups_left_room_frees_none_and_a_new_job_is_refused_with_the_numbers() {
    let dir = TestDir::under(std::env::temp_dir(), "tsheld-sweep-room");
    let stack = stuck_at_85(dir.path()).await;
    let limits = stack.store().limits().clone();

    let room = limits.make_room(&Charge::of(CacheDisk, 16 * MIB));
    assert!(room.nothing_left);
    assert_eq!(room.freed.get(CacheDisk), 0);
    assert_eq!(stack.take_steps(), shed_times(1));
    held_whole(&stack);
    assert!(row(&stack).sweep_stuck);

    // What the account holds is the cells of the held pack and its holds, however it counts the
    // two together: read, not assumed.
    let held = row(&stack).held;
    let want = |why| Refusal {
        resource: CacheDisk,
        budget: 80 * MIB,
        held,
        needed: 16 * MIB,
        in_use: 85 * MIB,
        why,
    };
    let spec = EntrySpec {
        pack: pack("cas/next"),
        size: 16 * MIB,
    };
    match stack.store().hold_groups(NEXT, &spec, &[0]) {
        Err(EntryError::Budget {
            pack: refused,
            refusal,
        }) => {
            assert_eq!(refused, pack("cas/next"));
            assert_eq!(*refusal, want(Why::Full));
            assert_eq!(
                refusal.to_string(),
                format!(
                    "cache_disk: budget {}, held {} ({} in use), needed {}: every item that \
                     holds it is in use",
                    80 * MIB,
                    held,
                    85 * MIB,
                    16 * MIB
                )
            );
        }
        other => panic!("a hold past the held limit: {other:?}"),
    }

    let (give_up, gave_up) = tokio::sync::oneshot::channel::<()>();
    let job = tokio::spawn({
        let limits = limits.clone();
        async move {
            let gave_up = async move {
                let _ = gave_up.await;
            };
            limits
                .admit(&Charge::of(CacheDisk, 16 * MIB), gave_up)
                .await
        }
    });
    until("the job joined the queue of the cache's bytes", || {
        row(&stack).waits == 1
    })
    .await;
    assert!(!job.is_finished());
    assert_eq!(
        row(&stack).in_use,
        85 * MIB,
        "the waiting job holds nothing"
    );
    give_up.send(()).unwrap();
    let refused = job.await.unwrap().unwrap_err();
    assert_eq!(refused, want(Why::WaitedOut));
    held_whole(&stack);
}

/// Asserts that the end of the holder ends the back-off at once, and the next pass lets go of
/// the pack it held, least recently used and unheld now, down to the low mark. Catches a cache
/// left stuck after its holds ended (it would stay full until something else changed it).
#[tokio::test]
async fn the_end_of_the_holder_ends_the_back_off_and_its_groups_go() {
    let dir = TestDir::under(std::env::temp_dir(), "tsheld-sweep-end");
    let stack = stuck_at_85(dir.path()).await;
    assert_eq!(stack.store().drop_holder(HOLDER), 1);
    assert!(!row(&stack).sweep_stuck);
    assert_eq!(row(&stack).held, 85 * MIB);
    let report = stack.pass().unwrap();
    assert_eq!(stack.take_steps(), shed_times(1));
    assert_eq!(report.entries_removed, 1);
    assert!(!open(&stack, "cas/held"));
    assert_eq!(row(&stack).held, 0);
    assert!(!row(&stack).sweep_stuck);
}
