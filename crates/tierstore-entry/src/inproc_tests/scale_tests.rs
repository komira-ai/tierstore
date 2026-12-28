//! What the in-process store's operations cost with 20,000 real entries open, counted as
//! operations, never timed (`cost.rs`): the acquisitions of the lock of the map of entries, the
//! entries a sweep examines, the folds and the calls that sync, and the looks at file sizes made
//! with the map locked. Each step is a function named with its bound, run in order on one store:
//! the 20,000 entries hold 60,000 descriptors, which one test process holds once, not once per
//! test.
//!
//! Catches: an open of an open pack that takes the map's lock more than once; a mount, or a
//! drop of its holder, whose lock count grows with the entries open rather than with its own
//! packs; a sweep that examines more than its scan cap, that takes the lock more than a constant
//! number of times per entry it lets go, or that folds a journal or syncs; room made for an open
//! that folds or syncs on the opener's thread; a touch that takes the lock; and a drop of the
//! unused entries that looks at their files with the map locked, which stalls every open and read
//! of the store for 20,000 looks.

use std::sync::Arc;

use tierstore_fetch_api::entry::{Entry, EntryStore};
use tierstore_fetch_api::fake::MemCounters;
use tierstore_fetch_api::ids::HolderId;
use tierstore_fetch_api::page::CounterRegion;
use tierstore_journal::format::{JournalHeader, Snapshot};
use tierstore_journal::{CellSet, FileKind};
use tierstore_limits::Resource::{Descriptors, Memory};
use tierstore_limits::{Charge, INLINE_BATCH, Manager, Owner, SCAN_CAP};
use tierstore_testkit::files::raise_open_files;

use super::charge_tests::{charged, held};
use super::{BOOT, MIB, pack, scratch, spec};
use crate::inproc::cost::{Costs, costs};
use crate::inproc::kind::LET_GO_BATCH;
use crate::inproc::{FDS_PER_ENTRY, InProcStore, open_charge};
use crate::layout::entry_dir;

/// The entries the store holds open.
const N: u64 = 20_000;

/// The descriptor budget: the entries' descriptors are 60,000 of 66,000, above the sweep's high
/// mark (90%).
const BUDGET: u64 = 66_000;

/// The sweep's low mark of [`BUDGET`] (80%).
const LOW: u64 = BUDGET * 8 / 10;

/// The packs of the mount: the newest 1,000 entries.
const MOUNT_PACKS: u64 = 1_000;

/// The holder of the mount, and the owner of its pool.
const MOUNT: HolderId = HolderId(9);

/// The name of the `i`th pack.
fn name(i: u64) -> String {
    format!("p{i:05}")
}

/// What `step` counted on this thread, and what it returned.
fn counted<T>(step: impl FnOnce() -> T) -> (Costs, T) {
    let before = costs();
    let out = step();
    (costs().since(before), out)
}

/// Writes the files of the entry of the `i`th pack (1 MiB, one cell) in the store `s` as a clean
/// close in this boot leaves them: the data file at the pack's size, a snapshot of epoch 1 with no
/// cell, and a journal that is that epoch's header alone. Its open then replays nothing and syncs
/// only the directory once, where the open of an entry with no files makes them and syncs seven
/// times; the files are written with no sync, so that the store's 20,000 opens take seconds.
fn lay_out(s: &InProcStore, i: u64) {
    let p = pack(&name(i));
    let (dir, stem) = entry_dir(s.dir(), &p);
    std::fs::create_dir_all(&dir).unwrap();
    let file = |kind: FileKind| dir.join(format!("{stem}{}", kind.suffix()));
    std::fs::File::create(file(FileKind::Data))
        .unwrap()
        .set_len(MIB)
        .unwrap();
    let snapshot = Snapshot {
        epoch: 1,
        boot: Some(BOOT),
        pack: p,
        size: MIB,
        last_use: 0,
        present: CellSet::new(1),
        recheck: CellSet::new(1),
    };
    std::fs::write(file(FileKind::Snapshot), snapshot.encode()).unwrap();
    let header = JournalHeader {
        epoch: 1,
        boot: Some(BOOT),
    };
    std::fs::write(file(FileKind::Journal), header.encode()).unwrap();
}

/// The charge of `n` new entries of 1 MiB.
fn entries(n: u64) -> Charge {
    let one = open_charge(MIB);
    Charge::of(Descriptors, n * one.get(Descriptors)).and(Memory, n * one.get(Memory))
}

#[test]
fn at_20k_entries_each_step_takes_the_map_lock_a_bounded_number_of_times_with_no_fold_or_stat_under_it()
 {
    let fds = raise_open_files().unwrap().unwrap_or(u64::MAX);
    assert!(
        fds > N * FDS_PER_ENTRY + 1_024,
        "the hard limit of open files, {fds}, is too low for {N} entries"
    );
    let dir = scratch("scale-20k");
    let m = Manager::builder()
        .budget(Descriptors, BUDGET, "test")
        .build();
    let s = charged(&dir, &m);
    for i in 0..N {
        lay_out(&s, i);
    }
    let (cost, ()) = counted(|| {
        for i in 0..N {
            drop(s.open(&spec(&name(i), MIB)).unwrap());
        }
    });
    // Each open of a cleanly closed entry: two holds of the lock (one to mark the pack opening,
    // one to put the entry in the map; its file work between them, with the lock free), its
    // journal's open (one sync of its directory), no fold.
    assert_eq!(
        (cost.map_locks, cost.syncs, cost.folds),
        (2 * N, N, 0),
        "{cost:?}"
    );
    assert_eq!(held(&m, Descriptors), N * FDS_PER_ENTRY);

    an_open_of_an_already_open_pack_takes_the_map_lock_once(&s);
    a_1000_pack_mount_takes_the_map_lock_2000_times_and_its_drop_once(&s, &m);
    a_sweep_from_91_percent_lets_go_of_2400_entries_examining_at_most_scan_cap_with_at_most_4839_map_locks_no_fold_no_sync(&s, &m);
    relief_frees_a_descriptor_with_zero_folds_and_zero_fsyncs(&s, &m);
    an_open_at_a_full_budget_takes_the_map_lock_at_most_39_times_and_syncs_only_its_own_3(&s, &m);
    touch_takes_no_map_lock(&s);
    drop_unused_takes_no_stat_under_the_map_lock(&s);
}

/// The entry of an open pack is found under one hold of the map's lock, and nothing syncs.
fn an_open_of_an_already_open_pack_takes_the_map_lock_once(s: &InProcStore) {
    let (cost, opened) = counted(|| s.open(&spec(&name(0), MIB)));
    drop(opened.unwrap());
    assert_eq!((cost.map_locks, cost.syncs), (1, 0), "{cost:?}");
}

/// A mount of 1,000 open packs, admitted whole into a pool: one hold of the lock per pack for
/// its open and one for its attach, whatever the store holds besides; the drop of its holder on
/// those packs takes the lock once.
fn a_1000_pack_mount_takes_the_map_lock_2000_times_and_its_drop_once(s: &InProcStore, m: &Manager) {
    let owner = Owner(MOUNT.0);
    m.pool(owner, m.try_reserve(&entries(MOUNT_PACKS)).unwrap());
    s.register_holder(MOUNT, Arc::new(MemCounters::new(8 * MOUNT_PACKS)))
        .unwrap();
    let packs: Vec<_> = (N - MOUNT_PACKS..N).map(|i| pack(&name(i))).collect();
    let (cost, ()) = counted(|| {
        for (i, p) in packs.iter().enumerate() {
            drop(s.open_as(&spec(&p.key.0, MIB), MOUNT).unwrap());
            let region = CounterRegion {
                offset: 8 * i as u64,
                groups: 1,
            };
            s.attach(p, MOUNT, region).unwrap();
        }
    });
    assert_eq!(cost.map_locks, 2 * MOUNT_PACKS, "{cost:?}");
    assert_eq!(cost.syncs, 0, "{cost:?}");
    // Every pack was open: each open gave its share of the pool back.
    assert!(m.pooled(owner).is_some_and(|pool| pool.is_empty()));
    m.refund_pool(owner);
    let (cost, released) = counted(|| s.drop_holder_on(MOUNT, &packs));
    assert_eq!(released, 1_000);
    assert_eq!(cost.map_locks, 1, "{cost:?}");
}

/// At 60,000 of 66,000 descriptors (90.9%) one sweep lets go of the 2,400 least recently used
/// entries, down to 80%: it examines no more than it lets go of (and at most its scan cap); it
/// takes the map's lock once for its census, once per batch of [`LET_GO_BATCH`] and twice per
/// entry (to count it closed, then to end its closing); and it folds no journal, syncs nothing and
/// looks at no file with the map locked.
fn a_sweep_from_91_percent_lets_go_of_2400_entries_examining_at_most_scan_cap_with_at_most_4839_map_locks_no_fold_no_sync(
    s: &InProcStore,
    m: &Manager,
) {
    let let_go = (N * FDS_PER_ENTRY - LOW) / FDS_PER_ENTRY;
    let (cost, report) = counted(|| m.sweep());
    assert_eq!(report.let_go, let_go);
    assert_eq!(report.examined, let_go);
    assert!(report.examined <= SCAN_CAP as u64);
    let batches = let_go.div_ceil(LET_GO_BATCH as u64);
    assert_eq!(1 + batches + 2 * let_go, 4_839);
    assert!(cost.map_locks <= 4_839, "{cost:?}");
    assert_eq!(
        (cost.folds, cost.syncs, cost.stats_under_map),
        (0, 0, 0),
        "{cost:?}"
    );
    assert_eq!(held(m, Descriptors), LOW);
    assert_eq!(s.open_counts().open as u64, N - let_go);
}

/// With the budget full, room for one more entry lets go of the entry it needs and
/// [`INLINE_BATCH`] more, least recently used first, with no fold and nothing synced: twice per
/// entry and once per batch (two batches) the map's lock.
fn relief_frees_a_descriptor_with_zero_folds_and_zero_fsyncs(s: &InProcStore, m: &Manager) {
    m.set_budget(Descriptors, held(m, Descriptors));
    let open = s.open_counts().open;
    let (cost, room) = counted(|| m.make_room(&open_charge(MIB)));
    let freed = 1 + INLINE_BATCH as u64;
    assert_eq!(room.freed.get(Descriptors), freed * FDS_PER_ENTRY);
    assert_eq!(s.open_counts().open, open - freed as usize);
    assert_eq!((cost.folds, cost.syncs), (0, 0), "{cost:?}");
    assert!(cost.map_locks <= 2 * freed + 2, "{cost:?}");
}

/// An open of a new pack with the budget full: one hold of the lock to find the pack not open,
/// the room made as above, one hold to mark it opening and one to put its entry in the map;
/// nothing folded, and nothing synced but the new entry's own three (its directory twice, its
/// journal's open).
fn an_open_at_a_full_budget_takes_the_map_lock_at_most_39_times_and_syncs_only_its_own_3(
    s: &InProcStore,
    m: &Manager,
) {
    m.set_budget(Descriptors, held(m, Descriptors));
    let (cost, opened) = counted(|| s.open(&spec("new", MIB)));
    drop(opened.unwrap());
    let freed = 1 + INLINE_BATCH as u64;
    assert_eq!(2 * freed + 2 + 3, 39);
    assert!(cost.map_locks <= 39, "{cost:?}");
    assert_eq!((cost.folds, cost.syncs), (0, 3), "{cost:?}");
}

/// A touch of every open entry is an atomic on its charge's stamp: no lock of the map.
fn touch_takes_no_map_lock(s: &InProcStore) {
    let open: Vec<Arc<dyn Entry>> = s
        .packs()
        .iter()
        .filter_map(|pack| EntryStore::get(s, pack))
        .collect();
    let (cost, ()) = counted(|| open.iter().for_each(|e| e.touch(1, 0)));
    assert_eq!(cost.map_locks, 0, "{cost:?}");
}

/// A drop of every unused entry looks at their files' sizes with the map unlocked: under one hold
/// of the lock for each batch it takes them out, then counts each closed and ends its closing,
/// twice per entry.
fn drop_unused_takes_no_stat_under_the_map_lock(s: &InProcStore) {
    let open = s.open_counts().open as u64;
    let (cost, dropped) = counted(|| s.drop_unused());
    assert_eq!(dropped as u64, open);
    assert_eq!(cost.stats_under_map, 0, "{cost:?}");
    let batches = open / LET_GO_BATCH as u64 + 1;
    assert!(cost.map_locks <= 2 * open + batches, "{cost:?}");
    assert_eq!(s.open_counts().open, 0);
}
