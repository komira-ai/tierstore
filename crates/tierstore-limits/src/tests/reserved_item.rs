//! A reservation made into the lease of an item on the list ([`Reservation::into_lease`]), and a
//! try that counts no refusal ([`Manager::try_reserve_uncounted`]): the two calls of a caller
//! that admits an item within the budgets under its own lock and makes room for it when it is
//! over.

use std::sync::Weak;

use super::held;
use super::store::setup;
use crate::Resource::{Descriptors, Memory};
use crate::{Charge, LetGo, MANAGER_ITEM_BYTES, Over};

/// A reservation of 3 descriptors and 10 bytes, made the lease of an item, keeps them held and no
/// longer in use (an item on the list is in use only as its kind says), adds the manager's own
/// bytes for the item, keeps its stamp, is offered to the kind when room is made, and releases
/// all of it when dropped. Catches a lease charged again beside the reservation (held twice what
/// the item holds), a charge left counted in use (the item could never be let go), and an item
/// that is not on the list.
#[test]
fn a_reservation_made_a_lease_moves_its_charge_to_the_list_without_charging_it_again() {
    let (m, store, kind) = setup(6);
    let charge = Charge::of(Descriptors, 3).and(Memory, 10);
    let reserved = m.try_reserve(&charge).unwrap();
    let row = m.row(Descriptors);
    assert_eq!((row.held, row.in_use, row.in_use_peak), (3, 3, 3));
    let lease = reserved.into_lease((kind, Weak::<()>::new()), 5);
    assert_eq!(lease.charge(), charge);
    assert_eq!(lease.stamp(), Some(5));
    let row = m.row(Descriptors);
    assert_eq!((row.held, row.in_use, row.in_use_peak), (3, 0, 3));
    let row = m.row(Memory);
    assert_eq!((row.held, row.in_use), (10 + MANAGER_ITEM_BYTES, 0));
    let id = lease.id().unwrap();
    store.answer(id, Some(LetGo::Kept));
    let room = m.make_room(&Charge::of(Descriptors, 6));
    assert!(room.nothing_left, "{room:?}");
    assert_eq!(store.asked(), vec![(id, Descriptors)]);
    drop(lease);
    assert_eq!((held(&m, Descriptors), held(&m, Memory)), (0, 0));
}

/// A charge over its budget is told `Over` with its numbers by both tries, but only
/// `try_reserve` counts a refusal; one that fits is charged in use, with its peak, as by
/// `try_reserve`. Catches an uncounted try that counts (a request that made room and was let in
/// would show as refused) and one that charges nothing or forgets the peak.
#[test]
fn try_reserve_uncounted_counts_no_refusal_and_charges_as_try_reserve() {
    let (m, _store, _kind) = setup(2);
    let over = Over {
        resource: Descriptors,
        budget: 2,
        held: 0,
        needed: 3,
        in_use: 0,
    };
    let three = Charge::of(Descriptors, 3);
    assert_eq!(m.try_reserve_uncounted(&three).unwrap_err(), over);
    assert_eq!(m.row(Descriptors).refusals, 0);
    assert_eq!(m.try_reserve(&three).unwrap_err(), over);
    assert_eq!(m.row(Descriptors).refusals, 1);
    let two = m
        .try_reserve_uncounted(&Charge::of(Descriptors, 2))
        .unwrap();
    let row = m.row(Descriptors);
    assert_eq!((row.held, row.in_use, row.in_use_peak), (2, 2, 2));
    assert_eq!(row.refusals, 1);
    drop(two);
    assert_eq!(held(&m, Descriptors), 0);
}
