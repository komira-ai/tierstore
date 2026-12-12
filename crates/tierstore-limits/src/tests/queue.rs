//! `admit`: a request is admitted whole, waits whole in its resource's first-in, first-out queue
//! and is granted by hand-off, or is refused with the numbers.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::held;
use super::store::with;
use super::task::{GiveUp, Task, never};
use crate::Resource::{Descriptors, Memory};
use crate::{Charge, Manager, Refusal, Reservation, Resource, Why};

/// A charge of `n` descriptors.
pub(super) fn d(n: u64) -> Charge {
    Charge::of(Descriptors, n)
}

/// A manager with a budget of `descriptors` and none of anything else.
pub(super) fn manager(descriptors: u64) -> Manager {
    Manager::builder()
        .budget(Descriptors, descriptors, "test")
        .build()
}

/// A manager with budgets of 100 descriptors and 1000 bytes of memory.
pub(super) fn two() -> Manager {
    Manager::builder()
        .budget(Descriptors, 100, "test")
        .budget(Memory, 1000, "test")
        .build()
}

/// Two requests of 60% each: the first is admitted, the second waits holding none of either
/// resource, and is granted the whole of it when the first is released, before it is polled
/// again. Catches a wake-up with no grant, and a grant of one resource of the two. (A waiter
/// that keeps the part that fitted is caught by
/// `a_request_lacking_only_its_second_resource_holds_none_of_the_first_while_it_waits`.)
#[test]
fn two_requests_of_60_percent_the_second_waits_whole_and_neither_holds_part() {
    let m = two();
    let both = Charge::of(Descriptors, 60).and(Memory, 600);
    let first = Task::new(m.admit(&both, never())).ready().unwrap();
    let mut second = Task::new(m.admit(&both, never()));
    second.pending();
    assert_eq!((held(&m, Descriptors), held(&m, Memory)), (60, 600));
    assert_eq!(m.waiting(Descriptors), (1, 60));
    assert_eq!(m.waiting(Memory), (1, 600));
    assert_eq!((m.row(Descriptors).waits, m.row(Memory).waits), (1, 0));
    drop(first);
    assert_eq!(second.wakes(), 1);
    assert_eq!((held(&m, Descriptors), held(&m, Memory)), (60, 600));
    assert_eq!(m.waiting(Descriptors), (0, 0));
    let got = second.ready().unwrap();
    assert_eq!(got.charge(), both);
    drop(got);
    assert_eq!((held(&m, Descriptors), held(&m, Memory)), (0, 0));
}

/// Three requests wait in the order they came; a head that does not fit yet blocks a smaller one
/// behind it (head-of-line, on purpose); each is granted in turn as room comes, and the request
/// that becomes head behind a grant and does not fit is woken to make room for itself. Catches a
/// queue served by size or out of order, a smaller request let past the head, and a new head
/// left asleep.
#[test]
fn waiters_are_served_in_arrival_order() {
    let m = manager(100);
    let mut hold = m.try_reserve(&d(100)).unwrap();
    let (twenty, ten) = (d(20), d(10));
    let mut first = Task::new(m.admit(&twenty, never()));
    let mut second = Task::new(m.admit(&ten, never()));
    let mut third = Task::new(m.admit(&ten, never()));
    first.pending();
    second.pending();
    third.pending();
    hold.refund(&d(10));
    assert_eq!((first.wakes(), second.wakes(), third.wakes()), (0, 0, 0));
    second.pending();
    hold.refund(&d(10));
    assert_eq!((first.wakes(), second.wakes(), third.wakes()), (1, 1, 0));
    let a = first.ready().unwrap();
    second.pending();
    hold.refund(&d(10));
    assert_eq!((second.wakes(), third.wakes()), (2, 1));
    let b = second.ready().unwrap();
    third.pending();
    drop(hold);
    assert_eq!(third.wakes(), 2);
    let c = third.ready().unwrap();
    assert_eq!(held(&m, Descriptors), 40);
    drop((a, b, c));
    assert_eq!(m.row(Descriptors).waits, 3);
}

/// `try_admit` charges a request whole when it fits beside what the waiting requests claim, and
/// otherwise charges nothing, counts no refusal and does not wait: the room a waiting head needs
/// is left to it, and room past every claim is taken. Catches a request that does not wait let
/// past the queue with the room of its head, and one counted as a refusal.
#[test]
fn try_admit_takes_only_the_room_no_waiting_request_claims() {
    let m = manager(100);
    let mut hold = m.try_reserve(&d(80)).unwrap();
    let thirty = d(30);
    let mut waiting = Task::new(m.admit(&thirty, never()));
    waiting.pending();
    assert!(m.try_admit(&d(10)).is_none());
    assert_eq!(
        (held(&m, Descriptors), m.row(Descriptors).refusals),
        (80, 0)
    );
    hold.refund(&d(50));
    let granted = waiting.ready().unwrap();
    assert_eq!(held(&m, Descriptors), 60);
    let taken = m.try_admit(&d(40)).unwrap();
    assert_eq!(taken.charge(), d(40));
    assert!(m.try_admit(&d(1)).is_none());
    let row = m.row(Descriptors);
    assert_eq!((row.held, row.waits, row.refusals), (100, 1, 0));
    drop((hold, granted, taken));
    assert_eq!(held(&m, Descriptors), 0);
}

/// A request that finds its queue at its limit is refused at once, once, naming the resource,
/// its budget, what is held and what it needed, and how full the queue is; a limit of 0 refuses
/// every request that would wait. Catches an unbounded queue and a refusal without its numbers.
#[test]
fn queue_full_is_refused_naming_budget_held_needed() {
    let m = Manager::builder()
        .budget(Descriptors, 100, "test")
        .queue_limit(1)
        .build();
    let _hold = m.try_reserve(&d(100)).unwrap();
    let (ten, twenty) = (d(10), d(20));
    let mut waiting = Task::new(m.admit(&ten, never()));
    waiting.pending();
    let refusal = Task::new(m.admit(&twenty, never())).ready().unwrap_err();
    assert_eq!(
        refusal,
        Refusal {
            resource: Descriptors,
            budget: 100,
            held: 100,
            needed: 20,
            in_use: 100,
            why: Why::QueueFull {
                waiting: 1,
                limit: 1
            }
        }
    );
    assert_eq!(
        refusal.to_string(),
        "descriptors: budget 100, held 100 (100 in use), needed 20: the queue of requests that \
         wait for it is full (1 waiting, limit 1)"
    );
    let row = m.row(Descriptors);
    assert_eq!((row.waits, row.refusals), (1, 1));
    assert_eq!(m.waiting(Descriptors), (1, 10));

    let none = Manager::builder()
        .budget(Descriptors, 100, "test")
        .queue_limit(0)
        .build();
    let _hold = none.try_reserve(&d(100)).unwrap();
    let refusal = Task::new(none.admit(&ten, never())).ready().unwrap_err();
    assert_eq!(
        refusal.why,
        Why::QueueFull {
            waiting: 0,
            limit: 0
        }
    );
    assert_eq!(
        (none.row(Descriptors).waits, none.waiting(Descriptors)),
        (0, (0, 0))
    );
}

/// A waiting request whose give-up future fires is refused `WaitedOut` with its numbers and
/// leaves its queue: a release after it takes no lock. Catches a wait with no end, and a
/// request left in its queue after it gave up.
#[test]
fn give_up_future_fires_waited_out() {
    let m = manager(100);
    let hold = m.try_reserve(&d(100)).unwrap();
    let give_up = GiveUp::new();
    let ten = d(10);
    let mut waiting = Task::new(m.admit(&ten, give_up.future()));
    waiting.pending();
    waiting.pending();
    give_up.fire();
    let refusal = waiting.ready().unwrap_err();
    assert_eq!(
        refusal,
        Refusal {
            resource: Descriptors,
            budget: 100,
            held: 100,
            needed: 10,
            in_use: 100,
            why: Why::WaitedOut
        }
    );
    assert_eq!(
        refusal.to_string(),
        "descriptors: budget 100, held 100 (100 in use), needed 10: the request waited for room \
         and gave up"
    );
    assert_eq!(m.waiting(Descriptors), (0, 0));
    let row = m.row(Descriptors);
    assert_eq!((row.waits, row.refusals), (1, 1));
    let locks = m.inner_locks();
    drop(hold);
    assert_eq!((m.inner_locks(), held(&m, Descriptors)), (locks, 0));
}

/// With no request waiting (the last one gave up and left), no release takes the manager's
/// lock: a refund, a reservation's drop, a fixed lease's, a listed lease's, a refused charge's
/// roll-back, an item turning unused and a budget change. Catches a release that locks to look
/// for waiters, and a count of waiters left behind by a request that left.
#[test]
fn release_with_no_waiters_takes_no_lock() {
    let (m, store, kind) = with(
        Manager::builder()
            .budget(Descriptors, 100, "test")
            .budget(Memory, 10, "test"),
        64,
    );
    let id = store.add(&m, kind, d(1), 1);
    store.heat(id, true);
    let mut reservation = m.try_reserve(&d(10)).unwrap();
    let lease = m.fixed(d(5));
    let full = m.try_reserve(&d(84)).unwrap();
    let give_up = GiveUp::new();
    let one = d(1);
    let mut waited = Task::new(m.admit(&one, give_up.future()));
    waited.pending();
    give_up.fire();
    assert_eq!(waited.ready().unwrap_err().why, Why::WaitedOut);
    let locks = m.inner_locks();
    drop(full);
    reservation.refund(&d(5));
    drop(reservation);
    drop(lease);
    store.remove(id);
    m.try_reserve(&d(1).and(Memory, 100)).unwrap_err();
    m.note_unused();
    m.set_budget(Descriptors, 200);
    m.set_share(Descriptors, 500);
    assert_eq!(m.inner_locks(), locks);
    assert_eq!(held(&m, Descriptors), 0);
}

/// A release that leaves the head short takes no lock and wakes nothing; the release that lets
/// it fit takes the lock once, grants it and wakes it. Catches a wake-up storm and a release
/// that misses the head.
#[test]
fn release_wakes_head_only_when_it_fits() {
    let m = manager(100);
    let mut holds: Vec<Reservation> = (0..10).map(|_| m.try_reserve(&d(10)).unwrap()).collect();
    let thirty = d(30);
    let mut head = Task::new(m.admit(&thirty, never()));
    head.pending();
    let locks = m.inner_locks();
    holds.pop();
    holds.pop();
    assert_eq!(
        (m.inner_locks(), head.wakes(), held(&m, Descriptors)),
        (locks, 0, 80)
    );
    let locks = m.inner_locks();
    holds.pop();
    assert_eq!(
        (m.inner_locks(), head.wakes(), held(&m, Descriptors)),
        (locks + 1, 1, 100)
    );
    assert_eq!(head.ready().unwrap().charge(), thirty);
}

/// A large head is not starved by small requests: one that does not wait is refused, `Claimed`,
/// though there is room for it alone; one that may wait queues behind it; the room a release
/// frees goes to the head by hand-off before anyone polls. Catches small requests that take room
/// as it frees, one by one, forever.
#[test]
fn small_requests_cannot_starve_a_large_head() {
    let m = manager(100);
    let mut hold = m.try_reserve(&d(50)).unwrap();
    let (sixty, ten) = (d(60), d(10));
    let mut large = Task::new(m.admit(&sixty, never()));
    large.pending();
    let refusal = m.reserve(&ten).unwrap_err();
    assert_eq!(
        refusal,
        Refusal {
            resource: Descriptors,
            budget: 100,
            held: 50,
            needed: 10,
            in_use: 50,
            why: Why::Claimed { claimed: 60 }
        }
    );
    assert_eq!(
        refusal.to_string(),
        "descriptors: budget 100, held 50 (50 in use), needed 10: requests that wait for it need \
         60 of it, and come first"
    );
    let mut small = Task::new(m.admit(&ten, never()));
    small.pending();
    hold.refund(&d(10));
    // The small one, head now and short, is woken to make room for itself, and finds none.
    assert_eq!(
        (held(&m, Descriptors), large.wakes(), small.wakes()),
        (100, 1, 1)
    );
    small.pending();
    // Full now, with a request waiting: a request that would not fit even alone is told `Full`.
    assert_eq!(m.reserve(&ten).unwrap_err().why, Why::Full);
    let got = large.ready().unwrap();
    drop(got);
    assert_eq!(small.wakes(), 2);
    assert_eq!(small.ready().unwrap().charge(), ten);
    let row = m.row(Descriptors);
    assert_eq!((row.waits, row.refusals), (2, 2));
}

/// A request that only in-use items could make room for waits; when items turn unused with no
/// release, `note_unused` wakes it to make room for itself, and it is admitted, though held never
/// went above 60% before it (so no crossing of the high mark and no sweep could have helped it).
/// Catches a head that is woken only by a release or a sweep.
#[test]
fn a_request_that_fits_only_after_items_turn_unused_is_admitted_without_a_90_percent_crossing() {
    let pressed = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&pressed);
    let (m, store, kind) = with(
        Manager::builder()
            .budget(Descriptors, 100, "test")
            .on_pressure(Arc::new(move |_: Resource| {
                counter.fetch_add(1, Ordering::SeqCst);
            })),
        64,
    );
    let ids = store.fill(&m, kind, 60, 1);
    for id in &ids {
        store.heat(*id, true);
    }
    let fifty = d(50);
    let mut waiting = Task::new(m.admit(&fifty, never()));
    waiting.pending();
    for id in &ids[..20] {
        store.heat(*id, false);
    }
    waiting.pending();
    assert_eq!(waiting.wakes(), 0);
    m.note_unused();
    assert_eq!(waiting.wakes(), 1);
    assert_eq!(
        (held(&m, Descriptors), pressed.load(Ordering::SeqCst)),
        (60, 0)
    );
    let got = waiting.ready().unwrap();
    assert_eq!(got.charge(), fifty);
    // The 10 it lacked and the 10 other unused items (fewer than the batch): 40 left, and its 50.
    assert_eq!(held(&m, Descriptors), 90);
    assert!(ids[..20].iter().all(|id| !store.has(*id)));
    assert!(ids[20..].iter().all(|id| store.has(*id)));
}

/// A request granted but dropped before it took the grant gives it back, and the room goes to
/// the next. Catches a grant lost with its request.
#[test]
fn cancelled_granted_waiter_returns_the_grant_and_wakes_the_next() {
    let m = manager(100);
    let hold = m.try_reserve(&d(100)).unwrap();
    let sixty = d(60);
    let mut first = Task::new(m.admit(&sixty, never()));
    let mut second = Task::new(m.admit(&sixty, never()));
    first.pending();
    second.pending();
    drop(hold);
    assert_eq!(
        (first.wakes(), second.wakes(), held(&m, Descriptors)),
        (1, 1, 60)
    );
    second.pending();
    drop(first);
    assert_eq!((second.wakes(), held(&m, Descriptors)), (2, 60));
    let got = second.ready().unwrap();
    assert_eq!(m.waiting(Descriptors), (0, 0));
    drop(got);
    assert_eq!(held(&m, Descriptors), 0);
}

/// When the head gives up, the new head is granted if it fits, and the one after it, now head,
/// is woken to make room for itself. Catches a queue stuck behind a head that left.
#[test]
fn cancelling_the_head_wakes_the_new_head() {
    let m = manager(100);
    let mut hold = m.try_reserve(&d(100)).unwrap();
    let (sixty, thirty, fifty) = (d(60), d(30), d(50));
    let mut head = Task::new(m.admit(&sixty, never()));
    let mut next = Task::new(m.admit(&thirty, never()));
    let mut last = Task::new(m.admit(&fifty, never()));
    head.pending();
    next.pending();
    last.pending();
    hold.refund(&d(40));
    assert_eq!(next.wakes(), 0);
    drop(head);
    assert_eq!(
        (next.wakes(), last.wakes(), held(&m, Descriptors)),
        (1, 1, 90)
    );
    last.pending();
    assert_eq!(next.ready().unwrap().charge(), thirty);
    assert_eq!(m.waiting(Descriptors), (1, 50));
}

/// A request waiting for memory does not hold up one that needs only descriptors, through
/// `admit` or `reserve`. Catches one queue for every resource.
#[test]
fn a_waiter_on_memory_does_not_block_one_that_needs_only_descriptors() {
    let m = two();
    let _memory = m.try_reserve(&Charge::of(Memory, 1000)).unwrap();
    let hundred = Charge::of(Memory, 100);
    let mut waiting = Task::new(m.admit(&hundred, never()));
    waiting.pending();
    let ten = d(10);
    let a = Task::new(m.admit(&ten, never())).ready().unwrap();
    let b = m.reserve(&ten).unwrap();
    assert_eq!(held(&m, Descriptors), 20);
    assert_eq!((m.row(Memory).waits, m.row(Descriptors).waits), (1, 0));
    drop((a, b));
    waiting.pending();
}

/// Raising a share, a budget or giving back a carve-out grants the waiting requests the room it
/// makes. Catches waiters that only a release wakes.
#[test]
fn set_share_raising_the_budget_wakes_waiters() {
    let m = manager(100);
    m.set_share(Descriptors, 500);
    let _hold = m.try_reserve(&d(50)).unwrap();
    let thirty = d(30);
    let mut first = Task::new(m.admit(&thirty, never()));
    first.pending();
    m.set_share(Descriptors, 1000);
    assert_eq!((first.wakes(), held(&m, Descriptors)), (1, 80));
    let _first = first.ready().unwrap();
    let mut second = Task::new(m.admit(&thirty, never()));
    second.pending();
    m.set_budget(Descriptors, 110);
    assert_eq!((second.wakes(), held(&m, Descriptors)), (1, 110));
    let _second = second.ready().unwrap();
    m.carve(Descriptors, "test", 30);
    m.set_budget(Descriptors, 140);
    let mut third = Task::new(m.admit(&thirty, never()));
    third.pending();
    m.carve(Descriptors, "test", 0);
    assert_eq!((third.wakes(), held(&m, Descriptors)), (1, 140));
}

/// A request for more of a resource than its admission limit holds with nothing held is refused
/// at once, `full`, naming that resource with the limit as its budget, and counted; one within
/// every limit passes whatever is held, and one for a resource with no budget is never refused
/// here. The limit is the budget times the admission limit, times the share, less carve-outs.
/// Catches a check against the budget alone (900 of 1000 is let wait for nothing) and a check
/// against what is free now (a request that fits after a release is refused).
#[test]
fn refuse_beyond_limit_refuses_only_what_cannot_fit_with_nothing_held() {
    let m = Manager::builder()
        .budget(Descriptors, 1000, "test")
        .admit_permille(Descriptors, 900)
        .budget(Memory, 1000, "test")
        .build();
    let _held = m.try_reserve(&d(800)).unwrap();
    assert_eq!(m.refuse_beyond_limit(&d(900).and(Memory, 1000)), Ok(()));
    assert_eq!(
        m.refuse_beyond_limit(&Charge::of(Resource::Placements, 5)),
        Ok(())
    );
    let over = d(901).and(Memory, 10);
    let refusal = Refusal {
        resource: Descriptors,
        budget: 900,
        held: 800,
        in_use: 800,
        needed: 901,
        why: Why::Full,
    };
    assert_eq!(m.refuse_beyond_limit(&over), Err(refusal));
    assert_eq!(m.row(Descriptors).refusals, 1);
    m.set_share(Descriptors, 500);
    m.carve(Descriptors, "test", 50);
    let beyond = Refusal {
        resource: Descriptors,
        budget: 405,
        held: 800,
        in_use: 800,
        needed: 406,
        why: Why::Full,
    };
    assert_eq!(m.refuse_beyond_limit(&d(405)), Ok(()));
    assert_eq!(m.refuse_beyond_limit(&d(406)), Err(beyond));
    assert_eq!(m.row(Memory).refusals, 0);
}
