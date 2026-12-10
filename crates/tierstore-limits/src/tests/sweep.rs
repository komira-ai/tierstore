//! The sweep: what it lets go of, in what order, what it never lets go of, how it backs off, and
//! that its callbacks run with no lock of the manager held.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use super::held;
use super::store::{Item, Store, setup, with};
use crate::Resource::{CacheDisk, Descriptors, Memory};
use crate::{Charge, ItemRef, LetGo, Manager, Resource, SCAN_CAP, SweepReport};

/// At 89% and at exactly 90% of the budget the sweep does nothing: no census, no scan, no call.
/// Catches a sweep that starts below the high mark (or at it), which would let go of items the
/// process has room for.
#[test]
fn sweep_does_nothing_at_89_percent() {
    let (m, store, kind) = setup(100);
    store.fill(&m, kind, 89, 1);
    assert_eq!(m.sweep(), SweepReport::default());
    store.fill(&m, kind, 1, 90);
    assert_eq!(m.sweep(), SweepReport::default());
    assert_eq!(held(&m, Descriptors), 90);
    assert!(store.asked().is_empty());
    assert!(store.calls().is_empty());
    assert!(store.censuses().is_empty());
}

/// At 91% the sweep lets go of the 11 least recently used items, by stamp and not by the order
/// they were registered in, down to 80% exactly, and no further. Catches a sweep in registration
/// order, one that stops at 90%, and one that lets go of more than the low mark asks.
#[test]
fn sweep_at_91_percent_lets_go_least_recently_used_unused_until_under_80() {
    let (m, store, kind) = setup(100);
    // Registered newest first: the first item registered was used last.
    let ids: Vec<_> = (1..=91)
        .rev()
        .map(|stamp| store.add(&m, kind, Charge::of(Descriptors, 1), stamp))
        .collect();
    let report = m.sweep();
    assert_eq!(report.let_go, 11);
    assert_eq!(report.freed, vec![(Descriptors, 11)]);
    assert_eq!((report.skipped_in_use, report.kept), (0, 0));
    assert!(report.stuck.is_empty());
    assert_eq!(held(&m, Descriptors), 80);
    // ids[i] was used at 91 - i: the last 11 registered are the 11 oldest.
    for (i, id) in ids.iter().enumerate() {
        assert_eq!(store.has(*id), i < 80, "item used at {}", 91 - i);
    }
    assert_eq!(m.keys().first().map(|key| key.0), Some(12));
    assert_eq!(m.sweep(), SweepReport::default());
}

/// Pressed on descriptors, the sweep passes over older items that hold no descriptor and lets go
/// of the oldest that do. Catches a sweep that lets go of whatever is oldest, freeing nothing of
/// the pressed resource.
#[test]
fn sweep_lets_go_only_items_that_free_the_pressed_resource() {
    let (m, store, kind) = with(
        Manager::builder()
            .budget(Descriptors, 10, "test")
            .budget(CacheDisk, 1000, "test"),
        64,
    );
    let disk: Vec<_> = (1..=3)
        .map(|stamp| store.add(&m, kind, Charge::of(CacheDisk, 10), stamp))
        .collect();
    let descriptors = store.fill(&m, kind, 10, 4);
    let report = m.sweep();
    assert_eq!(report.let_go, 2);
    assert_eq!(report.examined, 5);
    assert_eq!(
        store.calls(),
        vec![(vec![descriptors[0], descriptors[1]], Descriptors)]
    );
    assert!(disk.iter().all(|id| store.has(*id)));
    assert_eq!(held(&m, CacheDisk), 30);
}

/// The resource a sweep is pressed on is the one every callback is asked about: pressed on
/// descriptors, the kind is never asked to free cache bytes, and pressed on cache bytes alone,
/// never descriptors. Catches a resource argument lost on the way to the kind (a pack entry would
/// be removed from disk when only a descriptor was wanted).
#[test]
fn a_sweep_pressed_on_descriptors_never_asks_the_kind_to_free_disk() {
    let (m, store, kind) = with(
        Manager::builder()
            .budget(Descriptors, 10, "test")
            .budget(CacheDisk, 10_000, "test"),
        64,
    );
    for stamp in 1..=10 {
        store.add(
            &m,
            kind,
            Charge::of(Descriptors, 1).and(CacheDisk, 100),
            stamp,
        );
    }
    let report = m.sweep();
    assert_eq!(report.freed, vec![(Descriptors, 2)]);
    assert!(store.asked().iter().all(|(_, r)| *r == Descriptors));
    assert!(store.calls().iter().all(|(_, r)| *r == Descriptors));
    assert_eq!(store.censuses(), vec![Descriptors]);
    // 800 of 880 cache bytes: cache is pressed, descriptors (8 of 10) are not.
    m.set_budget(CacheDisk, 880);
    let (asked, calls) = (store.asked().len(), store.calls().len());
    let report = m.sweep();
    assert_eq!(report.freed, vec![(CacheDisk, 100)]);
    assert!(store.asked()[asked..].iter().all(|(_, r)| *r == CacheDisk));
    assert!(store.calls()[calls..].iter().all(|(_, r)| *r == CacheDisk));
    assert_eq!(store.censuses(), vec![Descriptors, CacheDisk]);
}

/// The oldest item, in use, is never let go: the next oldest unused ones are. Catches a sweep that
/// lets go of an item a holder still reads.
#[test]
fn in_use_item_is_never_let_go_even_if_oldest() {
    let (m, store, kind) = setup(10);
    let ids = store.fill(&m, kind, 10, 1);
    store.heat(ids[0], true);
    let report = m.sweep();
    assert_eq!((report.let_go, report.skipped_in_use), (2, 1));
    assert!(store.has(ids[0]));
    assert!(!store.has(ids[1]) && !store.has(ids[2]));
    assert_eq!(held(&m, Descriptors), 8);
}

/// Items the scan finds in use keep the stamp they were indexed at and their place: the list after
/// the sweep is the list before it less the items let go. Catches a scan that re-stamps what it
/// skips (each pass would push held items to the young end and let go of the items used since).
#[test]
fn skipped_in_use_items_keep_their_stamp_and_place() {
    let (m, store, kind) = setup(10);
    let ids = store.fill(&m, kind, 10, 1);
    store.heat(ids[0], true);
    store.heat(ids[2], true);
    let before = m.keys();
    let report = m.sweep();
    assert_eq!((report.let_go, report.skipped_in_use), (2, 2));
    let gone = [ids[1], ids[3]];
    let expected: Vec<_> = before
        .into_iter()
        .filter(|(_, id)| !gone.contains(id))
        .collect();
    assert_eq!(m.keys(), expected);
    assert_eq!(m.keys()[0], (1, ids[0]));
}

/// An item touched after it was indexed is not let go as the oldest: the scan indexes it again at
/// its new stamp, and lets go of the next oldest. A touch with an older stamp moves nothing.
/// Catches a scan that trusts the stamp an item was indexed at.
#[test]
fn a_touch_after_indexing_gives_a_second_chance() {
    let (m, store, kind) = setup(10);
    let ids = store.fill(&m, kind, 10, 1);
    store.item(ids[0]).lease.touch(50);
    store.item(ids[4]).lease.touch(2);
    let report = m.sweep();
    assert_eq!(report.let_go, 2);
    assert!(store.has(ids[0]));
    assert!(!store.has(ids[1]) && !store.has(ids[2]));
    let keys = m.keys();
    assert_eq!(keys.last(), Some(&(50, ids[0])));
    assert!(keys.contains(&(5, ids[4])));
}

/// With every item in use and more items than the scan cap, a pass examines exactly the cap,
/// lets go of nothing, refuses nothing, and marks the resource stuck (exported as such). Catches a
/// scan with no bound (a pass that costs more than it frees) and a stuck resource reported as a
/// refusal.
#[test]
fn all_hot_items_and_scan_cap_reached_is_stuck_not_full() {
    let n = SCAN_CAP as u64 + 10;
    let (m, store, kind) = setup(n);
    for id in store.fill(&m, kind, n, 1) {
        store.heat(id, true);
    }
    let report = m.sweep();
    assert_eq!(
        report,
        SweepReport {
            let_go: 0,
            skipped_in_use: SCAN_CAP as u64,
            kept: 0,
            examined: SCAN_CAP as u64,
            freed: vec![(Descriptors, 0)],
            stuck: vec![Descriptors],
        }
    );
    assert_eq!(store.asked().len(), SCAN_CAP);
    let row = m.row(Descriptors);
    assert!(row.sweep_stuck);
    assert_eq!((row.refusals, row.held), (0, n));
    assert!(
        m.render()
            .contains("tierstore_resource_sweep_stuck{resource=\"descriptors\"} 1\n")
    );
}

/// A stuck resource is not scanned again, nor its census run, while nothing changes, even when an
/// item turns unused without telling the manager; a release ends the back-off and the next sweep
/// lets that item go. Catches a sweep that rescans every in-use item on every call.
#[test]
fn stuck_resource_is_not_rescanned_until_a_release() {
    let (m, store, kind) = setup(11);
    let ids = store.fill(&m, kind, 10, 1);
    for id in &ids {
        store.heat(*id, true);
    }
    let fixed = m.fixed(Charge::of(Descriptors, 1));
    assert_eq!(m.sweep().stuck, vec![Descriptors]);
    assert_eq!(store.asked().len(), 10);
    store.heat(ids[3], false);
    let again = m.sweep();
    assert_eq!(
        again,
        SweepReport {
            stuck: vec![Descriptors],
            ..SweepReport::default()
        }
    );
    assert_eq!(store.asked().len(), 10);
    assert_eq!(store.censuses().len(), 1);
    drop(fixed);
    let report = m.sweep();
    assert_eq!(report.let_go, 1);
    assert!(report.stuck.is_empty());
    assert!(!store.has(ids[3]));
    assert!(!m.row(Descriptors).sweep_stuck);
}

/// A pass starts after the items the last one found in use and, once it reaches the young end,
/// wraps to the front, where it finds the old item that has turned unused since. Catches a cursor
/// that never wraps (an old item behind it would never be let go) and a wrap that goes round
/// twice.
#[test]
fn cursor_wraps_and_finds_an_item_that_turned_unused_behind_it() {
    let (m, store, kind) = setup(10);
    let ids = store.fill(&m, kind, 10, 1);
    for id in [ids[0]].iter().chain(&ids[3..]) {
        store.heat(*id, true);
    }
    let first = m.sweep();
    assert_eq!((first.let_go, first.skipped_in_use), (2, 1));
    for id in store.fill(&m, kind, 2, 11) {
        store.heat(id, true);
    }
    store.heat(ids[0], false);
    let report = m.sweep();
    assert_eq!(report.let_go, 1);
    // Items 4 to 12 after the cursor, then the oldest after the wrap; not round again.
    assert_eq!(report.examined, 10);
    assert_eq!(report.skipped_in_use, 9);
    assert!(!store.has(ids[0]));
    assert!(report.stuck.is_empty());
}

/// A pass that goes as far as the young end of the list leaves the next pass to start at the
/// oldest item: after a room-making that found every item in use, the oldest item turned unused
/// is let go before an item put on the list since, and is the first the kind is asked to let go.
/// Catches a cursor left on the youngest key, which hands the next pass the items added after it
/// (the most recently used) first.
#[test]
fn a_pass_that_reached_the_young_end_starts_the_next_at_the_oldest() {
    let (m, store, kind) = setup(11);
    let ids = store.fill(&m, kind, 10, 1);
    for id in &ids {
        store.heat(*id, true);
    }
    assert!(m.make_room(&Charge::of(Descriptors, 2)).nothing_left);
    store.heat(ids[0], false);
    let young = store.fill(&m, kind, 1, 11);
    let room = m.make_room(&Charge::of(Descriptors, 1));
    assert_eq!(room.freed, Charge::of(Descriptors, 2));
    let calls = store.calls();
    assert_eq!(calls[0], (vec![ids[0]], Descriptors));
    assert_eq!(calls[1], (young, Descriptors));
    assert_eq!(calls.len(), 2);
}

/// Dropping a lease releases its charge at once but takes no lock and leaves its place on the
/// list; the sweep takes the dead places out, also when no resource is pressed, and a pass that
/// meets a dead place takes it out. Catches a drop that locks (it runs under a kind's lock) and a
/// list that grows with every item ever registered.
#[test]
fn dead_leases_are_reaped_by_the_sweep_not_in_drop() {
    let (m, store, kind) = setup(u64::MAX);
    let ids = store.fill(&m, kind, 4, 1);
    let locks = m.inner_locks();
    for id in &ids[..3] {
        store.remove(*id);
    }
    assert_eq!(m.inner_locks(), locks);
    assert_eq!(held(&m, Memory), crate::MANAGER_ITEM_BYTES);
    assert_eq!(m.keys().len(), 4);
    assert_eq!(m.sweep(), SweepReport::default());
    assert_eq!(m.keys(), vec![(4, ids[3])]);
    assert_eq!(m.shared.dead.load(Ordering::SeqCst), 0);

    let (m, store, kind) = setup(10);
    let ids = store.fill(&m, kind, 11, 1);
    store.remove(ids[0]);
    let report = m.sweep();
    assert_eq!((report.let_go, report.examined), (2, 3));
    assert_eq!(m.keys().len(), 8);
    assert_eq!(m.shared.dead.load(Ordering::SeqCst), 0);
}

/// Every callback of the sweep runs with the manager's lock free: a kind's `in_use` and `let_go`
/// call the manager back (register an item, render, drop items, which reaps the list), and the
/// pressure callback looks at the lock too. Catches a callback run under the lock (it would
/// deadlock on the first call back).
#[test]
fn let_go_runs_with_no_manager_lock_held() {
    let manager: Arc<OnceLock<Manager>> = Arc::new(OnceLock::new());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (pressure_manager, pressure_seen) = (Arc::clone(&manager), Arc::clone(&seen));
    let (m, store, kind) = with(
        Manager::builder()
            .budget(Descriptors, 10, "test")
            .on_pressure(Arc::new(move |_: Resource| {
                let held = pressure_manager.get().is_some_and(Manager::inner_held);
                pressure_seen.lock().unwrap().push(held);
            })),
        64,
    );
    assert!(manager.set(m.clone()).is_ok());
    let ids = store.fill(&m, kind, 10, 1);
    assert_eq!(*seen.lock().unwrap(), vec![false]);
    let in_use_seen = Arc::new(AtomicBool::new(true));
    let (hook_m, hook_seen) = (m.clone(), Arc::clone(&in_use_seen));
    store.on_in_use(Arc::new(move |_: &[ItemRef]| {
        hook_seen.store(hook_m.inner_held(), Ordering::SeqCst);
    }));
    let added = Arc::new(Mutex::new(Vec::new()));
    let (hook_m, hook_store, hook_added) = (m.clone(), Arc::clone(&store), Arc::clone(&added));
    let tail = ids[4..].to_vec();
    store.on_let_go(Arc::new(move |items: &[ItemRef]| {
        assert!(!hook_m.inner_held());
        assert_eq!(items.len(), 2);
        for id in &tail {
            hook_store.remove(*id);
        }
        let id = hook_store.add(&hook_m, kind, Charge::of(Descriptors, 1), 20);
        hook_added.lock().unwrap().push(id);
        assert!(hook_m.render().contains("tierstore_resource_held"));
    }));
    let report = m.sweep();
    assert!(!in_use_seen.load(Ordering::SeqCst));
    assert_eq!(report.let_go, 2);
    let added = added.lock().unwrap()[0];
    // The six dropped in the callback were reaped by its registration, the two let go by the
    // settle; what is left is the two kept and the one added.
    assert_eq!(m.keys(), vec![(3, ids[2]), (4, ids[3]), (20, added)]);
    assert_eq!(m.shared.dead.load(Ordering::SeqCst), 0);
    assert_eq!(held(&m, Descriptors), 3);
}

/// An item taken into use after `in_use` answered (the kind lost the race to a holder) is answered
/// busy and stays where it was, counted as in use; with the race gone the item is let go again.
/// Catches a busy answer taken as let go (its charge would be released while it is held).
#[test]
fn a_lost_race_returns_busy_and_the_item_stays() {
    let (m, store, kind) = setup(10);
    let ids = store.fill(&m, kind, 10, 1);
    store.answer(ids[0], Some(LetGo::Busy));
    let report = m.sweep();
    assert_eq!((report.let_go, report.skipped_in_use), (2, 1));
    assert!(store.has(ids[0]));
    assert_eq!(m.keys()[0], (1, ids[0]));
    assert_eq!(held(&m, Descriptors), 8);
    store.answer(ids[0], None);
    for id in ids[3..].iter().copied().chain(store.fill(&m, kind, 2, 11)) {
        store.heat(id, true);
    }
    // Every item after the cursor is held; the pass wraps and finds the oldest free now.
    let report = m.sweep();
    assert_eq!((report.let_go, report.skipped_in_use), (1, 9));
    assert!(!store.has(ids[0]));
}

/// A kind is called once per batch with every item of it the batch holds: a kind of 3 items a
/// batch is called with 3 and then 1 for 4, and two kinds in one batch get one call each. Catches
/// a call per item (a lock hold per item in the kind) and a batch larger than the kind allows.
#[test]
fn batch_callbacks_get_one_call_per_batch() {
    let (m, store, kind) = with(Manager::builder().budget(Descriptors, 20, "test"), 3);
    let ids = store.fill(&m, kind, 20, 1);
    assert_eq!(m.sweep().let_go, 4);
    assert_eq!(
        store.calls(),
        vec![
            (ids[..3].to_vec(), Descriptors),
            (vec![ids[3]], Descriptors)
        ]
    );

    let (m, first, one) = setup(20);
    let second = Store::new(64);
    let two = m.register_kind(second.clone());
    let mut items = Vec::new();
    for stamp in 1..=10 {
        items.push(first.add(&m, one, Charge::of(Descriptors, 1), 2 * stamp - 1));
        items.push(second.add(&m, two, Charge::of(Descriptors, 1), 2 * stamp));
    }
    assert_eq!(m.sweep().let_go, 4);
    assert_eq!(first.calls(), vec![(vec![items[0], items[2]], Descriptors)]);
    assert_eq!(
        second.calls(),
        vec![(vec![items[1], items[3]], Descriptors)]
    );
}

/// The pressure callback is called once each time held crosses 90% upwards, by a fixed lease, a
/// reservation, an item or a lower budget, never again while it stays above, and again only after
/// held fell back to 90% or below, by a release or a raised budget. Catches a callback on every charge above the mark (a storm of
/// wake-ups) and one never armed again.
#[test]
fn pressure_callback_fires_once_per_crossing() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&calls);
    let m = Manager::builder()
        .budget(Descriptors, 10, "test")
        .on_pressure(Arc::new(move |r: Resource| seen.lock().unwrap().push(r)))
        .build();
    let count = || calls.lock().unwrap().len();
    let mut leases: Vec<_> = (0..9)
        .map(|_| m.fixed(Charge::of(Descriptors, 1)))
        .collect();
    assert_eq!(count(), 0);
    leases.push(m.fixed(Charge::of(Descriptors, 1)));
    assert_eq!(count(), 1);
    leases.push(m.fixed(Charge::of(Descriptors, 1)));
    leases.pop();
    assert_eq!(count(), 1);
    leases.pop();
    leases.push(m.fixed(Charge::of(Descriptors, 1)));
    assert_eq!(count(), 2);
    leases.truncate(8);
    let reservation = m.try_reserve(&Charge::of(Descriptors, 2)).unwrap();
    assert_eq!(count(), 3);
    drop(reservation);
    let store = Store::new(64);
    let kind = m.register_kind(store.clone());
    store.fill(&m, kind, 2, 1);
    assert_eq!(count(), 4);
    store.fill(&m, kind, 1, 3);
    drop(leases);
    m.set_budget(Descriptors, 3);
    assert_eq!(count(), 5);
    // A raised budget brings held below the mark with no release: the next crossing fires.
    m.set_budget(Descriptors, 10);
    let _more: Vec<_> = (0..7)
        .map(|_| m.fixed(Charge::of(Descriptors, 1)))
        .collect();
    assert_eq!(count(), 6);
    assert!(calls.lock().unwrap().iter().all(|r| *r == Descriptors));
}

/// The list holds an item only weakly: registering it and a sweep that examines it leave its
/// `Arc::strong_count` as it was. An item its kind answers gone while something still holds it
/// keeps its lease and its place, counts as let go (so the resource does not back off), and is
/// released when the last holder drops it. Catches a list that keeps items alive (in use by the
/// count, so never let go) or changes the count a kind reads as "in use".
#[test]
fn the_slab_does_not_change_the_items_arc_strong_count() {
    let (m, store, kind) = setup(1);
    let id = store.add(&m, kind, Charge::of(Descriptors, 1), 1);
    let item = store.item(id);
    assert_eq!(Arc::strong_count(&item), 2);
    store.heat(id, true);
    assert_eq!(m.sweep().skipped_in_use, 1);
    assert_eq!(Arc::strong_count(&item), 2);
    store.heat(id, false);
    m.note_unused();
    let weak: Weak<Item> = Arc::downgrade(&item);
    let report = m.sweep();
    assert_eq!(
        (report.let_go, report.freed.clone()),
        (1, vec![(Descriptors, 0)])
    );
    assert!(report.stuck.is_empty());
    assert_eq!(Arc::strong_count(&item), 1);
    assert_eq!(m.keys(), vec![(1, id)]);
    drop(item);
    assert!(weak.upgrade().is_none());
    assert_eq!(held(&m, Descriptors), 0);
}
