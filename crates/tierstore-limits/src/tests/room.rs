//! `make_room` and `reserve`: what is let go to make room for one request, how much, and when a
//! request is refused.

use super::held;
use super::store::{setup, with};
use crate::Resource::{Descriptors, Memory};
use crate::{Charge, INLINE_BATCH, Manager, Refusal, RoomResult, SCAN_CAP, Why};

/// A charge of `n` descriptors.
fn d(n: u64) -> Charge {
    Charge::of(Descriptors, n)
}

/// With every one of 1000 descriptors held by unused items, a request for 5 lets go of the 5
/// least recently used and 16 more, in two calls to the kind, and stops there, far above the
/// sweep's 80% mark. Catches room made down to the low mark (an inline sweep), and room made with
/// no batch beyond the request.
#[test]
fn make_room_frees_the_minimum_plus_batch_not_to_80() {
    let (m, store, kind) = setup(1000);
    let ids = store.fill(&m, kind, 1000, 1);
    let room = m.make_room(&d(5));
    assert_eq!(
        room,
        RoomResult {
            freed: d(21),
            capped: false,
            nothing_left: false
        }
    );
    assert_eq!(held(&m, Descriptors), 1000 - 5 - INLINE_BATCH as u64);
    let calls = store.calls();
    assert_eq!(
        calls
            .iter()
            .map(|(items, _)| items.len())
            .collect::<Vec<_>>(),
        vec![5, INLINE_BATCH]
    );
    assert!(calls.iter().all(|(_, r)| *r == Descriptors));
    for (i, id) in ids.iter().enumerate() {
        assert_eq!(store.has(*id), i >= 21, "item used at {}", i + 1);
    }
    // Room for a request that fits already is not made.
    assert_eq!(m.make_room(&d(21)), RoomResult::default());
    assert_eq!(store.calls().len(), 2);
}

/// With every item in use, `make_room` lets go of nothing and says so, and `reserve` is refused
/// once, `Full`, with the numbers: the census it ran shows every held descriptor in use. Catches
/// an in-use item let go, a refusal without numbers, and a refusal counted per try.
#[test]
fn make_room_with_only_in_use_items_refuses_full_with_numbers() {
    let (m, store, kind) = setup(10);
    for id in store.fill(&m, kind, 10, 1) {
        store.heat(id, true);
    }
    store.set_census(d(10));
    assert_eq!(
        m.make_room(&d(2)),
        RoomResult {
            freed: Charge::EMPTY,
            capped: false,
            nothing_left: true
        }
    );
    let refusal = m.reserve(&d(2)).unwrap_err();
    assert_eq!(
        refusal,
        Refusal {
            resource: Descriptors,
            budget: 10,
            held: 10,
            needed: 2,
            in_use: 10,
            why: Why::Full
        }
    );
    assert_eq!(
        refusal.to_string(),
        "descriptors: budget 10, held 10 (10 in use), needed 2: every item that holds it is in use"
    );
    assert!(store.calls().is_empty());
    assert_eq!(store.censuses(), vec![Descriptors, Descriptors]);
    let row = m.row(Descriptors);
    assert_eq!((row.held, row.refusals, row.waits), (10, 1, 0));
}

/// A first call that examines its cap of items, all in use, is capped and not out of items: the
/// unused items past the cap are found by the next call, which goes on from where it stopped.
/// Catches a capped scan taken for "nothing left", which would refuse a request that has room.
#[test]
fn capped_make_room_with_unused_items_left_does_not_say_full() {
    let cap = SCAN_CAP as u64;
    let (m, store, kind) = setup(cap + 10);
    for id in store.fill(&m, kind, cap, 1) {
        store.heat(id, true);
    }
    store.fill(&m, kind, 10, cap + 1);
    assert_eq!(
        m.make_room(&d(1)),
        RoomResult {
            freed: Charge::EMPTY,
            capped: true,
            nothing_left: false
        }
    );
    assert!(store.calls().is_empty());
    assert!(m.make_room(&d(1)).freed.get(Descriptors) >= 1);
    assert_eq!(m.row(Descriptors).refusals, 0);
}

/// `reserve` goes on after a capped round that freed nothing and after one that freed part of
/// what it lacks, and gets its room in the round after: the request's own scan goes on past the
/// cap. Catches a reserve that gives up (or says `Full`) at the cap.
#[test]
fn reserve_goes_on_after_a_capped_round_with_and_without_progress() {
    let cap = SCAN_CAP as u64;
    // Without progress: the cap's worth of items in use, then one unused.
    let (m, store, kind) = setup(cap + 1);
    for id in store.fill(&m, kind, cap, 1) {
        store.heat(id, true);
    }
    let cold = store.fill(&m, kind, 1, cap + 1);
    let got = m.reserve(&d(1)).unwrap();
    assert!(!store.has(cold[0]));
    assert_eq!(
        (held(&m, Descriptors), m.row(Descriptors).refusals),
        (cap + 1, 0)
    );
    drop(got);

    // With progress: one unused item, the rest of the cap in use, then one unused again.
    let (m, store, kind) = setup(cap + 1);
    let first = store.fill(&m, kind, 1, 1);
    for id in store.fill(&m, kind, cap - 1, 2) {
        store.heat(id, true);
    }
    let last = store.fill(&m, kind, 1, cap + 1);
    let got = m.reserve(&d(2)).unwrap();
    assert!(!store.has(first[0]) && !store.has(last[0]));
    assert_eq!(
        (held(&m, Descriptors), m.row(Descriptors).refusals),
        (cap + 1, 0)
    );
    drop(got);
}

/// A request lacking what only items in use hold, on a list longer than the cap, is refused
/// `Full` once its scan has gone round every item, not at the cap. Catches a reserve that loops
/// forever over a list of items in use.
#[test]
fn reserve_refuses_full_only_after_going_round_every_item() {
    let cap = SCAN_CAP as u64;
    let (m, store, kind) = setup(cap + 4);
    for id in store.fill(&m, kind, cap + 4, 1) {
        store.heat(id, true);
    }
    let refusal = m.reserve(&d(1)).unwrap_err();
    assert_eq!((refusal.why, refusal.held), (Why::Full, cap + 4));
    // Each item was asked once per round it was met in: two rounds, every item at least once.
    assert!(store.asked().len() as u64 >= cap + 4);
    assert_eq!(m.row(Descriptors).refusals, 1);
}

/// For a charge of two resources, room is made only of the one that lacks room, and each
/// resource's items are asked about with that resource. Fewer unused items than the batch are
/// all let go, and no more is asked. Catches room made of a resource that fits, and the resource
/// lost on the way to the kind.
#[test]
fn make_room_frees_only_the_resources_the_request_lacks() {
    let (m, store, kind) = with(
        Manager::builder()
            .budget(Descriptors, 10, "test")
            .budget(Memory, 1_000_000, "test"),
        64,
    );
    store.fill(&m, kind, 10, 1);
    let charge = d(1).and(Memory, 100);
    let room = m.make_room(&charge);
    assert_eq!(room.freed, d(10));
    assert_eq!(held(&m, Descriptors), 0);
    assert!(store.calls().iter().all(|(_, r)| *r == Descriptors));
    let got = m.reserve(&charge).unwrap();
    assert_eq!(got.charge(), charge);
}
