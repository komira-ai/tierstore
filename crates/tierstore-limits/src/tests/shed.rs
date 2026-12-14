//! A resource let go of in bulk by its shedder (`shed.rs`): when the sweep asks it, down to what,
//! how often, in place of the items, and how room-making and a reservation ask it.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};

use super::held;
use super::store::with;
use crate::Resource::CacheDisk;
use crate::{
    Charge, Lease, LetGo, Manager, Refusal, Resource, RoomResult, SHED_ROUNDS, Shedder,
    SweepReport, Why,
};

/// A callback a test runs inside the shedder, once.
type Hook = Box<dyn FnOnce() + Send>;

/// A shedder of the files of a cache: fixed leases of the cache's bytes, oldest first, of which
/// it drops the oldest until the account holds what it is asked for, or `most` of them an ask.
struct Disk {
    m: Manager,
    leases: Mutex<VecDeque<Lease>>,
    answer: Mutex<LetGo>,
    most: AtomicUsize,
    calls: Mutex<Vec<(Resource, u64)>>,
    hook: Mutex<Option<Hook>>,
    /// What it says cannot go at each ask, as the cache's evictor measures it
    /// ([`Manager::set_cannot_go`]); none: it says nothing.
    cannot_go: Mutex<Option<u64>>,
}

impl Disk {
    /// A shedder on `m` holding `n` files of `bytes` each, registered for the cache's bytes.
    fn on(m: &Manager, n: u64, bytes: u64) -> Arc<Disk> {
        let disk = Arc::new(Disk {
            m: m.clone(),
            leases: Mutex::new(VecDeque::new()),
            answer: Mutex::new(LetGo::Gone),
            most: AtomicUsize::new(usize::MAX),
            calls: Mutex::new(Vec::new()),
            hook: Mutex::new(None),
            cannot_go: Mutex::new(None),
        });
        disk.add(n, bytes);
        m.shed_with(CacheDisk, weak(&disk));
        disk
    }

    /// `n` more files of `bytes` each, the youngest.
    fn add(&self, n: u64, bytes: u64) {
        let mut leases = self.leases.lock().unwrap();
        for _ in 0..n {
            leases.push_back(self.m.fixed(Charge::of(CacheDisk, bytes)));
        }
    }

    /// Every ask so far: the resource and what the account was to be brought to.
    fn calls(&self) -> Vec<(Resource, u64)> {
        self.calls.lock().unwrap().clone()
    }
}

impl Shedder for Disk {
    fn shed(&self, resource: Resource, to: u64) -> LetGo {
        self.calls.lock().unwrap().push((resource, to));
        let hook = self.hook.lock().unwrap().take();
        if let Some(hook) = hook {
            hook();
        }
        if let Some(n) = *self.cannot_go.lock().unwrap() {
            self.m.set_cannot_go(resource, n);
        }
        let answer = *self.answer.lock().unwrap();
        if answer != LetGo::Gone {
            return answer;
        }
        let mut leases = self.leases.lock().unwrap();
        for _ in 0..self.most.load(Ordering::SeqCst) {
            if self.m.held(resource) <= to || leases.pop_front().is_none() {
                break;
            }
        }
        LetGo::Gone
    }
}

/// `disk` as the manager keeps it.
fn weak(disk: &Arc<Disk>) -> Weak<dyn Shedder> {
    Arc::<Disk>::downgrade(disk)
}

/// A manager with a budget of 1000 bytes of the cache.
fn cache() -> Manager {
    Manager::builder().budget(CacheDisk, 1000, "test").build()
}

/// At exactly 90% of the budget a sweep does not ask the shedder; one byte-file more (91%) and
/// it is asked once, to bring the account to 80%, which it does; at 80% a sweep asks nothing.
/// Catches a sweep started at the high mark rather than past it, a shedder asked to the budget
/// or to the high mark instead of the low one, and a sweep below the low mark.
#[test]
fn a_shedder_is_not_asked_at_90_percent_and_is_asked_down_to_80_past_it() {
    let m = cache();
    let disk = Disk::on(&m, 90, 10);
    assert_eq!(m.sweep(), SweepReport::default());
    assert!(disk.calls().is_empty());
    disk.add(1, 10);
    let report = m.sweep();
    assert_eq!(disk.calls(), [(CacheDisk, 800)]);
    assert_eq!(held(&m, CacheDisk), 800);
    assert_eq!(
        report,
        SweepReport {
            freed: vec![(CacheDisk, 110)],
            ..SweepReport::default()
        }
    );
    assert_eq!(m.sweep(), SweepReport::default());
    assert_eq!(disk.calls().len(), 1);
}

/// With a shedder, the items on the list charged the same resource are neither asked whether
/// they are in use nor let go: the shedder alone brings the account down. Once the shedder is
/// gone, the next sweep past the high mark lets go of the items again. Catches a sweep that asks
/// both (the bytes freed twice), and a manager that keeps a dropped shedder alive or leaves the
/// resource with no one to let go of it.
#[test]
fn a_shedder_is_asked_in_place_of_the_items_until_it_is_gone() {
    let (m, store, kind) = with(Manager::builder().budget(CacheDisk, 1000, "test"), 64);
    let item = store.add(&m, kind, Charge::of(CacheDisk, 500), 1);
    let disk = Disk::on(&m, 41, 10);
    assert_eq!(m.sweep().freed, [(CacheDisk, 110)]);
    assert_eq!(held(&m, CacheDisk), 800);
    assert!(store.asked().is_empty() && store.calls().is_empty());
    assert_eq!(disk.calls().len(), 1);
    let leases = std::mem::take(&mut *disk.leases.lock().unwrap());
    let dropped = Arc::downgrade(&disk);
    drop(disk);
    assert!(dropped.upgrade().is_none(), "the manager keeps it weak");
    let more = m.fixed(Charge::of(CacheDisk, 110));
    assert_eq!(held(&m, CacheDisk), 910);
    let report = m.sweep();
    assert_eq!(report.let_go, 1);
    assert_eq!(store.calls(), [(vec![item], CacheDisk)]);
    assert!(!store.has(item));
    drop((leases, more));
}

/// A shedder that keeps (another process holds the role of letting go) is not backed off from:
/// the sweep reports nothing stuck, and the next sweep asks it again; once it may let go, it does.
/// Catches a resource left stuck after a keep (the cache would not be swept again until something
/// else changed it).
#[test]
fn a_shedder_that_keeps_is_asked_again_at_the_next_sweep() {
    let m = cache();
    let disk = Disk::on(&m, 95, 10);
    *disk.answer.lock().unwrap() = LetGo::Kept;
    let report = m.sweep();
    assert_eq!(
        report,
        SweepReport {
            freed: vec![(CacheDisk, 0)],
            ..SweepReport::default()
        }
    );
    assert!(!m.row(CacheDisk).sweep_stuck);
    assert_eq!(held(&m, CacheDisk), 950);
    assert_eq!(m.sweep().stuck, Vec::<Resource>::new());
    assert_eq!(disk.calls().len(), 2);
    *disk.answer.lock().unwrap() = LetGo::Gone;
    let _ = m.sweep();
    assert_eq!(disk.calls().len(), 3);
    assert_eq!(held(&m, CacheDisk), 800);
}

/// A shedder that runs and frees nothing (every byte is held by what it may not let go of) makes
/// the sweep back off, exported as stuck: the next sweep does not ask it; a release ends the
/// back-off and the sweep asks it again. Catches a shedder asked again at every sweep while
/// nothing changed (a commit and a listing of the cache every second for nothing).
#[test]
fn a_shedder_that_frees_nothing_backs_off_until_a_release() {
    let m = cache();
    let disk = Disk::on(&m, 0, 10);
    let pinned = m.fixed(Charge::of(CacheDisk, 940));
    let small = m.fixed(Charge::of(CacheDisk, 10));
    assert_eq!(m.sweep().stuck, [CacheDisk]);
    assert!(m.row(CacheDisk).sweep_stuck);
    assert_eq!(disk.calls().len(), 1);
    assert_eq!(m.sweep().stuck, [CacheDisk]);
    assert_eq!(disk.calls().len(), 1);
    drop(small);
    let _ = m.sweep();
    assert_eq!(disk.calls().len(), 2);
    drop(pinned);
}

/// A shedder that frees a little at each ask is asked at most [`SHED_ROUNDS`] times a sweep;
/// the resource, still above the low mark though under the high one by then, is swept by the
/// next sweep, which asks again until it is at the low mark. Catches a sweep with no bound per
/// call, and one that leaves a resource between the marks once it falls under the high one.
#[test]
fn a_sweep_asks_at_most_shed_rounds_times_and_the_next_goes_on_to_80() {
    let m = cache();
    let disk = Disk::on(&m, 33, 30);
    disk.most.store(1, Ordering::SeqCst);
    let report = m.sweep();
    assert_eq!(disk.calls().len(), SHED_ROUNDS);
    assert_eq!(held(&m, CacheDisk), 990 - 30 * SHED_ROUNDS as u64);
    assert_eq!(report.freed, [(CacheDisk, 30 * SHED_ROUNDS as u64)]);
    assert!(held(&m, CacheDisk) < 900 && held(&m, CacheDisk) > 800);
    let _ = m.sweep();
    assert_eq!(held(&m, CacheDisk), 780);
    assert_eq!(disk.calls().len(), SHED_ROUNDS + 3);
    assert!(disk.calls().iter().all(|&call| call == (CacheDisk, 800)));
}

/// A sweep stops asking after an ask that freed nothing, though it is short of the low mark and
/// was not asked [`SHED_ROUNDS`] times; a pass that freed some is not stuck, and the next sweep,
/// which finds nothing to free, is. Catches a sweep that asks again and again a shedder that has
/// nothing left.
#[test]
fn a_sweep_stops_asking_after_an_ask_that_frees_nothing() {
    let m = cache();
    let pinned = m.fixed(Charge::of(CacheDisk, 850));
    let disk = Disk::on(&m, 10, 10);
    let report = m.sweep();
    assert_eq!(disk.calls().len(), 2);
    assert_eq!(held(&m, CacheDisk), 850);
    assert_eq!(report.freed, [(CacheDisk, 100)]);
    assert!(report.stuck.is_empty());
    assert_eq!(m.sweep().stuck, [CacheDisk]);
    assert_eq!(disk.calls().len(), 3);
    drop(pinned);
}

/// Room for a request is asked of the shedder once, down to the budget less the request (not to
/// the low mark), and a reservation that does not fit has room made so and is charged. A request
/// that fits asks nothing. Catches room made to the low mark (an inline sweep), a reservation of
/// the resource that does not ask the shedder, and room asked for a request that fits.
#[test]
fn room_for_a_request_is_asked_of_the_shedder_down_to_the_budget_less_it() {
    let m = cache();
    let disk = Disk::on(&m, 100, 10);
    let room = m.make_room(&Charge::of(CacheDisk, 50));
    assert_eq!(
        room,
        RoomResult {
            freed: Charge::of(CacheDisk, 50),
            capped: false,
            nothing_left: false
        }
    );
    assert_eq!(disk.calls(), [(CacheDisk, 950)]);
    let fits = m.reserve(&Charge::of(CacheDisk, 50)).unwrap();
    assert_eq!(disk.calls().len(), 1);
    let made = m.reserve(&Charge::of(CacheDisk, 100)).unwrap();
    assert_eq!(disk.calls()[1], (CacheDisk, 900));
    assert_eq!(held(&m, CacheDisk), 1000);
    drop((fits, made));
}

/// Room a shedder does not make (it keeps) is nothing left, and a reservation is refused at once,
/// `Full`, with the budget, what is held, what was needed and what is in use, and counted once.
/// Catches a reservation that loops on a shedder that keeps, and a refusal with no numbers.
#[test]
fn room_a_shedder_does_not_make_is_nothing_left_and_refused_with_numbers() {
    let m = cache();
    let disk = Disk::on(&m, 100, 10);
    *disk.answer.lock().unwrap() = LetGo::Kept;
    assert_eq!(
        m.make_room(&Charge::of(CacheDisk, 50)),
        RoomResult {
            freed: Charge::EMPTY,
            capped: false,
            nothing_left: true
        }
    );
    let refusal = m.reserve(&Charge::of(CacheDisk, 50)).unwrap_err();
    assert_eq!(
        refusal,
        Refusal {
            resource: CacheDisk,
            budget: 1000,
            held: 1000,
            needed: 50,
            in_use: 1000,
            why: Why::Full
        }
    );
    assert_eq!(disk.calls().len(), 2);
    assert_eq!(m.row(CacheDisk).refusals, 1);
}

/// The shedder runs with no lock of the manager held, and while it runs the resource is marked
/// swept: a sweep it calls back neither waits nor asks it again. Once it is done the mark is
/// cleared, and the next sweep past the high mark asks it. Catches a shedder called under the
/// manager's lock (a deadlock when it calls the manager back) and two sweeps asking it at once.
#[test]
fn the_shedder_runs_unlocked_and_marked_and_the_mark_is_cleared_after() {
    let m = cache();
    let disk = Disk::on(&m, 95, 10);
    let inner: Arc<Mutex<Option<(bool, SweepReport)>>> = Arc::new(Mutex::new(None));
    let (back, seen) = (m.clone(), Arc::clone(&inner));
    *disk.hook.lock().unwrap() = Some(Box::new(move || {
        let locked = back.inner_held();
        *seen.lock().unwrap() = Some((locked, back.sweep()));
    }));
    let _ = m.sweep();
    let (locked, report) = inner.lock().unwrap().take().unwrap();
    assert!(!locked);
    assert_eq!(report, SweepReport::default());
    assert_eq!(disk.calls().len(), 1);
    assert_eq!(held(&m, CacheDisk), 800);
    disk.add(11, 10);
    let _ = m.sweep();
    assert_eq!(disk.calls().len(), 2);
}

/// A second shedder registered for the resource replaces the first, which is not asked again.
/// Catches shedders that pile up (the bytes asked of two at once).
#[test]
fn a_later_shedder_replaces_the_first() {
    let m = cache();
    let first = Disk::on(&m, 50, 10);
    let second = Disk::on(&m, 45, 10);
    let _ = m.sweep();
    assert!(first.calls().is_empty());
    assert_eq!(second.calls(), [(CacheDisk, 800)]);
}

/// A manager with a budget of 1000 bytes of the cache, an account of holds.
fn holds() -> Manager {
    let m = cache();
    m.count_holds(CacheDisk);
    m
}

/// On an account of holds, room asked is room in what it holds against the budget, not in its
/// holds: under the budget less the request the shedder is not asked; past it the shedder is
/// asked to bring what is held to the budget less the request (not to the holds' limit, 80%),
/// and what it frees is the room. Catches room asked of an account of holds measured on its
/// holds (no room ever made for a writer, as the holds fit), and a shedder asked to the holds'
/// limit.
#[test]
fn room_on_an_account_of_holds_is_asked_of_the_shedder_down_to_the_budget_less_it() {
    let m = holds();
    let disk = Disk::on(&m, 95, 10);
    assert_eq!(
        m.make_room(&Charge::of(CacheDisk, 50)),
        RoomResult::default()
    );
    assert!(disk.calls().is_empty());
    let room = m.make_room(&Charge::of(CacheDisk, 100));
    assert_eq!(disk.calls(), [(CacheDisk, 900)]);
    assert_eq!(held(&m, CacheDisk), 900);
    assert_eq!(room.freed, Charge::of(CacheDisk, 50));
    assert!(!room.nothing_left);
}

/// On an account of holds, room the shedder does not make is nothing left, and an account of
/// holds with no shedder makes none (no item on the list holds its bytes). A reservation whose
/// holds do not fit asks no shedder: it is refused at once. Catches a shedder asked for a hold
/// (letting go of bytes frees no hold), and room reported made that was not.
#[test]
fn room_on_an_account_of_holds_a_shedder_does_not_make_is_nothing_left() {
    let m = holds();
    let disk = Disk::on(&m, 100, 10);
    *disk.answer.lock().unwrap() = LetGo::Kept;
    let room = m.make_room(&Charge::of(CacheDisk, 50));
    assert_eq!(disk.calls(), [(CacheDisk, 950)]);
    assert_eq!((room.freed, room.nothing_left), (Charge::EMPTY, true));
    let first = m.try_reserve(&Charge::of(CacheDisk, 800)).unwrap();
    let refusal = m.reserve(&Charge::of(CacheDisk, 1)).unwrap_err();
    assert_eq!((refusal.why, refusal.in_use), (Why::Full, 800));
    assert_eq!(disk.calls().len(), 1);
    drop(first);
    drop(disk);
    let bare = holds();
    let kept = bare.fixed(Charge::of(CacheDisk, 1000));
    let room = bare.make_room(&Charge::of(CacheDisk, 1));
    assert_eq!((room.freed, room.nothing_left), (Charge::EMPTY, true));
    drop(kept);
}

/// A reservation on an account of holds whose holds fit has the room its bytes lack made first:
/// the shedder is asked to bring what the account holds to the budget less the request, once,
/// and the reservation is granted with the account at the budget. One whose holds do not fit asks
/// nothing (above). Catches a reservation that takes the bytes past the budget because its holds
/// fit (the account of holds bounds the holds alone), and room made down to the low mark.
#[test]
fn a_reservation_on_an_account_of_holds_has_the_room_its_bytes_lack_made_first() {
    let m = holds();
    let disk = Disk::on(&m, 95, 10);
    let fits = m.reserve(&Charge::of(CacheDisk, 20)).unwrap();
    assert!(disk.calls().is_empty(), "970 of 1000: no room lacking");
    let reserved = m.reserve(&Charge::of(CacheDisk, 100)).unwrap();
    assert_eq!(disk.calls(), [(CacheDisk, 900)]);
    assert_eq!((held(&m, CacheDisk), m.row(CacheDisk).in_use), (1000, 120));
    drop((fits, reserved));
}

/// A shedder that, like the cache's evictor, says at each ask what it cannot let go of, and frees
/// nothing, makes the sweep back off all the same: the sweep reports it stuck, and the next does
/// not ask it. What cannot go said lower again ends the back-off (something that could not go may
/// go now): the next sweep asks once more, the shedder says it higher again, and the sweep backs
/// off again. Catches a back-off ended by the measure the shedder makes in the pass it backs off
/// from (a cache full of held groups would never be reported stuck, and would be listed at every
/// sweep), and a lowered measure that leaves the sweep backing off.
#[test]
fn a_shedder_that_says_what_cannot_go_and_frees_nothing_backs_off() {
    let m = holds();
    let disk = Disk::on(&m, 0, 10);
    *disk.cannot_go.lock().unwrap() = Some(30);
    let pinned = m.fixed(Charge::of(CacheDisk, 950));
    assert_eq!(m.sweep().stuck, [CacheDisk]);
    assert!(m.row(CacheDisk).sweep_stuck);
    assert_eq!(m.sweep().stuck, [CacheDisk]);
    assert_eq!(disk.calls().len(), 1);
    m.set_cannot_go(CacheDisk, 20);
    assert!(!m.row(CacheDisk).sweep_stuck);
    assert_eq!(m.sweep().stuck, [CacheDisk]);
    assert_eq!(disk.calls().len(), 2);
    assert_eq!(m.sweep().stuck, [CacheDisk]);
    assert_eq!(disk.calls().len(), 2);
    drop(pinned);
}

/// The budget set again to the value it has (as the cache's pass sets it at every pass) leaves
/// the sweep backing off; a budget that changes ends the back-off, and the next sweep asks the
/// shedder again. Catches a back-off ended at every pass of the cache, so that a cache full of
/// held groups is listed every second and its stuck flag is 0 between two passes.
#[test]
fn the_budget_set_to_the_value_it_has_leaves_the_sweep_backing_off() {
    let m = cache();
    let disk = Disk::on(&m, 0, 10);
    let pinned = m.fixed(Charge::of(CacheDisk, 950));
    assert_eq!(m.sweep().stuck, [CacheDisk]);
    m.set_budget(CacheDisk, 1000);
    assert!(m.row(CacheDisk).sweep_stuck);
    assert_eq!(m.sweep().stuck, [CacheDisk]);
    assert_eq!(disk.calls().len(), 1);
    m.set_budget(CacheDisk, 990);
    assert!(!m.row(CacheDisk).sweep_stuck);
    assert_eq!(m.sweep().stuck, [CacheDisk]);
    assert_eq!(disk.calls().len(), 2);
    drop(pinned);
}
