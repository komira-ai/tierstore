//! The evictor over the Linux entry store (T1) on real files: the punch releases the blocks with
//! one journal sync per entry, a whole unheld entry's files are removed, and an entry another
//! store (standing for another process) has open is never evicted by this one. And the holds of
//! groups (section 5a.2 of `docs/design/resource-budgets.md`) on each store the evictor drives
//! (the Linux store, the in-process store and the in-memory one): the evictor lets go of no held
//! group, whether held when it lists its candidates or once it has won the group's cells, and of
//! every group once its holders end.
//!
//! Section 14 row: "No eviction before the grace window; an entry locked by a second process is
//! never evicted".

#![cfg(target_os = "linux")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

mod support;

use std::os::unix::fs::MetadataExt;
use std::sync::Arc;

use support::*;
use tierstore_entry::FileEntryStore;
use tierstore_entry::inproc::InProcStore;
use tierstore_evict::{EvictConfig, Evictor, EvictorLock};
use tierstore_fetch_api::cell::CellState::{Absent, Present};
use tierstore_fetch_api::clock::ManualClock;
use tierstore_fetch_api::entry::{Entry, EntryStore};
use tierstore_fetch_api::fake::{MemCounters, MemEntryStore};
use tierstore_fetch_api::ids::HolderId;
use tierstore_fetch_api::page::CounterRegion;
use tierstore_testkit::dir::TestDir;

fn evictor(store: Arc<dyn EntryStore>, cache: &std::path::Path) -> Evictor {
    let clock = ManualClock::new();
    let e = Evictor::new(
        store,
        EvictorLock::acquire(cache).unwrap(),
        Arc::new(clock.clone()),
        ClockPause::new(&clock, 500),
        EvictConfig::new(64 * MIB),
        metrics(),
    );
    clock.advance(EvictConfig::GRACE_MS);
    e
}

#[test]
fn cold_groups_of_a_held_entry_are_punched_on_disk_with_one_journal_sync() {
    let dir = scratch("file-store-punch");
    let store = Arc::new(FileEntryStore::new(dir.path()).unwrap());
    let entry = store.open(&spec(1, 32 * MIB)).unwrap();
    publish(entry.as_ref(), 0..32);
    entry.commit_batch().unwrap();
    entry.hold(HolderId(1));
    entry.touch(1_000, 0);
    entry.touch(9_000, 1);
    let data = store.file_entry(&pack(1)).unwrap().data_path().to_owned();
    let blocks_before = std::fs::metadata(&data).unwrap().blocks();

    let ev = evictor(store.clone(), dir.path());
    let r = ev.evict(16 * MIB).unwrap();
    assert_eq!(r.cells_punched, 16);
    assert_eq!(r.bytes_punched, 16 * MIB);
    assert_eq!(r.journal_syncs, 1);
    assert_eq!(states(entry.as_ref(), 0..16), [Absent; 16]);
    assert_eq!(states(entry.as_ref(), 16..32), [Present; 16]);
    // 16 MiB of 512-byte blocks released.
    let blocks_after = std::fs::metadata(&data).unwrap().blocks();
    assert_eq!(blocks_before - blocks_after, 16 * MIB / 512);
    assert_eq!(entry.read_cell(16).unwrap(), cell_bytes(32 * MIB, 16));
}

#[test]
fn an_entry_open_in_another_store_is_never_evicted_by_this_one() {
    let dir = scratch("file-store-two");
    // Store A (another process) has pack 1; this process's store B has pack 2.
    let a = FileEntryStore::new(dir.path()).unwrap();
    let theirs = a.open(&spec(1, 4 * MIB)).unwrap();
    publish(theirs.as_ref(), 0..4);
    let b = Arc::new(FileEntryStore::new(dir.path()).unwrap());
    assert!(b.open(&spec(1, 4 * MIB)).is_err(), "A's flock keeps B out");
    let ours = b.open(&spec(2, 4 * MIB)).unwrap();
    publish(ours.as_ref(), 0..4);
    let their_data = a.file_entry(&pack(1)).unwrap().data_path().to_owned();
    let our_data = b.file_entry(&pack(2)).unwrap().data_path().to_owned();

    let ev = evictor(b.clone(), dir.path());
    let r = ev.evict(0).unwrap();
    assert_eq!(r.entries_removed, 1);
    assert_eq!(r.used_after, 0);
    assert!(!our_data.exists());
    assert!(their_data.exists());
    assert_eq!(states(theirs.as_ref(), 0..4), [Present; 4]);
    assert_eq!(theirs.read_cell(3).unwrap(), cell_bytes(4 * MIB, 3));
}

/// A store of each kind the evictor drives, in its own scratch directory (which the in-memory one
/// does not use).
fn stores(name: &str) -> Vec<(&'static str, Arc<dyn EntryStore>, Option<TestDir>)> {
    let file = scratch(&format!("{name}-file"));
    let inproc = scratch(&format!("{name}-inproc"));
    vec![
        ("memory", Arc::new(MemEntryStore::new()), None),
        (
            "linux",
            Arc::new(FileEntryStore::new(file.path()).unwrap()),
            Some(file),
        ),
        (
            "in-process",
            Arc::new(InProcStore::new(inproc.path(), Some(BOOT)).unwrap()),
            Some(inproc),
        ),
    ]
}

/// Opens pack `n` of `cells` cells in `store` with every cell present.
fn filled(store: &dyn EntryStore, n: u32, cells: u32) -> Arc<dyn Entry> {
    let entry = store.open(&spec(n, u64::from(cells) * MIB)).unwrap();
    publish(entry.as_ref(), 0..cells);
    entry
}

/// Asserts, on each store, that an evict to a target of 0 lets go of no held group and of every
/// unheld one: a pack whose entry and two of three groups are held loses its third group only; a
/// pack with a held group and no other holder is not removed whole, and loses its unheld group;
/// an unheld pack is removed. A group a second holder holds is counted once (the hold says no new
/// group) and stays held when the first holder ends, while the first holder's other groups go;
/// once the second ends too, its group is punched. Catches an evictor or a store that takes the
/// cells of a group a running job will read, one that removes an entry whose groups are held, and
/// a hold that outlives its holder.
#[test]
fn held_groups_survive_an_evict_to_zero_and_go_once_their_holders_end() {
    for (kind, store, _dir) in stores("held-groups") {
        let lock = scratch(&format!("held-groups-lock-{kind}"));
        let ev = evictor(store.clone(), lock.path());
        let held = filled(store.as_ref(), 1, 48);
        held.hold(HolderId(3));
        filled(store.as_ref(), 2, 16);
        let by_groups = filled(store.as_ref(), 4, 32);
        let one = spec(1, 48 * MIB);
        assert_eq!(
            store.hold_groups(HolderId(1), &one, &[0, 1]).unwrap(),
            2,
            "{kind}"
        );
        assert_eq!(
            store
                .hold_groups(HolderId(1), &spec(4, 32 * MIB), &[0])
                .unwrap(),
            1,
            "{kind}"
        );

        let r = ev.evict(0).unwrap();
        assert_eq!(r.entries_removed, 1, "{kind}: only the unheld pack 2");
        assert!(store.get(&pack(2)).is_none(), "{kind}");
        assert_eq!(
            r.cells_punched, 32,
            "{kind}: the unheld groups of packs 1 and 4"
        );
        assert_eq!(r.cells_held, 0, "{kind}: no held group was a candidate");
        assert_eq!(
            r.used_after,
            48 * MIB,
            "{kind}: the held groups are left above the target"
        );
        assert_eq!(states(held.as_ref(), 0..32), [Present; 32], "{kind}");
        assert_eq!(states(held.as_ref(), 32..48), [Absent; 16], "{kind}");
        assert_eq!(states(by_groups.as_ref(), 0..16), [Present; 16], "{kind}");
        assert_eq!(states(by_groups.as_ref(), 16..32), [Absent; 16], "{kind}");
        assert_eq!(
            held.read_cell(5).unwrap(),
            cell_bytes(48 * MIB, 5),
            "{kind}"
        );

        assert_eq!(
            store.hold_groups(HolderId(2), &one, &[1]).unwrap(),
            0,
            "{kind}: counted once"
        );
        assert_eq!(store.drop_holder(HolderId(1)), 2, "{kind}: packs 1 and 4");
        drop(by_groups);
        let r = ev.evict(0).unwrap();
        assert_eq!(r.entries_removed, 1, "{kind}: pack 4, held no more");
        assert!(store.get(&pack(4)).is_none(), "{kind}");
        assert_eq!(r.cells_punched, 16, "{kind}: group 0 of pack 1");
        assert_eq!(states(held.as_ref(), 0..16), [Absent; 16], "{kind}");
        assert_eq!(
            states(held.as_ref(), 16..32),
            [Present; 16],
            "{kind}: holder 2's group"
        );

        assert_eq!(store.drop_holder(HolderId(2)), 1, "{kind}");
        let r = ev.evict(0).unwrap();
        assert_eq!(
            (r.entries_removed, r.cells_punched),
            (0, 16),
            "{kind}: group 1 goes"
        );
        assert_eq!(r.used_after, 0, "{kind}");
        assert_eq!(states(held.as_ref(), 0..48), [Absent; 48], "{kind}");
    }
}

/// Asserts, on each store, the win step: the evictor lists three unheld groups of a held pack and
/// wins their cells; two have a reader, so it waits; while it waits (its pause, an event of the
/// test, not a timer), a holder holds group 0 (still read) and group 1 (whose wait was over), and
/// the reader of group 2 leaves. The evictor puts the cells of both held groups back `present` at
/// once, the one seen held in its wait and the one read held after it, and punches group 2 only.
/// Catches an evictor that checks holds only when it lists its candidates, which would punch a
/// group a holder took meanwhile.
#[test]
fn a_hold_taken_while_the_evictor_waits_puts_the_won_cells_back() {
    for (kind, store, _dir) in stores("held-at-win") {
        let entry = filled(store.as_ref(), 1, 48);
        let counters = Arc::new(MemCounters::new(64));
        store
            .register_holder(HolderId(9), counters.clone())
            .unwrap();
        let region = CounterRegion {
            offset: 0,
            groups: 3,
        };
        store.attach(&pack(1), HolderId(9), region).unwrap();
        let reader = move |group: u32| region.counter_offset(group).unwrap();
        assert!(counters.add(reader(0), 1));
        assert!(counters.add(reader(2), 1));

        let clock = ManualClock::new();
        let pause = {
            let (store, counters) = (store.clone(), counters.clone());
            ClockPause::with(&clock, 500, move |attempt| {
                if attempt == 0 {
                    let one = spec(1, 48 * MIB);
                    assert_eq!(store.hold_groups(HolderId(1), &one, &[0, 1]).unwrap(), 2);
                    assert!(counters.set(reader(2), 0));
                }
            })
        };
        let rig = Rig::new(store.clone(), clock, pause.clone());
        let r = rig.evictor.evict(0).unwrap();
        assert_eq!(
            pause.count(),
            1,
            "{kind}: one wait, ended by the hold and the reader"
        );
        assert_eq!(r.cells_held, 32, "{kind}: groups 0 and 1 are put back");
        assert_eq!(r.cells_punched, 16, "{kind}: group 2");
        assert_eq!((r.cells_restored, r.groups_timed_out), (0, 0), "{kind}");
        assert_eq!(states(entry.as_ref(), 0..32), [Present; 32], "{kind}");
        assert_eq!(states(entry.as_ref(), 32..48), [Absent; 16], "{kind}");
        assert_eq!(
            entry.read_cell(17).unwrap(),
            cell_bytes(48 * MIB, 17),
            "{kind}"
        );
    }
}
