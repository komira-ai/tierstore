//! Fixed leases and reservations: what each holds, what its drop releases, and that neither takes
//! the manager's lock.

use std::sync::Weak;

use super::held;
use super::store::{setup, with};
use crate::Resource::{CacheDisk, Descriptors, Memory, Placements};
use crate::{Charge, MANAGER_ITEM_BYTES, Manager};

/// A manager with a budget of 10 descriptors, 1000 bytes and 10 cache bytes.
fn manager() -> Manager {
    Manager::builder()
        .budget(Descriptors, 10, "test")
        .budget(Memory, 1000, "test")
        .budget(CacheDisk, 10, "test")
        .build()
}

/// Dropping a lease releases its charge and nothing of another lease's, held and in use alike.
/// Catches a drop that releases too little (a leak that fills the budget) or too much.
#[test]
fn lease_drop_releases_exactly_what_was_charged() {
    let m = manager();
    let first = m.fixed(Charge::of(Descriptors, 3).and(Memory, 100));
    let second = m.fixed(Charge::of(Descriptors, 2));
    assert_eq!((held(&m, Descriptors), held(&m, Memory)), (5, 100));
    drop(first);
    let row = m.row(Descriptors);
    assert_eq!((row.held, row.in_use), (2, 2));
    assert_eq!(held(&m, Memory), 0);
    assert_eq!(second.charge(), Charge::of(Descriptors, 2));
    drop(second);
    assert_eq!(held(&m, Descriptors), 0);
}

/// Making, resizing, shrinking and dropping fixed leases and reservations never takes the
/// manager's lock, so each may run under an owner's store lock. Catches a release path that
/// locks (a lock-order inversion with the sweep of the next steps).
#[test]
fn fixed_lease_drop_takes_no_lock() {
    let m = manager();
    let lease = m
        .try_reserve(&Charge::of(Descriptors, 2))
        .unwrap()
        .into_fixed();
    lease.resize(Memory, 50);
    lease.shrink_to(&Charge::of(Memory, 10));
    let other = m.fixed(Charge::of(CacheDisk, 1));
    let mut reservation = m.try_reserve(&Charge::of(Descriptors, 4)).unwrap();
    let part = reservation.split(&Charge::of(Descriptors, 1)).unwrap();
    reservation.refund(&Charge::of(Descriptors, 1));
    m.set_share(Descriptors, 900);
    m.set_budget(Descriptors, 20);
    m.set_in_use(Memory, 1);
    m.adopt(Placements);
    drop((lease, other, reservation, part));
    assert_eq!(m.inner_locks(), 0);
    assert_eq!(held(&m, Descriptors), 0);
}

/// `shrink_to` keeps each resource down to its amount in the kept charge, drops the resources it
/// does not name, and never grows one. Catches a shrink that keeps an unnamed part, or charges a
/// named one the lease did not hold.
#[test]
fn shrink_to_keeps_only_the_named_charge() {
    let m = manager();
    let lease = m.fixed(
        Charge::of(Descriptors, 3)
            .and(Memory, 100)
            .and(CacheDisk, 5),
    );
    lease.shrink_to(&Charge::of(Memory, 40).and(Placements, 9));
    assert_eq!(lease.charge(), Charge::of(Memory, 40));
    assert_eq!(
        [Descriptors, Memory, CacheDisk, Placements].map(|r| held(&m, r)),
        [0, 40, 0, 0]
    );
    drop(lease);
    assert_eq!(held(&m, Memory), 0);
}

/// `resize` charges or releases the difference whatever the budget (the item already holds it),
/// adds a resource the lease did not name, and removes a part set to 0. Catches a resize that
/// adds the new amount instead of the difference.
#[test]
fn resize_charges_and_releases_the_difference() {
    let m = manager();
    let lease = m.fixed(Charge::of(CacheDisk, 5));
    lease.resize(CacheDisk, 20);
    assert_eq!(held(&m, CacheDisk), 20);
    lease.resize(CacheDisk, 7);
    assert_eq!(held(&m, CacheDisk), 7);
    lease.resize(Descriptors, 2);
    assert_eq!(lease.charge(), Charge::of(Descriptors, 2).and(CacheDisk, 7));
    lease.resize(CacheDisk, 0);
    assert_eq!(lease.charge(), Charge::of(Descriptors, 2));
    assert_eq!((held(&m, CacheDisk), held(&m, Descriptors)), (0, 2));
}

/// `split` moves part of a reservation into one of its own with no change to the accounts, and
/// refuses to move more than it holds; each part releases its own on drop. Catches a split that
/// charges twice or lets a part outlive the charge it took.
#[test]
fn split_moves_a_part_only_when_held() {
    let m = manager();
    let mut whole = m
        .try_reserve(&Charge::of(Descriptors, 4).and(Memory, 100))
        .unwrap();
    let part = whole
        .split(&Charge::of(Descriptors, 1).and(Memory, 40))
        .unwrap();
    assert_eq!(part.charge(), Charge::of(Descriptors, 1).and(Memory, 40));
    assert_eq!(whole.charge(), Charge::of(Descriptors, 3).and(Memory, 60));
    assert_eq!((held(&m, Descriptors), held(&m, Memory)), (4, 100));
    assert!(whole.split(&Charge::of(Descriptors, 10)).is_none());
    assert_eq!(whole.charge(), Charge::of(Descriptors, 3).and(Memory, 60));
    drop(part);
    assert_eq!((held(&m, Descriptors), held(&m, Memory)), (3, 60));
    drop(whole);
    assert_eq!((held(&m, Descriptors), held(&m, Memory)), (0, 0));
}

/// `refund` releases at most what the reservation holds of each resource, and the drop then
/// releases only the rest. Catches a refund of more than was held (an account below zero).
#[test]
fn refund_releases_at_most_what_is_held() {
    let m = manager();
    let mut reservation = m
        .try_reserve(&Charge::of(Descriptors, 4).and(Memory, 100))
        .unwrap();
    reservation.refund(
        &Charge::of(Descriptors, 1)
            .and(Memory, 500)
            .and(Placements, 3),
    );
    assert_eq!(reservation.charge(), Charge::of(Descriptors, 3));
    assert_eq!(
        [Descriptors, Memory, Placements].map(|r| held(&m, r)),
        [3, 0, 0]
    );
    drop(reservation);
    assert_eq!(held(&m, Descriptors), 0);
}

/// A reservation made a fixed lease keeps its charge, charged once. Catches a hand-over that
/// releases the reservation and charges the lease again (a moment over the budget, or a double
/// charge).
#[test]
fn into_fixed_charges_nothing_again() {
    let m = manager();
    let lease = m
        .try_reserve(&Charge::of(Descriptors, 4))
        .unwrap()
        .into_fixed();
    assert_eq!(held(&m, Descriptors), 4);
    assert_eq!(lease.charge(), Charge::of(Descriptors, 4));
    assert_eq!(
        format!("{lease:?}"),
        "Lease { charge: Charge { parts: [Some((Descriptors, 4)), None, None, None] } }"
    );
    drop(lease);
    assert_eq!(held(&m, Descriptors), 0);
    let reservation = m.try_reserve(&Charge::of(Memory, 1)).unwrap();
    assert_eq!(
        format!("{reservation:?}"),
        "Reservation { charge: Charge { parts: [Some((Memory, 1)), None, None, None] } }"
    );
}

/// A listed lease its owner marks in use counts its whole charge in use exactly, once however
/// often it is marked, and so do its resizes and shrinks while it is marked; unmarked, it is held
/// and not in use again, and a drop while marked releases both. Catches an item a holder holds
/// counted only at the next census (an in-use gauge that lags the holders), a mark counted twice,
/// and a drop that leaves `in_use` above `held`.
#[test]
fn a_listed_lease_marked_in_use_counts_in_use_exactly_until_unmarked() {
    let (m, _store, kind) = with(
        Manager::builder()
            .budget(Descriptors, 10, "test")
            .budget(Memory, 1000, "test")
            .budget(CacheDisk, 10, "test"),
        64,
    );
    let in_use = |r| m.row(r).in_use;
    let lease = m.register(
        kind,
        Weak::<()>::new(),
        Charge::of(Descriptors, 3).and(Memory, 100),
        7,
    );
    assert_eq!((in_use(Descriptors), in_use(Memory)), (0, 0));
    lease.set_in_use(true);
    lease.set_in_use(true);
    assert_eq!((in_use(Descriptors), in_use(Memory)), (3, 100));
    lease.resize(Descriptors, 5);
    lease.resize(CacheDisk, 4);
    assert_eq!((in_use(Descriptors), in_use(CacheDisk)), (5, 4));
    assert_eq!(held(&m, CacheDisk), 4);
    lease.shrink_to(&Charge::of(Descriptors, 2).and(Memory, 100));
    assert_eq!((in_use(Descriptors), in_use(CacheDisk)), (2, 0));
    lease.set_in_use(false);
    lease.set_in_use(false);
    assert_eq!((in_use(Descriptors), in_use(Memory)), (0, 0));
    assert_eq!(
        (held(&m, Descriptors), held(&m, Memory)),
        (2, 100 + MANAGER_ITEM_BYTES)
    );
    lease.set_in_use(true);
    drop(lease);
    let row = m.row(Descriptors);
    assert_eq!((row.held, row.in_use, row.in_use_peak), (0, 0, 5));
    assert_eq!((held(&m, Memory), in_use(Memory)), (0, 0));
}

/// Unmarking a lease ends the back-off of a sweep that found every item in use, as an item
/// turning unused does: the next sweep lets the item go. Catches an unmark that leaves the sweep
/// stuck until some other release.
#[test]
fn unmarking_a_lease_ends_the_sweeps_back_off() {
    let (m, store, kind) = setup(10);
    let id = store.add(&m, kind, Charge::of(Descriptors, 10), 1);
    store.heat(id, true);
    assert_eq!(m.sweep().stuck, vec![Descriptors]);
    assert!(m.row(Descriptors).sweep_stuck);
    store.heat(id, false);
    store.item(id).lease.set_in_use(true);
    store.item(id).lease.set_in_use(false);
    assert!(!m.row(Descriptors).sweep_stuck);
    assert_eq!(m.sweep().let_go, 1);
}

/// A listed lease's stamp is the latest of its registration and its touches, and a fixed lease
/// has none; marking a fixed lease changes nothing (it is in use whole already). Catches a stamp
/// that goes back on an older touch, and a fixed lease counted in use twice.
#[test]
fn a_listed_lease_has_the_stamp_of_its_last_touch_and_a_fixed_one_none() {
    let (m, _store, kind) = setup(10);
    let lease = m.register(kind, Weak::<()>::new(), Charge::of(Descriptors, 1), 7);
    assert_eq!(lease.stamp(), Some(7));
    lease.touch(5);
    assert_eq!(lease.stamp(), Some(7));
    lease.touch(9);
    assert_eq!(lease.stamp(), Some(9));
    let fixed = m.fixed(Charge::of(Descriptors, 2));
    assert_eq!(fixed.stamp(), None);
    fixed.set_in_use(false);
    fixed.set_in_use(true);
    let row = m.row(Descriptors);
    assert_eq!((row.held, row.in_use), (3, 2));
}
