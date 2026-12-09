//! The edges of the list and the sweep: the scan cap after progress, two resources at once, an
//! empty list, each way out of the back-off, kept and short answers, items dropped while a batch
//! is out, unknown kinds, re-entered sweeps, listed leases, the census and memory.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, Weak};

use super::held;
use super::store::{Store, setup, with};
use crate::Resource::{CacheDisk, Descriptors, Memory};
use crate::{
    Charge, ItemId, ItemRef, KindId, Lease, LetGo, MANAGER_ITEM_BYTES, Manager, SCAN_CAP,
    SweepReport,
};

/// A pass that let go of something before it reached the scan cap is not stuck: the next pass
/// carries on from the cursor. Catches a cap taken as "nothing could be freed".
#[test]
fn scan_cap_reached_after_letting_go_is_not_stuck() {
    let n = SCAN_CAP as u64 + 10;
    let (m, store, kind) = setup(n);
    let ids = store.fill(&m, kind, n, 1);
    for id in &ids[1..] {
        store.heat(*id, true);
    }
    let report = m.sweep();
    assert_eq!((report.let_go, report.examined), (1, SCAN_CAP as u64));
    assert_eq!(report.freed, vec![(Descriptors, 1)]);
    assert!(report.stuck.is_empty());
    assert!(!m.row(Descriptors).sweep_stuck);
}

/// Two resources pressed at once are each swept in one call, each with its own items, and the
/// report says what each freed. Catches a sweep that stops after the first resource.
#[test]
fn two_resources_pressed_at_once_are_both_swept() {
    let (m, store, kind) = with(
        Manager::builder()
            .budget(Descriptors, 10, "test")
            .budget(CacheDisk, 100, "test"),
        64,
    );
    store.fill(&m, kind, 10, 1);
    for stamp in 11..=20 {
        store.add(&m, kind, Charge::of(CacheDisk, 10), stamp);
    }
    let report = m.sweep();
    assert_eq!(report.let_go, 4);
    assert_eq!(report.freed, vec![(Descriptors, 2), (CacheDisk, 20)]);
    let resources: Vec<_> = store.calls().into_iter().map(|(_, r)| r).collect();
    assert_eq!(resources, vec![Descriptors, CacheDisk]);
    assert_eq!((held(&m, Descriptors), held(&m, CacheDisk)), (8, 80));
}

/// A resource above the mark with nothing on the list (all of it held by fixed leases) has its
/// census run, examines nothing and backs off. Catches a pass that loops on an empty list.
#[test]
fn an_empty_list_above_the_mark_is_stuck() {
    let (m, store, _kind) = setup(10);
    let _fixed = m.fixed(Charge::of(Descriptors, 10));
    store.set_census(Charge::of(Descriptors, 4));
    let report = m.sweep();
    assert_eq!(
        report,
        SweepReport {
            freed: vec![(Descriptors, 0)],
            stuck: vec![Descriptors],
            ..SweepReport::default()
        }
    );
    assert_eq!(store.censuses(), vec![Descriptors]);
    assert_eq!(m.row(Descriptors).in_use, 14);
}

/// A manager whose sweep of descriptors backs off: ten held items and one fixed descriptor, of a
/// budget of 11.
fn stuck() -> (Manager, Arc<Store>, KindId, Lease) {
    let (m, store, kind) = setup(11);
    for id in store.fill(&m, kind, 10, 1) {
        store.heat(id, true);
    }
    let fixed = m.fixed(Charge::of(Descriptors, 1));
    assert_eq!(m.sweep().stuck, vec![Descriptors]);
    assert_eq!(m.sweep().examined, 0);
    (m, store, kind, fixed)
}

/// Whether the sweep scans again after `trigger`, which is handed the fixed lease and gives back
/// what it keeps of it (until after the sweep).
fn rescans_after(trigger: impl FnOnce(&Manager, &Store, KindId, Lease) -> Option<Lease>) -> bool {
    let (m, store, kind, fixed) = stuck();
    let _kept = trigger(&m, &store, kind, fixed);
    m.sweep().examined > 0
}

/// The back-off ends at each of its triggers: a release, an item turning unused, a budget change
/// (budget, share or carve-out) and a new item; a touch is none of them. Catches a trigger that
/// does not end it (the resource would stay full of items that could be let go).
#[test]
fn stuck_back_off_is_cleared_by_each_of_its_four_triggers() {
    assert!(rescans_after(|_, _, _, fixed| {
        drop(fixed);
        None
    }));
    assert!(rescans_after(|m, _, _, fixed| {
        m.note_unused();
        Some(fixed)
    }));
    assert!(rescans_after(|m, _, _, fixed| {
        m.set_budget(Descriptors, 11);
        Some(fixed)
    }));
    assert!(rescans_after(|m, _, _, fixed| {
        m.set_share(Descriptors, 1000);
        Some(fixed)
    }));
    assert!(rescans_after(|m, _, _, fixed| {
        m.carve(Descriptors, "test", 0);
        Some(fixed)
    }));
    assert!(rescans_after(|m, store, kind, fixed| {
        store.fill(m, kind, 1, 20);
        Some(fixed)
    }));
    assert!(!rescans_after(|_, _, _, fixed| {
        fixed.touch(30);
        Some(fixed)
    }));
}

/// A trigger that comes while a pass runs keeps the resource from backing off, though the pass
/// freed nothing. Catches a back-off set after the trigger that should have ended it (lost until
/// the next trigger).
#[test]
fn a_trigger_during_a_pass_keeps_the_resource_from_backing_off() {
    let (m, store, kind) = setup(10);
    for id in store.fill(&m, kind, 10, 1) {
        store.heat(id, true);
    }
    let hook_m = m.clone();
    store.on_in_use(Arc::new(move |_: &[ItemRef]| hook_m.note_unused()));
    let report = m.sweep();
    assert_eq!((report.let_go, report.skipped_in_use), (0, 10));
    assert!(report.stuck.is_empty());
    assert!(!m.row(Descriptors).sweep_stuck);
    assert_eq!(m.sweep().stuck, vec![Descriptors]);
}

/// Items a kind keeps stay at their place and free nothing: counted kept, and the resource backs
/// off. Catches a kept item taken off the list (its charge would never be let go again).
#[test]
fn a_kept_item_stays_at_its_place_and_frees_nothing() {
    let (m, store, kind) = setup(10);
    let ids = store.fill(&m, kind, 10, 1);
    for id in &ids {
        store.answer(*id, Some(LetGo::Kept));
    }
    let before = m.keys();
    let report = m.sweep();
    assert_eq!((report.kept, report.let_go), (10, 0));
    assert_eq!(report.stuck, vec![Descriptors]);
    assert_eq!(m.keys(), before);
}

/// A kind that answers fewer items than it was given keeps the ones it did not answer. Catches
/// unanswered items taken as let go.
#[test]
fn a_kind_that_answers_fewer_items_keeps_the_rest() {
    let (m, store, kind) = setup(10);
    let ids = store.fill(&m, kind, 10, 1);
    for id in &ids[1..] {
        store.answer(*id, Some(LetGo::Kept));
    }
    store.answer_short();
    let report = m.sweep();
    assert_eq!((report.let_go, report.kept), (1, 9));
    assert!(!store.has(ids[0]));
}

/// An item whose lease is dropped while its batch is out (here by the kind's own `in_use`) is
/// taken off the list when the batch settles. Catches a settle that puts a dead item back.
#[test]
fn an_item_dropped_while_leaving_is_taken_off_when_the_batch_settles() {
    let (m, store, kind) = setup(10);
    let ids = store.fill(&m, kind, 10, 1);
    store.heat(ids[0], true);
    let hook_store = Arc::clone(&store);
    store.on_in_use(Arc::new(move |items: &[ItemRef]| {
        hook_store.remove(items[0].id());
    }));
    let report = m.sweep();
    assert_eq!(report.let_go, 2);
    assert!(!m.keys().iter().any(|(_, id)| *id == ids[0]));
    assert_eq!(m.keys().len(), 8);
    assert_eq!(m.shared.dead.load(Ordering::SeqCst), 0);
}

/// An item registered under a kind this manager does not know (an id of another manager's) is
/// kept, one at a time, and the resource backs off. Catches an out-of-range kind indexed.
#[test]
fn an_item_of_a_kind_the_manager_does_not_know_is_kept() {
    let other = Manager::unlimited();
    other.register_kind(Store::new(64));
    // The second kind of the other manager: this one has only one.
    let foreign = other.register_kind(Store::new(64));
    let (m, store, _kind) = setup(2);
    let _held: Vec<_> = (1..=2)
        .map(|stamp| store.add(&m, foreign, Charge::of(Descriptors, 1), stamp))
        .collect();
    let report = m.sweep();
    assert_eq!((report.kept, report.let_go, report.examined), (2, 0, 2));
    assert_eq!(report.stuck, vec![Descriptors]);
    assert!(store.calls().is_empty());
}

/// A sweep started from inside a kind's callback passes over the resource the outer sweep is
/// letting go of, and over the items of the outer batch, and sweeps another pressed resource.
/// Catches two sweeps of one resource at once and an item in two batches (let go twice).
#[test]
fn a_sweep_from_a_callback_skips_the_resource_being_swept_and_its_batch() {
    let (m, store, kind) = with(
        Manager::builder()
            .budget(Descriptors, 10, "test")
            .budget(CacheDisk, 100, "test"),
        64,
    );
    let ids: Vec<_> = (1..=10)
        .map(|stamp| {
            store.add(
                &m,
                kind,
                Charge::of(Descriptors, 1).and(CacheDisk, 10),
                stamp,
            )
        })
        .collect();
    let inner = Arc::new(Mutex::new(None));
    let (hook_m, hook_inner) = (m.clone(), Arc::clone(&inner));
    store.on_let_go(Arc::new(move |_: &[ItemRef]| {
        *hook_inner.lock().unwrap() = Some(hook_m.sweep());
    }));
    let report = m.sweep();
    let inner = inner.lock().unwrap().clone().unwrap();
    assert_eq!(inner.freed, vec![(CacheDisk, 20)]);
    assert_eq!((inner.let_go, inner.examined), (2, 4));
    assert_eq!(report.let_go, 2);
    assert_eq!(report.freed, vec![(Descriptors, 4)]);
    assert_eq!(
        store.calls(),
        vec![
            (vec![ids[0], ids[1]], Descriptors),
            (vec![ids[2], ids[3]], CacheDisk)
        ]
    );
    assert_eq!(held(&m, CacheDisk), 60);
}

/// A kind's callback that panics ends that sweep but leaves the resource and the batch's items as
/// they were: the next sweep takes the resource again and lets go of items. Catches a resource
/// left marked as being swept (no sweep would take it again) and items left marked leaving.
#[test]
fn a_panic_in_a_kind_callback_leaves_the_resource_and_its_batch_sweepable() {
    let (m, store, kind) = setup(10);
    let ids = store.fill(&m, kind, 10, 1);
    store.on_let_go(Arc::new(|_: &[ItemRef]| panic!("the kind failed")));
    let swept = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| m.sweep()));
    assert!(swept.is_err());
    assert_eq!(m.keys().len(), 10);
    let report = m.sweep();
    assert_eq!(report.let_go, 2);
    assert_eq!(held(&m, Descriptors), 8);
    assert!(store.has(ids[0]) && store.has(ids[1]));
}

/// An item handle finds the item while it lives and is of the type asked, and nothing else.
/// Catches a handle that outlives its item or answers the wrong type.
#[test]
fn item_ref_finds_only_a_live_item_of_its_type() {
    let item: Arc<String> = Arc::new(String::from("pack"));
    let weak: Weak<String> = Arc::downgrade(&item);
    let item_ref = ItemRef::new(ItemId::new(7), weak);
    assert_eq!(item_ref.id(), ItemId::new(7));
    assert_eq!(
        item_ref.get::<String>().as_deref().map(String::as_str),
        Some("pack")
    );
    assert!(item_ref.get::<u64>().is_none());
    assert!(format!("{item_ref:?}").contains("ItemRef"));
    drop(item);
    assert!(item_ref.get::<String>().is_none());
}

/// A listed lease is held but not in use (its in-use part is the census's), charges the
/// manager's own bytes of memory, publishes each resize and shrink to the sweep, and releases it
/// all when dropped; a fixed lease has no id and its touch does nothing. Catches a listed item
/// counted in use (the sweep would see a full resource as unfreeable) or a resize the sweep never
/// sees.
#[test]
fn a_listed_lease_is_held_not_in_use_and_its_resize_reaches_the_sweep() {
    let (m, store, kind) = with(Manager::builder().budget(CacheDisk, 100, "test"), 64);
    let mut lease = m.register(kind, Weak::<()>::new(), Charge::of(Descriptors, 1), 5);
    assert!(lease.id().is_some());
    let row = m.row(Descriptors);
    assert_eq!((row.held, row.in_use), (1, 0));
    assert_eq!(held(&m, Memory), MANAGER_ITEM_BYTES);
    lease.resize(CacheDisk, 95);
    let row = m.row(CacheDisk);
    assert_eq!((row.held, row.in_use), (95, 0));
    let report = m.sweep();
    assert_eq!(report.freed, vec![(CacheDisk, 0)]);
    assert_eq!(store.asked(), vec![(lease.id().unwrap(), CacheDisk)]);
    lease.resize(CacheDisk, 50);
    lease.shrink_to(&Charge::of(Descriptors, 1));
    assert_eq!(lease.charge(), Charge::of(Descriptors, 1));
    assert_eq!(held(&m, CacheDisk), 0);
    drop(lease);
    assert_eq!((held(&m, Descriptors), held(&m, Memory)), (0, 0));
    let fixed = m.fixed(Charge::of(Descriptors, 1));
    fixed.touch(9);
    assert!(fixed.id().is_none());
}

/// The census runs only inside a sweep, once per pressed resource, and what it says is the
/// sampled part of in use and raises its peak. Catches a census on every export (a scan of every
/// item per scrape) and a census that does not reach the account.
#[test]
fn census_runs_only_inside_a_sweep_and_feeds_in_use_and_its_peak() {
    let (m, store, kind) = setup(10);
    store.set_census(Charge::of(Descriptors, 7).and(Memory, 1));
    store.fill(&m, kind, 9, 1);
    let _text = m.render();
    m.sweep();
    assert!(store.censuses().is_empty());
    store.fill(&m, kind, 1, 10);
    m.sweep();
    assert_eq!(store.censuses(), vec![Descriptors]);
    let row = m.row(Descriptors);
    assert_eq!((row.in_use, row.in_use_peak), (7, 7));
    store.set_census(Charge::of(Descriptors, 3));
    store.fill(&m, kind, 2, 11);
    m.sweep();
    let row = m.row(Descriptors);
    assert_eq!((row.in_use, row.in_use_peak), (3, 7));
}

/// Pressed on memory, the sweep counts each item's own memory and the manager's bytes for it, and
/// lets go of items that hold no memory of their own. Catches the manager's own overhead left out
/// of what an item frees.
#[test]
fn a_sweep_of_memory_counts_the_managers_own_bytes() {
    let budget = 10 * MANAGER_ITEM_BYTES + 100;
    let (m, store, kind) = with(Manager::builder().budget(Memory, budget, "test"), 64);
    store.add(&m, kind, Charge::of(Memory, 100), 1);
    store.fill(&m, kind, 9, 2);
    assert_eq!(held(&m, Memory), budget);
    let report = m.sweep();
    // 740 bytes down to 592: the first item frees 164, enough.
    assert_eq!(report.freed, vec![(Memory, 100 + MANAGER_ITEM_BYTES)]);
    assert_eq!(report.let_go, 1);
}
