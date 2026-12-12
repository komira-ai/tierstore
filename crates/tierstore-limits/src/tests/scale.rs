//! What the manager's operations cost with 400,000 items on its list, counted as operations,
//! never timed: the acquisitions of the manager's lock (`inner_locks`) and the items a sweep
//! examines. The items are the test kind's, each charged one descriptor, the kind letting go of
//! [`BATCH`] a call.
//!
//! Catches: a touch or a release with no request waiting that takes the manager's lock; a sweep
//! that examines more than [`SCAN_CAP`] items, or takes the lock more than twice per batch; a
//! sweep that stops at its scan cap just under the high mark and never comes down to the low
//! mark; and room made for a request, or a request admitted whole, whose cost grows with the
//! items on the list rather than with the items it lets go of.

use std::future::pending;
use std::sync::Weak;

use super::held;
use super::store::{Store, setup};
use super::task::Task;
use crate::Resource::Descriptors;
use crate::{Charge, INLINE_BATCH, KindId, Manager, SCAN_CAP, SweepReport};

/// The items on the list.
const N: u64 = 400_000;

/// The most items the test kind lets go of in one call.
const BATCH: u64 = 64;

/// A budget that the items' descriptors fill to 90.9%, above the high mark (90%).
const BUDGET: u64 = 440_000;

/// The low mark of [`BUDGET`] (80%).
const LOW: u64 = BUDGET * 8 / 10;

/// The most times one sweep takes the manager's lock: once to take dead slots off the list, once
/// for the census's kinds, once for its scan, twice for each batch of [`BATCH`] items of the
/// [`SCAN_CAP`] it examines (to take it, to settle it), and once for the batch that finds the
/// scan at its cap.
const SWEEP_LOCKS: u64 = 3 + 2 * (SCAN_CAP as u64 / BATCH) + 1;

/// A manager with `budget` descriptors and [`N`] items on its list, last used in the order they
/// were registered.
fn full_list(budget: u64) -> (Manager, std::sync::Arc<Store>, KindId) {
    let (m, store, kind) = setup(budget);
    store.fill(&m, kind, N, 1);
    (m, store, kind)
}

/// A touch of each of 400,000 items is one atomic on its cell: the manager's lock is not taken.
#[test]
fn touch_takes_no_manager_lock() {
    let (m, store, kind) = setup(BUDGET);
    let ids = store.fill(&m, kind, N, 1);
    let items: Vec<_> = ids.iter().map(|id| store.item(*id)).collect();
    let locks = m.inner_locks();
    for item in &items {
        item.lease.touch(N + 1);
    }
    assert_eq!(m.inner_locks(), locks);
}

/// With 400,000 items listed and no request waiting, a reservation's release, a refund, a fixed
/// lease's drop and the drops of 1,000 listed leases take the manager's lock no time.
#[test]
fn release_with_no_waiters_takes_no_manager_lock() {
    let (m, store, kind) = setup(BUDGET);
    let ids = store.fill(&m, kind, N, 1);
    let locks = m.inner_locks();
    let mut reservation = m.try_reserve(&Charge::of(Descriptors, 10)).unwrap();
    reservation.refund(&Charge::of(Descriptors, 4));
    drop(reservation);
    drop(m.fixed(Charge::of(Descriptors, 1)));
    for id in &ids[..1_000] {
        store.remove(*id);
    }
    assert_eq!(m.inner_locks(), locks);
    assert_eq!(held(&m, Descriptors), N - 1_000);
}

/// At 91% of the budget with 400,000 items, one sweep examines [`SCAN_CAP`] items, lets go of
/// each (none is in use), and takes the lock at most [`SWEEP_LOCKS`] times.
#[test]
fn a_sweep_examines_at_most_scan_cap_items_at_400k() {
    let (m, _store, _kind) = full_list(BUDGET);
    let locks = m.inner_locks();
    let report = m.sweep();
    assert_eq!(SWEEP_LOCKS, 132);
    assert!(m.inner_locks() - locks <= SWEEP_LOCKS);
    assert_eq!(report.examined, SCAN_CAP as u64);
    assert_eq!(report.let_go, SCAN_CAP as u64);
    assert_eq!(held(&m, Descriptors), N - SCAN_CAP as u64);
}

/// From 91% the sweep comes down to the low mark (80%, 48,000 items let go) over 12 calls, each
/// examining at most [`SCAN_CAP`] items and taking the lock at most [`SWEEP_LOCKS`] times; the
/// first leaves the resource just under the high mark (89.98%), and the calls after it go on all
/// the same. A 13th call finds nothing to do.
#[test]
fn a_sweep_from_91_percent_reaches_80_percent_in_12_sweeps_at_400k_each_examining_at_most_scan_cap()
{
    let (m, _store, _kind) = full_list(BUDGET);
    let sweeps = (N - LOW).div_ceil(SCAN_CAP as u64);
    assert_eq!(sweeps, 12);
    let mut let_go = 0;
    for _ in 0..sweeps {
        let locks = m.inner_locks();
        let report = m.sweep();
        assert!(report.examined <= SCAN_CAP as u64, "{report:?}");
        assert!(m.inner_locks() - locks <= SWEEP_LOCKS);
        let_go += report.let_go;
    }
    assert_eq!((let_go, held(&m, Descriptors)), (N - LOW, LOW));
    assert_eq!(m.sweep(), SweepReport::default());
}

/// A capped pass leaves the resource marked above the low mark; releases that bring it under the
/// low mark end the mark, so charged up again to 85%, under the high mark, it is not swept. The
/// releases above the low mark keep the mark: the sweep at 82.8% before them would go on.
/// Catches a mark that only a sweep ends, which would let go of items at 85% with no crossing.
#[test]
fn a_release_under_80_percent_ends_the_sweeps_descent_so_85_percent_is_not_swept() {
    let (m, store, kind) = setup(50_000);
    let ids = store.fill(&m, kind, 45_500, 1);
    assert_eq!(m.sweep().let_go, SCAN_CAP as u64);
    assert_eq!(held(&m, Descriptors), 41_404);
    // Releases down to 40,500 (81%): the mark stays.
    let mut left = ids[SCAN_CAP..].iter();
    for id in left.by_ref().take(904) {
        store.remove(*id);
    }
    assert!(m.shared.account(Descriptors).wants_sweep(900, 800));
    // Down to 39,000 (78%), then up to 42,500 (85%).
    for id in left.take(1_500) {
        store.remove(*id);
    }
    store.fill(&m, kind, 3_500, 50_000);
    assert_eq!(held(&m, Descriptors), 42_500);
    assert_eq!(m.sweep(), SweepReport::default());
}

/// With the budget full of 400,000 items, room for one more lets go of it and [`INLINE_BATCH`]
/// more, the least recently used, examining no other: the lock is taken five times (the scan, and
/// two batches each taken and settled).
#[test]
fn make_room_for_one_item_at_400k_lets_go_of_17_and_takes_the_lock_5_times() {
    let (m, store, _kind) = full_list(N);
    let locks = m.inner_locks();
    let room = m.make_room(&Charge::of(Descriptors, 1));
    assert_eq!(m.inner_locks() - locks, 5);
    let freed = 1 + INLINE_BATCH as u64;
    assert_eq!(room.freed, Charge::of(Descriptors, freed));
    let asked: Vec<_> = store
        .calls()
        .into_iter()
        .map(|(ids, _)| ids.len())
        .collect();
    assert_eq!(asked, vec![1, INLINE_BATCH]);
}

/// With the budget full of 400,000 items, a request for 1,000 items is admitted whole: making
/// its room lets go of 1,000 + [`INLINE_BATCH`] items in 17 batches and takes the lock 35 times
/// (its scan, and each batch taken and settled); each of its 1,000 items then goes on the list
/// with one more.
#[test]
fn a_1000_item_admit_at_400k_takes_the_lock_35_times_and_once_per_item_listed() {
    let (m, _store, kind) = full_list(N);
    let locks = m.inner_locks();
    let mut reserved = Task::new(m.admit(&Charge::of(Descriptors, 1_000), pending()))
        .ready()
        .unwrap();
    let batches = 1_000u64.div_ceil(BATCH) + 1;
    assert_eq!(1 + 2 * batches, 35);
    assert_eq!(m.inner_locks() - locks, 35);
    let locks = m.inner_locks();
    let leases: Vec<_> = (0..1_000)
        .map(|i| {
            reserved
                .split(&Charge::of(Descriptors, 1))
                .unwrap()
                .into_lease((kind, Weak::<()>::new()), N + 1 + i)
        })
        .collect();
    assert_eq!(m.inner_locks() - locks, 1_000);
    assert_eq!(
        held(&m, Descriptors),
        N - 1_000 - INLINE_BATCH as u64 + 1_000
    );
    drop(leases);
}
