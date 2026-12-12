//! Pools: an admitted request's charge kept for its owner, drawn on without refusal, refunded in
//! part or whole; and reservations released when dropped unused.

use super::held;
use super::queue::{d, manager, two};
use super::task::{Task, never};
use crate::Resource::{Descriptors, Memory};
use crate::{Charge, Owner};

/// A pooled owner's draws are never refused, not with the budget full and a request waiting,
/// nor beyond what its pool holds (charged over the budget); an owner with no pool draws
/// nothing. Catches a draw that queues or is refused, which would refuse a mount part way.
#[test]
fn drawing_from_a_pool_cannot_be_refused() {
    let m = manager(100);
    let owner = Owner(7);
    m.pool(owner, m.try_reserve(&d(30)).unwrap());
    let rest = m.try_reserve(&d(70)).unwrap();
    let ten = d(10);
    let mut waiting = Task::new(m.admit(&ten, never()));
    waiting.pending();
    let a = m.draw(owner, &d(10)).unwrap();
    let b = m.draw(owner, &d(25)).unwrap();
    assert_eq!((a.charge(), b.charge()), (d(10), d(25)));
    assert_eq!(held(&m, Descriptors), 105);
    assert!(m.draw(Owner(8), &d(1)).is_none());
    let row = m.row(Descriptors);
    assert_eq!((row.refusals, row.waits), (0, 1));
    drop((b, rest));
    assert_eq!(waiting.wakes(), 1);
    assert_eq!(held(&m, Descriptors), 20);
    drop(a);
    assert_eq!(waiting.ready().unwrap().charge(), ten);
}

/// A refund gives part of a pool back now, no more than the pool holds; `refund_pool` gives back
/// the rest and ends the pool; what was drawn is released with its reservation. Two reservations
/// pooled for one owner add up. Catches a refund that releases more than the pool held, and a
/// pool's surplus never given back.
#[test]
fn pool_refund_and_surplus_release() {
    let m = manager(100);
    let owner = Owner(1);
    m.pool(owner, m.reserve(&d(20)).unwrap());
    m.pool(owner, m.reserve(&d(10)).unwrap());
    assert_eq!(held(&m, Descriptors), 30);
    let drawn = m.draw(owner, &d(10)).unwrap();
    assert_eq!(held(&m, Descriptors), 30);
    m.refund(owner, &d(5));
    assert_eq!(held(&m, Descriptors), 25);
    m.refund(owner, &d(100));
    assert_eq!(held(&m, Descriptors), 10);
    m.refund(owner, &d(1));
    m.refund(Owner(2), &d(1));
    m.refund_pool(owner);
    assert_eq!(held(&m, Descriptors), 10);
    assert!(m.draw(owner, &d(1)).is_none());
    drop(drawn);
    assert_eq!(held(&m, Descriptors), 0);

    m.pool(owner, m.reserve(&d(30)).unwrap());
    let drawn = m.draw(owner, &d(10)).unwrap();
    m.refund_pool(owner);
    assert_eq!(held(&m, Descriptors), 10);
    m.refund_pool(Owner(9));
    drop(drawn);
    assert_eq!(held(&m, Descriptors), 0);
}

/// A reservation that is never used is released whole when dropped, whether it came from
/// `reserve`, `admit` at once, or a grant after waiting. Catches a reservation that leaks.
#[test]
fn unused_reservation_released_on_drop() {
    let m = manager(100);
    let forty = d(40);
    let reserved = m.reserve(&forty).unwrap();
    let admitted = Task::new(m.admit(&forty, never())).ready().unwrap();
    let mut waiting = Task::new(m.admit(&forty, never()));
    waiting.pending();
    assert_eq!(held(&m, Descriptors), 80);
    drop(reserved);
    let granted = waiting.ready().unwrap();
    assert_eq!(held(&m, Descriptors), 80);
    drop(admitted);
    drop(granted);
    let row = m.row(Descriptors);
    assert_eq!((row.held, row.in_use), (0, 0));
}

/// A pool of one resource drawn on for a charge of two: the pooled resource comes out of the
/// pool, and the other is charged beside it; a refund of a resource the pool does not hold gives
/// nothing back. Catches a draw that charges only what the pool holds, and a refund of room the
/// pool never had.
#[test]
fn a_draw_of_a_resource_the_pool_does_not_hold_charges_it_beside_the_pool() {
    let m = two();
    let owner = Owner(3);
    m.pool(owner, m.try_reserve(&Charge::of(Memory, 300)).unwrap());
    let both = d(10).and(Memory, 100);
    let drawn = m.draw(owner, &both).unwrap();
    assert_eq!(drawn.charge(), both);
    assert_eq!((held(&m, Descriptors), held(&m, Memory)), (10, 300));
    m.refund(owner, &d(10));
    assert_eq!((held(&m, Descriptors), held(&m, Memory)), (10, 300));
    m.refund_pool(owner);
    assert_eq!((held(&m, Descriptors), held(&m, Memory)), (10, 100));
    drop(drawn);
    assert_eq!((held(&m, Descriptors), held(&m, Memory)), (0, 0));
}

/// `pooled` says what an owner's pool holds after a draw and a refund, and `None` for an owner
/// with no pool and once its pool is ended. Catches an owner that cannot tell that a draw would
/// go beyond its pool, which the draw would then charge past the budget.
#[test]
fn pooled_says_what_a_pool_holds() {
    let m = manager(100);
    let owner = Owner(3);
    assert_eq!(m.pooled(owner), None);
    m.pool(owner, m.try_reserve(&d(30)).unwrap());
    let drawn = m.draw(owner, &d(10)).unwrap();
    assert_eq!(m.pooled(owner), Some(d(20)));
    m.refund(owner, &d(5));
    assert_eq!(m.pooled(owner), Some(d(15)));
    m.refund_pool(owner);
    assert_eq!(m.pooled(owner), None);
    drop(drawn);
    assert_eq!(held(&m, Descriptors), 0);
}

/// `take` moves all a reservation holds of one resource into a reservation of its own, nothing
/// charged again or released; each releases its own part when dropped; a resource it holds none
/// of gives an empty reservation. Catches a part released twice, or left in both reservations.
#[test]
fn take_moves_one_resource_out_of_a_reservation() {
    let m = two();
    let mut whole = m.try_reserve(&d(30).and(Memory, 40)).unwrap();
    let memory = whole.take(Memory);
    assert_eq!(
        (whole.charge(), memory.charge()),
        (d(30), Charge::of(Memory, 40))
    );
    assert_eq!((held(&m, Descriptors), held(&m, Memory)), (30, 40));
    assert!(whole.take(Memory).charge().is_empty());
    drop(memory);
    assert_eq!((held(&m, Descriptors), held(&m, Memory)), (30, 0));
    drop(whole);
    assert_eq!(held(&m, Descriptors), 0);
}
