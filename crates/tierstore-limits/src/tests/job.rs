//! `Manager::job`: a request admitted whole whose charge grows while it waits, in place, keeping
//! its place; once granted, refused or given up it grows no more.

use std::sync::Arc;

use super::held;
use super::queue::{d, manager};
use super::task::{GiveUp, Held, Task, never};
use crate::Resource::{CacheDisk, Descriptors, Memory};
use crate::{Charge, Manager, Refusal, Why};

/// A job that fits is admitted at once with all it needs, and grows no more: a part that comes
/// after is the caller's to admit or refuse. Catches a granted job that still takes parts it was
/// never charged for.
#[test]
fn a_job_that_fits_is_admitted_at_once_and_grows_no_more() {
    let m = manager(100);
    let job = m.job(&d(10));
    assert!(job.grow(&d(20)));
    assert_eq!(job.charge(), d(30));
    let got = Task::new(job.admit(never())).ready().unwrap();
    assert_eq!((got.charge(), held(&m, Descriptors)), (d(30), 30));
    assert!(!job.grow(&d(1)));
    assert_eq!(job.charge(), d(30));
    drop(got);
    assert_eq!(held(&m, Descriptors), 0);
}

/// A waiting job's second part joins its request in place: it keeps its place ahead of a later
/// request, its claim grows, and it is granted both parts at once when room for both comes, never
/// the first alone. Catches a job granted half, a second part queued behind the first, and a grown
/// job sent to the back.
#[test]
fn a_waiting_job_grows_in_place_and_is_never_granted_half() {
    let m = manager(100);
    let mut hold = m.try_reserve(&d(100)).unwrap();
    let job = m.job(&d(30));
    let mut waiting = Task::new(job.admit(never()));
    waiting.pending();
    let ten = d(10);
    let mut later = Task::new(m.admit(&ten, never()));
    later.pending();
    assert_eq!(m.waiting(Descriptors), (2, 40));
    assert!(job.grow(&d(20)));
    assert_eq!(m.waiting(Descriptors), (2, 60));
    hold.refund(&d(40));
    waiting.pending();
    assert_eq!(held(&m, Descriptors), 60);
    assert_eq!(later.wakes(), 0);
    hold.refund(&d(10));
    let got = waiting.ready().unwrap();
    assert_eq!(got.charge(), d(50));
    assert!(!job.grow(&d(1)));
    drop(hold);
    let after = later.ready().unwrap();
    assert_eq!(held(&m, Descriptors), 60);
    drop((got, after));
}

/// A part that lets a waiting head fit no more is granted as the head's whole charge once room
/// comes; a part of another resource is claimed too. Catches a grown head granted its old charge,
/// and a grown charge whose new resource is never claimed.
#[test]
fn a_grown_head_is_tried_again_at_once_with_what_it_needs_now() {
    let m = Manager::builder()
        .budget(Descriptors, 100, "test")
        .budget(Memory, 1000, "test")
        .build();
    let hold = m.try_reserve(&d(95)).unwrap();
    let job = m.job(&d(10));
    let mut waiting = Task::new(job.admit(never()));
    waiting.pending();
    let more = Charge::of(Memory, 300);
    assert!(job.grow(&more));
    assert_eq!(m.waiting(Memory), (1, 300));
    assert_eq!(held(&m, Memory), 0);
    drop(hold);
    let got = waiting.ready().unwrap();
    assert_eq!(got.charge(), d(10).and(Memory, 300));
    drop(got);
    assert_eq!(m.waiting(Memory), (0, 0));
}

/// A grown head is woken at once to make room for what it needs now; a grown request behind it is
/// not (only a head makes room). Catches a regrown head left asleep with the old charge it made
/// room for, and a waiter behind the head woken to make room out of turn.
#[test]
fn a_grown_head_is_woken_to_make_room_and_a_grown_waiter_behind_it_is_not() {
    let m = manager(100);
    let hold = m.try_reserve(&d(90)).unwrap();
    let head = m.job(&d(20));
    let mut first = Task::new(head.admit(never()));
    first.pending();
    let behind = m.job(&d(5));
    let mut second = Task::new(behind.admit(never()));
    second.pending();
    assert!(behind.grow(&d(5)));
    assert_eq!((first.wakes(), second.wakes()), (0, 0));
    assert!(head.grow(&d(5)));
    assert_eq!((first.wakes(), second.wakes()), (1, 0));
    first.pending();
    assert_eq!(m.waiting(Descriptors), (2, 35));
    drop(hold);
    assert_eq!(first.ready().unwrap().charge(), d(25));
    assert_eq!(second.ready().unwrap().charge(), d(10));
}

/// A job that gives up while it waits is refused `waited out` with the numbers of all it needed,
/// leaves its queue, and grows no more. Catches a refusal naming only the first part, and a part
/// added to a request no longer waiting.
#[test]
fn a_job_that_gives_up_is_refused_with_all_it_needed_and_grows_no_more() {
    let m = manager(100);
    let hold = m.try_reserve(&d(100)).unwrap();
    let job = m.job(&d(30));
    let give_up = GiveUp::new();
    let mut waiting = Task::new(job.admit(give_up.future()));
    waiting.pending();
    assert!(job.grow(&d(20)));
    give_up.fire();
    let refused = waiting.ready().unwrap_err();
    let want = Refusal {
        resource: Descriptors,
        budget: 100,
        held: 100,
        needed: 50,
        in_use: 100,
        why: Why::WaitedOut,
    };
    assert_eq!(refused, want);
    assert_eq!(m.waiting(Descriptors), (0, 0));
    assert!(!job.grow(&d(1)));
    drop(hold);
}

/// A job refused for a full queue grows no more. Catches a refused job that still takes parts.
#[test]
fn a_job_refused_for_a_full_queue_grows_no_more() {
    let m = Manager::builder()
        .budget(Descriptors, 10, "test")
        .queue_limit(0)
        .build();
    let hold = m.try_reserve(&d(10)).unwrap();
    let job = m.job(&d(1));
    let refused = Task::new(job.admit(never())).ready().unwrap_err();
    assert!(matches!(refused.why, Why::QueueFull { .. }));
    assert!(!job.grow(&d(1)));
    drop(hold);
}

/// A job that grows while its room is being made off the thread does not keep the smaller charge
/// the room-making reserved: it releases it and asks for all it needs, and is granted it whole.
/// Catches a job granted the charge it had when the room-making started.
#[test]
fn a_job_grown_while_its_room_is_made_is_granted_all_it_needs() {
    let runner = Arc::new(Held::default());
    let m = Manager::builder()
        .budget(Descriptors, 100, "test")
        .blocking(Arc::clone(&runner) as Arc<dyn crate::Blocking>)
        .build();
    let mut hold = m.try_reserve(&d(100)).unwrap();
    let job = m.job(&d(10));
    let mut waiting = Task::new(job.admit(never()));
    waiting.pending();
    assert_eq!(runner.held(), 1);
    assert!(job.grow(&d(5)));
    hold.refund(&d(20));
    runner.run_all();
    let got = waiting.ready().unwrap();
    assert_eq!(got.charge(), d(15));
    assert_eq!(held(&m, Descriptors), 95);
    assert!(!job.grow(&d(1)));
    drop((got, hold));
    assert_eq!(held(&m, Descriptors), 0);
}

/// A job whose first part fits at once but that grew before it was settled asks again for all
/// it needs: a job that grew between its take and its settle is charged the whole. Shown through
/// a giving-up job whose room-making never ran: it is refused with all it needed. Catches a job
/// charged a stale part.
#[test]
fn a_job_giving_up_before_its_room_is_made_is_refused_with_all_it_needed() {
    let runner = Arc::new(Held::default());
    let m = Manager::builder()
        .budget(Descriptors, 100, "test")
        .blocking(Arc::clone(&runner) as Arc<dyn crate::Blocking>)
        .build();
    let hold = m.try_reserve(&d(100)).unwrap();
    let job = m.job(&d(10));
    let give_up = GiveUp::new();
    let mut waiting = Task::new(job.admit(give_up.future()));
    waiting.pending();
    assert!(job.grow(&d(5)));
    give_up.fire();
    let refused = waiting.ready().unwrap_err();
    assert_eq!((refused.why, refused.needed), (Why::WaitedOut, 15));
    assert!(!job.grow(&d(1)));
    runner.run_all();
    assert_eq!(held(&m, Descriptors), 100);
    drop(hold);
    assert!(format!("{job:?}").starts_with("Job { charge: "));
}

/// A job whose admission is dropped while it waits leaves its queue and grows no more; a grow
/// that races the drop claims nothing for a request no longer waiting. Catches a dropped job whose
/// later part is claimed in a queue it left, which would hold every later request back.
#[test]
fn a_dropped_admission_leaves_its_queue_and_its_job_grows_no_more() {
    let m = manager(100);
    let hold = m.try_reserve(&d(100)).unwrap();
    let job = m.job(&d(30));
    let mut waiting = Task::new(job.admit(never()));
    waiting.pending();
    assert_eq!(m.waiting(Descriptors), (1, 30));
    drop(waiting);
    assert_eq!(m.waiting(Descriptors), (0, 0));
    assert!(!job.grow(&d(5)));
    assert_eq!(m.waiting(Descriptors), (0, 0));
    drop(hold);
    let ten = d(10);
    assert_eq!(
        Task::new(m.admit(&ten, never())).ready().unwrap().charge(),
        ten
    );
}

/// A job granted while it waited, whose admission has not yet returned its grant, grows no more:
/// the grant holds what it needed when it was granted, and a part that comes after is the caller's
/// to admit or refuse. Catches a part added to a request already granted, which its grant would
/// never hold.
#[test]
fn a_job_granted_but_not_yet_answered_grows_no_more() {
    let m = manager(100);
    let hold = m.try_reserve(&d(100)).unwrap();
    let job = m.job(&d(30));
    let mut waiting = Task::new(job.admit(never()));
    waiting.pending();
    drop(hold);
    assert!(!job.grow(&d(1)));
    assert_eq!(job.charge(), d(30));
    assert_eq!(waiting.ready().unwrap().charge(), d(30));
}

/// A grown head woken to make room that gives up while its room is being made is refused `waited
/// out` with all it needed, and leaves its queue. Catches a head that waits for its room-making
/// past its deadline.
#[test]
fn a_grown_head_giving_up_while_its_room_is_made_is_refused_with_all_it_needed() {
    let runner = Arc::new(Held::default());
    let m = Manager::builder()
        .budget(Descriptors, 100, "test")
        .blocking(Arc::clone(&runner) as Arc<dyn crate::Blocking>)
        .build();
    let hold = m.try_reserve(&d(90)).unwrap();
    let job = m.job(&d(20));
    let give_up = GiveUp::new();
    let mut waiting = Task::new(job.admit(give_up.future()));
    waiting.pending();
    runner.run_all();
    waiting.pending();
    assert_eq!(m.waiting(Descriptors), (1, 20));
    assert!(job.grow(&d(5)));
    waiting.pending();
    assert_eq!(
        runner.held(),
        1,
        "the head makes room for what it needs now"
    );
    give_up.fire();
    let refused = waiting.ready().unwrap_err();
    let want = Refusal {
        resource: Descriptors,
        budget: 100,
        held: 90,
        needed: 25,
        in_use: 90,
        why: Why::WaitedOut,
    };
    assert_eq!(refused, want);
    assert_eq!(m.waiting(Descriptors), (0, 0));
    runner.run_all();
    drop(hold);
}

/// A waiting head whose room came with no pass to grant it (a hold made a fixed lease, which on
/// an account of holds is no longer in use) is granted by its own growth, with all it needs.
/// Catches a grown head left waiting though the pass its growth runs finds it fits.
#[test]
fn a_head_that_fits_once_grown_is_granted_in_place() {
    let m = Manager::builder().budget(CacheDisk, 1000, "test").build();
    m.count_holds(CacheDisk);
    let hold = m.try_reserve(&Charge::of(CacheDisk, 800)).unwrap();
    let job = m.job(&Charge::of(CacheDisk, 100));
    let mut waiting = Task::new(job.admit(never()));
    waiting.pending();
    let fixed = hold.into_fixed();
    assert_eq!(waiting.wakes(), 0);
    assert!(job.grow(&Charge::of(CacheDisk, 50)));
    let got = waiting.ready().unwrap();
    assert_eq!(got.charge(), Charge::of(CacheDisk, 150));
    assert_eq!(m.waiting(CacheDisk), (0, 0));
    drop((got, fixed));
}
