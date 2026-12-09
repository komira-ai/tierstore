//! A charge: its one form, its arithmetic, its bound of parts.

use crate::Resource::{CacheDisk, Descriptors, Memory, Placements, Sources};
use crate::{Charge, MAX_PARTS};

/// Parts come out in the order of `Resource::ALL` whatever order they were added in, a resource
/// added twice is one part of the sum, and a resource not named reads 0. Catches a charge that
/// keeps two parts of one resource (charged twice) or whose equality depends on build order.
#[test]
fn parts_are_ordered_and_merged() {
    let charge = Charge::of(CacheDisk, 1)
        .and(Descriptors, 3)
        .and(Memory, 5)
        .and(Memory, 2);
    assert_eq!(
        charge.parts().collect::<Vec<_>>(),
        vec![(Descriptors, 3), (Memory, 7), (CacheDisk, 1)]
    );
    assert_eq!(charge.get(Memory), 7);
    assert_eq!(charge.get(Placements), 0);
    assert_eq!(
        Charge::of(Memory, 1).and(Descriptors, 2),
        Charge::of(Descriptors, 2).and(Memory, 1)
    );
}

/// A part of 0 is not kept, so a charge of nothing equals `EMPTY` however it was made. Catches a
/// zero part that would mark a resource as charged or make equal charges differ.
#[test]
fn a_part_of_zero_is_not_kept() {
    assert!(Charge::EMPTY.is_empty());
    assert_eq!(Charge::default(), Charge::EMPTY);
    assert!(Charge::of(Descriptors, 0).is_empty());
    assert!(Charge::of(Descriptors, 3).with(Descriptors, 0).is_empty());
    assert_eq!(
        Charge::of(Descriptors, 3).and(Memory, 0),
        Charge::of(Descriptors, 3)
    );
    assert!(!Charge::of(Descriptors, 1).is_empty());
}

/// `with` sets a part in place, wherever it sorts. Catches a set that adds to the part instead,
/// or loses the order.
#[test]
fn with_sets_a_part_wherever_it_sorts() {
    let charge = Charge::of(Descriptors, 1).and(CacheDisk, 1);
    assert_eq!(
        charge.with(Memory, 9).parts().collect::<Vec<_>>(),
        vec![(Descriptors, 1), (Memory, 9), (CacheDisk, 1)]
    );
    assert_eq!(
        charge.with(Descriptors, 4).parts().collect::<Vec<_>>(),
        vec![(Descriptors, 4), (CacheDisk, 1)]
    );
    assert_eq!(
        charge.with(Placements, 2).parts().collect::<Vec<_>>(),
        vec![(Descriptors, 1), (CacheDisk, 1), (Placements, 2)]
    );
}

/// Sums and differences saturate: no part wraps past `u64::MAX` or below 0, and a part that
/// reaches 0 goes. Catches a wrapped amount, which would charge or release billions.
#[test]
fn arithmetic_saturates() {
    let full = Charge::of(Descriptors, u64::MAX);
    assert_eq!(full.and(Descriptors, 5).get(Descriptors), u64::MAX);
    let a = Charge::of(Descriptors, 3).and(Memory, 10);
    let b = Charge::of(Memory, 4).and(CacheDisk, 2);
    assert_eq!(
        a.saturating_add(&b),
        Charge::of(Descriptors, 3).and(Memory, 14).and(CacheDisk, 2)
    );
    assert_eq!(
        a.saturating_sub(&b),
        Charge::of(Descriptors, 3).and(Memory, 6)
    );
    assert_eq!(b.saturating_sub(&a), Charge::of(CacheDisk, 2));
    assert_eq!(a.saturating_sub(&a), Charge::EMPTY);
    assert_eq!(a.min(&b), Charge::of(Memory, 4));
}

/// `covers` holds when every named part is at least as large here. Catches a split that would
/// take more than the reservation holds.
#[test]
fn covers_compares_every_named_part() {
    let a = Charge::of(Descriptors, 3).and(Memory, 10);
    assert!(a.covers(&Charge::of(Memory, 10)));
    assert!(a.covers(&Charge::EMPTY));
    assert!(!a.covers(&Charge::of(Memory, 11)));
    assert!(!a.covers(&Charge::of(CacheDisk, 1)));
}

/// A charge holds `MAX_PARTS` resources, and naming a fifth is refused loudly rather than
/// dropped. Catches a charge that silently forgets a resource it was asked to hold.
#[test]
#[should_panic(expected = "a charge names at most 4 resources")]
fn a_fifth_resource_is_refused() {
    let four = Charge::of(Descriptors, 1)
        .and(Memory, 1)
        .and(CacheDisk, 1)
        .and(Placements, 1);
    assert_eq!(four.parts().count(), MAX_PARTS);
    let _ = four.and(Sources, 1);
}
