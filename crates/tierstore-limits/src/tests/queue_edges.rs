//! `admit` at its edges: requests that leave before they are woken, charges of two resources,
//! runners that hold or drop the room-making, giving up while room is made, and the wake-ups of
//! a sweep.

use std::sync::Arc;

use super::held;
use super::queue::{d, manager, two};
use super::store::{setup, with};
use super::task::{GiveUp, Held, Lost, Task, never};
use crate::Resource::{CacheDisk, Descriptors, Memory};
use crate::{Charge, Manager, Why};

/// A request behind the head that leaves wakes nobody; the head that leaves last empties the
/// queue, and a release after takes no lock. Catches a request left in its queue when its future
/// is dropped.
#[test]
fn a_waiter_dropped_before_it_is_woken_leaves_its_queue() {
    let m = manager(100);
    let hold = m.try_reserve(&d(100)).unwrap();
    let (ten, twenty) = (d(10), d(20));
    let mut head = Task::new(m.admit(&ten, never()));
    let mut behind = Task::new(m.admit(&twenty, never()));
    head.pending();
    behind.pending();
    drop(behind);
    assert_eq!((head.wakes(), m.waiting(Descriptors)), (0, (1, 10)));
    drop(head);
    assert_eq!(m.waiting(Descriptors), (0, 0));
    let locks = m.inner_locks();
    drop(hold);
    assert_eq!((m.inner_locks(), held(&m, Descriptors)), (locks, 0));
    assert_eq!(m.row(Descriptors).refusals, 0);
}

/// A request lacking two resources waits in the queue of the first, holding neither; room in
/// one alone grants nothing, and takes no lock; a request that fits beside what it claims is let
/// in meanwhile; room in both grants it. Catches a grant of part of a charge, and a head whose
/// fit is judged by its queue's resource alone.
#[test]
fn a_request_lacking_two_resources_waits_in_the_queue_of_the_first_and_needs_both() {
    let m = two();
    let descriptors = m.try_reserve(&d(100)).unwrap();
    let memory = m.try_reserve(&Charge::of(Memory, 1000)).unwrap();
    let both = d(10).and(Memory, 100);
    let mut waiting = Task::new(m.admit(&both, never()));
    waiting.pending();
    assert_eq!((m.row(Descriptors).waits, m.row(Memory).waits), (1, 0));
    let locks = m.inner_locks();
    drop(descriptors);
    assert_eq!((m.inner_locks(), waiting.wakes()), (locks, 0));
    assert_eq!(held(&m, Descriptors), 0);
    let fifty = d(50);
    let beside = Task::new(m.admit(&fifty, never())).ready().unwrap();
    drop(memory);
    assert_eq!(waiting.wakes(), 1);
    assert_eq!((held(&m, Descriptors), held(&m, Memory)), (60, 100));
    assert_eq!(waiting.ready().unwrap().charge(), both);
    drop(beside);
}

/// A head that came later, in another queue, does not take a resource an older waiting head
/// needs, even when its own charge fits, and a release that only it would fit takes no lock:
/// both are granted, in order, once the older one fits. Catches small requests in one queue
/// starving a large one in another.
#[test]
fn a_younger_head_does_not_take_what_an_older_head_of_another_queue_needs() {
    let m = two();
    let descriptors = m.try_reserve(&d(100)).unwrap();
    let memory = m.try_reserve(&Charge::of(Memory, 940)).unwrap();
    let large = Charge::of(Memory, 100);
    let mut older = Task::new(m.admit(&large, never()));
    older.pending();
    let small = d(1).and(Memory, 5);
    let mut younger = Task::new(m.admit(&small, never()));
    younger.pending();
    assert_eq!((m.row(Memory).waits, m.row(Descriptors).waits), (1, 1));
    let locks = m.inner_locks();
    drop(descriptors);
    // The younger head is blocked behind the older: the release does not even take the lock.
    assert_eq!(
        (m.inner_locks(), older.wakes(), younger.wakes()),
        (locks, 0, 0)
    );
    assert_eq!((held(&m, Descriptors), held(&m, Memory)), (0, 940));
    drop(memory);
    assert_eq!((older.wakes(), younger.wakes()), (1, 1));
    assert_eq!((held(&m, Descriptors), held(&m, Memory)), (1, 105));
    assert_eq!(older.ready().unwrap().charge(), large);
    assert_eq!(younger.ready().unwrap().charge(), small);
}

/// A request whose first resource fits and whose second does not waits in the queue of the
/// second, and holds none of the first while it waits (the part charged when it joined is
/// rolled back). Catches a waiter that keeps the part that fitted.
#[test]
fn a_request_lacking_only_its_second_resource_holds_none_of_the_first_while_it_waits() {
    let m = two();
    let memory = m.try_reserve(&Charge::of(Memory, 1000)).unwrap();
    let both = d(10).and(Memory, 100);
    let mut waiting = Task::new(m.admit(&both, never()));
    waiting.pending();
    assert_eq!((m.row(Descriptors).waits, m.row(Memory).waits), (0, 1));
    assert_eq!(
        (held(&m, Descriptors), m.waiting(Descriptors)),
        (0, (1, 10))
    );
    drop(memory);
    let got = waiting.ready().unwrap();
    assert_eq!(got.charge(), both);
    assert_eq!((held(&m, Descriptors), held(&m, Memory)), (10, 100));
}

/// A runner that drops the room-making job leaves the request to wait as one that found no room,
/// and it is granted when room comes. Catches a request lost with its job.
#[test]
fn a_runner_that_drops_the_job_leaves_the_request_waiting() {
    let m = Manager::builder()
        .budget(Descriptors, 100, "test")
        .blocking(Arc::new(Lost))
        .build();
    let hold = m.try_reserve(&d(100)).unwrap();
    let ten = d(10);
    let mut waiting = Task::new(m.admit(&ten, never()));
    waiting.pending();
    assert_eq!(m.waiting(Descriptors), (1, 10));
    drop(hold);
    assert_eq!(waiting.ready().unwrap().charge(), ten);
}

/// A request that gives up while its room is still being made is refused `WaitedOut` and never
/// joins a queue; the job, run later, leaves nothing charged. Catches a request queued after it
/// gave up.
#[test]
fn giving_up_while_room_is_made_refuses_waited_out_and_never_queues() {
    let runner = Arc::new(Held::default());
    let m = Manager::builder()
        .budget(Descriptors, 100, "test")
        .blocking(runner.clone())
        .build();
    let _hold = m.try_reserve(&d(100)).unwrap();
    let give_up = GiveUp::new();
    let ten = d(10);
    let mut waiting = Task::new(m.admit(&ten, give_up.future()));
    waiting.pending();
    assert_eq!(runner.held(), 1);
    give_up.fire();
    assert_eq!(waiting.ready().unwrap_err().why, Why::WaitedOut);
    runner.run_all();
    let row = m.row(Descriptors);
    assert_eq!((row.held, row.waits, row.refusals), (100, 0, 1));
    assert_eq!(m.waiting(Descriptors), (0, 0));
}

/// The room-making job of a request that gave up, run after, reserves and finds no one to take
/// it: what it reserved is released when the job ends. Catches a reservation leaked by a job that
/// outlived its request.
#[test]
fn a_room_job_that_ends_after_its_request_gave_up_releases_what_it_reserved() {
    let runner = Arc::new(Held::default());
    let m = Manager::builder()
        .budget(Descriptors, 100, "test")
        .blocking(runner.clone())
        .build();
    let hold = m.try_reserve(&d(70)).unwrap();
    let give_up = GiveUp::new();
    let eighty = d(80);
    let mut waiting = Task::new(m.admit(&eighty, give_up.future()));
    waiting.pending();
    drop(hold);
    give_up.fire();
    assert_eq!(waiting.ready().unwrap_err().why, Why::WaitedOut);
    runner.run_all();
    let row = m.row(Descriptors);
    assert_eq!((row.held, row.in_use_peak), (0, 80));
}

/// A waiting head woken to make room runs that on the runner; it can give up while that runs.
/// Catches room-making run on the polling thread, and a give-up missed while room is made.
#[test]
fn the_head_retries_on_its_runner_and_gives_up_while_it_runs() {
    let runner = Arc::new(Held::default());
    let m = Manager::builder()
        .budget(Descriptors, 100, "test")
        .blocking(runner.clone())
        .build();
    let _hold = m.try_reserve(&d(100)).unwrap();
    let give_up = GiveUp::new();
    let ten = d(10);
    let mut waiting = Task::new(m.admit(&ten, give_up.future()));
    waiting.pending();
    runner.run_all();
    waiting.pending();
    assert_eq!(m.waiting(Descriptors), (1, 10));
    m.note_unused();
    assert_eq!(waiting.wakes(), 1);
    waiting.pending();
    assert_eq!(runner.held(), 1);
    runner.run_all();
    waiting.pending();
    assert_eq!(runner.held(), 0);
    m.note_unused();
    waiting.pending();
    assert_eq!(runner.held(), 1);
    give_up.fire();
    assert_eq!(waiting.ready().unwrap_err().why, Why::WaitedOut);
    assert_eq!(m.waiting(Descriptors), (0, 0));
    let row = m.row(Descriptors);
    assert_eq!((row.waits, row.refusals), (1, 1));
}

/// Each sweep asks the head to make room again: items that turned unused silently are let go
/// for it, though held is below the sweep's high mark. Catches a head woken by nothing but a
/// release.
#[test]
fn a_sweep_asks_the_head_to_make_room_again() {
    let (m, store, kind) = setup(100);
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
    let report = m.sweep();
    assert_eq!(report.let_go, 0);
    assert_eq!(waiting.wakes(), 1);
    let got = waiting.ready().unwrap();
    assert_eq!(got.charge(), fifty);
    assert_eq!(held(&m, Descriptors), 90);
}

/// A request that does not fit but for unused items is admitted after its room is made, without
/// waiting. Catches a request that waits when room could be made.
#[test]
fn admit_makes_room_before_it_waits() {
    let (m, store, kind) = setup(100);
    store.fill(&m, kind, 100, 1);
    let ten = d(10);
    let got = Task::new(m.admit(&ten, never())).ready().unwrap();
    assert_eq!(got.charge(), ten);
    let row = m.row(Descriptors);
    assert_eq!((row.held, row.waits, row.refusals), (100 - 16, 0, 0));
}

/// `try_reserve` neither waits nor makes room nor looks at the queues: it charges what fits
/// within the budget, beside a waiting request, as documented for the one call allowed under a
/// caller's lock. Catches a `try_reserve` that takes the lock to read the queues.
#[test]
fn try_reserve_does_not_look_at_the_queues() {
    let m = manager(100);
    let _hold = m.try_reserve(&d(50)).unwrap();
    let sixty = d(60);
    let mut waiting = Task::new(m.admit(&sixty, never()));
    waiting.pending();
    let locks = m.inner_locks();
    let ten = m.try_reserve(&d(10)).unwrap();
    assert_eq!((m.inner_locks(), held(&m, Descriptors)), (locks, 60));
    drop(ten);
    waiting.pending();
}

/// A request whose room-making found none, but for which room came before it joined its queue,
/// is granted as it joins: it never waits for a wake-up that will not come. Catches a join that
/// does not try the request it queues.
#[test]
fn a_request_for_which_room_came_while_its_room_was_made_is_granted_as_it_joins() {
    let runner = Arc::new(Held::default());
    let m = Manager::builder()
        .budget(Descriptors, 100, "test")
        .blocking(runner.clone())
        .build();
    let hold = m.try_reserve(&d(100)).unwrap();
    let ten = d(10);
    let mut waiting = Task::new(m.admit(&ten, never()));
    waiting.pending();
    runner.run_all();
    drop(hold);
    assert_eq!(held(&m, Descriptors), 0);
    let got = waiting.ready().unwrap();
    assert_eq!(got.charge(), ten);
    assert_eq!(m.waiting(Descriptors), (0, 0));
    let row = m.row(Descriptors);
    assert_eq!((row.held, row.waits, row.refusals), (10, 1, 0));
}

/// A request granted and given up on before it is polled again is admitted: the grant wins the
/// tie, and nothing is refused. Catches a give-up polled before the grant, which would release a
/// charge already granted and refuse a request that was let in.
#[test]
fn a_grant_and_a_give_up_seen_in_one_poll_admit_the_request() {
    let m = manager(100);
    let hold = m.try_reserve(&d(100)).unwrap();
    let give_up = GiveUp::new();
    let ten = d(10);
    let mut waiting = Task::new(m.admit(&ten, give_up.future()));
    waiting.pending();
    give_up.fire();
    drop(hold);
    assert_eq!(waiting.wakes(), 1);
    let got = waiting.ready().unwrap();
    assert_eq!(got.charge(), ten);
    let row = m.row(Descriptors);
    assert_eq!((row.held, row.waits, row.refusals), (10, 1, 0));
}

/// A younger head that needs none of what an older head of another queue needs is granted as
/// soon as it fits, while the older one goes on waiting. Catches the queues of several resources
/// served as one queue.
#[test]
fn a_younger_head_needing_none_of_what_an_older_head_needs_is_not_held_back() {
    let m = two();
    let descriptors = m.try_reserve(&d(100)).unwrap();
    let memory = m.try_reserve(&Charge::of(Memory, 1000)).unwrap();
    let large = Charge::of(Memory, 100);
    let mut older = Task::new(m.admit(&large, never()));
    older.pending();
    let ten = d(10);
    let mut younger = Task::new(m.admit(&ten, never()));
    younger.pending();
    drop(descriptors);
    assert_eq!((older.wakes(), younger.wakes()), (0, 1));
    assert_eq!(younger.ready().unwrap().charge(), ten);
    assert_eq!(m.waiting(Memory), (1, 100));
    older.pending();
    drop(memory);
    assert_eq!(older.ready().unwrap().charge(), large);
}

/// A request whose room-making frees its first resource and finds none of its second to free
/// (no item holds cache disk, which a reservation fills) waits in the queue of the second, and
/// giving up is refused with the second's numbers. Catches a refusal that names the resource the
/// request lacked at first rather than the one it waited for.
#[test]
fn a_request_that_gives_up_waiting_for_its_second_resource_is_refused_with_its_numbers() {
    let builder = Manager::builder()
        .budget(Descriptors, 100, "test")
        .budget(CacheDisk, 1000, "test");
    let (m, store, kind) = with(builder, 64);
    store.fill(&m, kind, 100, 1);
    let _disk = m.try_reserve(&Charge::of(CacheDisk, 1000)).unwrap();
    let give_up = GiveUp::new();
    let both = d(10).and(CacheDisk, 100);
    let mut waiting = Task::new(m.admit(&both, give_up.future()));
    waiting.pending();
    assert_eq!(m.waiting(CacheDisk), (1, 100));
    assert_eq!((m.row(Descriptors).waits, m.row(CacheDisk).waits), (0, 1));
    // The 10 descriptors it lacked and the batch of 16 more were let go; none is held for it.
    assert_eq!(held(&m, Descriptors), 74);
    give_up.fire();
    let refusal = waiting.ready().unwrap_err();
    assert_eq!(
        (
            refusal.resource,
            refusal.budget,
            refusal.held,
            refusal.needed
        ),
        (CacheDisk, 1000, 1000, 100)
    );
    assert_eq!(refusal.why, Why::WaitedOut);
    assert_eq!(
        (m.row(Descriptors).refusals, m.row(CacheDisk).refusals),
        (0, 1)
    );
}

/// Each resource's queue has its own limit: a full queue of descriptors does not refuse a request
/// that waits for memory, and a full queue of memory refuses a request lacking memory alone, with
/// memory's numbers. Catches one limit for all queues, and a refusal naming the wrong resource.
#[test]
fn the_queue_limit_is_per_resource_and_its_refusal_names_the_queue_that_is_full() {
    let m = Manager::builder()
        .budget(Descriptors, 100, "test")
        .budget(Memory, 1000, "test")
        .queue_limit(1)
        .build();
    let _descriptors = m.try_reserve(&d(100)).unwrap();
    let _memory = m.try_reserve(&Charge::of(Memory, 1000)).unwrap();
    let (ten, hundred) = (d(10), Charge::of(Memory, 100));
    let mut on_descriptors = Task::new(m.admit(&ten, never()));
    on_descriptors.pending();
    let mut on_memory = Task::new(m.admit(&hundred, never()));
    on_memory.pending();
    let refusal = Task::new(m.admit(&Charge::of(Memory, 50), never()))
        .ready()
        .unwrap_err();
    assert_eq!(
        (refusal.resource, refusal.held, refusal.needed),
        (Memory, 1000, 50)
    );
    assert_eq!(
        refusal.why,
        Why::QueueFull {
            waiting: 1,
            limit: 1
        }
    );
    assert_eq!(
        (m.row(Descriptors).refusals, m.row(Memory).refusals),
        (0, 1)
    );
}
