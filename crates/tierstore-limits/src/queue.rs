//! Whole-request admission: a request is admitted whole, waits whole in a bounded queue, or is
//! refused with the numbers; it never holds part of what it needs while it waits.
//!
//! There is one first-in, first-out queue per resource, and a request joins the queue of the
//! first resource it lacks. Only the head of a queue is ever let in, so a head that needs more
//! than is free blocks the requests behind it, however small. That head-of-line blocking is
//! chosen on purpose: it is what keeps a large request from being starved by small ones. The
//! queue's limit and each request's own `give_up` bound the wait.
//!
//! Across queues, the head that came first is served first, and a head that came after one left
//! waiting may not take any resource that one needs.
//!
//! Room is granted to a head by hand-off: whoever frees it (a release, a budget raised, a
//! request that gives up) charges the head's whole charge on its behalf under the manager's lock
//! and wakes it. A request that does not wait may not take room the waiting requests need: what
//! they need is claimed, and [`Manager::reserve`] and [`Manager::admit`] leave it to them.
//!
//! The number of waiting requests, what they claim of each resource, and each head's charge are
//! atomics, so a release with no request waiting takes no lock, and one takes the lock only when
//! what it freed lets the head of a queue fit in every resource of its charge. A head that does
//! not fit is woken to make room for itself when an item turns unused
//! ([`Manager::note_unused`]), a budget, share or carve-out changes, at each sweep, and when it
//! becomes head behind a request granted or gone.

use std::collections::VecDeque;
use std::future::{Future, poll_fn};
use std::mem;
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering, fence};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};

use crate::account::How;
use crate::charge::{Charge, Published};
use crate::manager::{Manager, Reservation, Shared};
use crate::refusal::{Over, Refusal, Why};
use crate::resource::Resource;

/// The future [`Blocking::run`] returns.
pub type BoxFuture = Pin<Box<dyn Future<Output = ()> + Send>>;

/// Where [`Manager::admit`] runs the work that may block (letting go of items: the kinds' calls
/// take their locks and may close files), so that it never runs on an async runtime's thread.
/// Given to the manager by [`Builder::blocking`](crate::Builder::blocking).
pub trait Blocking: Send + Sync {
    /// Runs `job` where blocking is allowed; the future is ready once it has run. A future
    /// dropped before then does not cancel the job.
    fn run(&self, job: Box<dyn FnOnce() + Send>) -> BoxFuture;
}

/// The runner of a manager built with none: the job runs on the thread that polls `admit`.
pub(crate) struct Inline;

impl Blocking for Inline {
    fn run(&self, job: Box<dyn FnOnce() + Send>) -> BoxFuture {
        job();
        Box::pin(std::future::ready(()))
    }
}

/// What a room-making job got, shared by the job and the request: if the request gives up first,
/// a reservation the job makes after is dropped with the last of them, and so released.
pub(crate) type Got = Arc<Mutex<Option<Result<Reservation, Short>>>>;

/// The most requests one queue holds unless the builder sets another limit.
pub(crate) const QUEUE_LIMIT: usize = 1024;

/// Locks `mutex`, whether or not a holder panicked (what it guards is left whole by every
/// holder).
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the queues show without the manager's lock.
pub(crate) struct Line {
    /// The requests waiting, every queue together.
    waiting: AtomicU64,
    /// The requests waiting in each resource's queue.
    queued: [AtomicU64; Resource::COUNT],
    /// What the waiting requests need of each resource together.
    claimed: [AtomicU64; Resource::COUNT],
    /// The charge of the head of each resource's queue (empty for an empty queue).
    heads: [Published; Resource::COUNT],
    /// Whether the head of each queue waits behind an older head of another queue that needs a
    /// resource it needs: then only that older head's grant, not a release, can let it in.
    blocked: [AtomicBool; Resource::COUNT],
}

impl Line {
    pub(crate) fn new() -> Line {
        Line {
            waiting: AtomicU64::new(0),
            queued: std::array::from_fn(|_| AtomicU64::new(0)),
            claimed: std::array::from_fn(|_| AtomicU64::new(0)),
            heads: std::array::from_fn(|_| Published::new(&Charge::EMPTY)),
            blocked: std::array::from_fn(|_| AtomicBool::new(false)),
        }
    }

    /// Counts `waiter` in.
    fn enter(&self, waiter: &Waiter) {
        self.queued[waiter.queue.index()].fetch_add(1, Ordering::SeqCst);
        for (r, n) in waiter.charge().parts() {
            self.claimed[r.index()].fetch_add(n, Ordering::SeqCst);
        }
        self.waiting.fetch_add(1, Ordering::SeqCst);
    }

    /// Counts `waiter` out.
    fn leave(&self, waiter: &Waiter) {
        self.queued[waiter.queue.index()].fetch_sub(1, Ordering::SeqCst);
        for (r, n) in waiter.charge().parts() {
            self.claimed[r.index()].fetch_sub(n, Ordering::SeqCst);
        }
        self.waiting.fetch_sub(1, Ordering::SeqCst);
    }

    /// Claims `to` of each resource for a waiting request that claimed `from`.
    fn reclaim(&self, from: &Charge, to: &Charge) {
        for (r, n) in to.parts() {
            self.claimed[r.index()].fetch_add(n, Ordering::SeqCst);
        }
        for (r, n) in from.parts() {
            self.claimed[r.index()].fetch_sub(n, Ordering::SeqCst);
        }
    }

    /// Whether any request waits (after a fence, so that a release and a request that joins a
    /// queue never both miss the other: one of them sees what the other did).
    fn any(&self) -> bool {
        fence(Ordering::SeqCst);
        self.waiting.load(Ordering::SeqCst) > 0
    }

    /// How many requests wait, and what they claim of `resource`.
    #[cfg(test)]
    pub(crate) fn waiting(&self, resource: Resource) -> (u64, u64) {
        (
            self.waiting.load(Ordering::SeqCst),
            self.claimed[resource.index()].load(Ordering::SeqCst),
        )
    }
}

/// A waiting request.
pub(crate) struct Waiter {
    /// What it needs: set when it joins, and grown in place only under the manager's lock while
    /// it is not granted ([`Shared::regrow`]), so it is read whole under that lock or once it is
    /// granted.
    charge: Mutex<Charge>,
    /// The resource whose queue it is in.
    queue: Resource,
    /// Its place in the order of arrival, across every queue.
    seq: u64,
    state: Mutex<State>,
}

/// What changes of a waiting request, under its own small lock (taken after the manager's).
#[derive(Default)]
struct State {
    /// Its charge was granted: charged on its behalf, and it left its queue.
    granted: bool,
    /// It is the head of its queue and should try again to make room.
    retry: bool,
    /// How to wake the task that waits.
    waker: Option<Waker>,
}

impl Waiter {
    /// What it needs.
    fn charge(&self) -> Charge {
        *lock(&self.charge)
    }

    /// Whether its charge was granted.
    pub(crate) fn granted(&self) -> bool {
        lock(&self.state).granted
    }

    /// Asks the request to try again to make room, and gives back how to wake it.
    fn retry(&self) -> Option<Waker> {
        let mut state = lock(&self.state);
        state.retry = true;
        state.waker.take()
    }
}

/// The queues, one per resource, under the manager's lock.
pub(crate) struct Queues {
    fifo: [VecDeque<Arc<Waiter>>; Resource::COUNT],
    /// The place in the order of arrival of the next request to wait.
    next: u64,
}

impl Queues {
    pub(crate) fn new() -> Queues {
        Queues {
            fifo: std::array::from_fn(|_| VecDeque::new()),
            next: 0,
        }
    }

    /// The queue whose head came first among the queues `done` does not mark, if any is left (an
    /// empty queue counts as the last).
    fn oldest(&self, done: &[bool; Resource::COUNT]) -> Option<Resource> {
        Resource::ALL
            .into_iter()
            .filter(|queue| !done[queue.index()])
            .min_by_key(|queue| {
                self.fifo[queue.index()]
                    .front()
                    .map_or(u64::MAX, |head| head.seq)
            })
    }
}

/// What a pass of granting under the manager's lock leaves to do once the lock is dropped.
#[derive(Default)]
#[must_use = "a pass is finished once the manager's lock is dropped"]
pub(crate) struct Pass {
    /// The charges granted (their peaks and pressure are seen to after the lock).
    granted: Vec<Charge>,
    /// The tasks to wake.
    wakers: Vec<Waker>,
    /// Whether a head's charge was partly made and rolled back, which may have hidden room from a
    /// release meanwhile.
    rolled_back: bool,
}

impl Pass {
    pub(crate) fn finish(self, shared: &Shared) {
        for charge in &self.granted {
            shared.charged(charge);
        }
        for waker in self.wakers {
            waker.wake();
        }
        if self.rolled_back {
            shared.wake();
        }
    }
}

/// Why a request was not let in now: the numbers of the first resource that stopped it, and what
/// the waiting requests claim of it when it is their claim that stopped it (0 when the request
/// would not fit even without it).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Short {
    pub(crate) over: Over,
    claimed: u64,
}

impl Short {
    pub(crate) fn refusal(self) -> Refusal {
        let why = if self.claimed > 0 {
            Why::Claimed {
                claimed: self.claimed,
            }
        } else {
            Why::Full
        };
        self.over.refusal(why)
    }
}

impl Shared {
    /// Charges `charge` whole if it fits beside what the waiting requests claim; counts no
    /// refusal.
    pub(crate) fn take(&self, charge: &Charge) -> Result<(), Short> {
        if let Some(short) = self.claimed_short(charge) {
            return Err(short);
        }
        match self.charge_within(charge) {
            Ok(()) => {
                self.charged(charge);
                Ok(())
            }
            Err((over, _)) => {
                // What was charged before the part over is released again: it may let a head fit.
                self.wake();
                Err(Short { over, claimed: 0 })
            }
        }
    }

    /// The first resource of `charge` that does not fit beside what the waiting requests claim
    /// of it, if any request waits.
    fn claimed_short(&self, charge: &Charge) -> Option<Short> {
        if !self.line.any() {
            return None;
        }
        charge.parts().find_map(|(r, n)| {
            let claimed = self.line.claimed[r.index()].load(Ordering::SeqCst);
            let account = self.account(r);
            if account.fits(n.saturating_add(claimed)) {
                return None;
            }
            let claimed = if account.fits(n) { claimed } else { 0 };
            Some(Short {
                over: account.over(r, n),
                claimed,
            })
        })
    }

    /// Grants room to the heads it lets fit: called after a release. Takes no lock while no
    /// request waits, nor while no head fits in every resource of its charge.
    pub(crate) fn wake(&self) {
        if !self.line.any() || !self.some_head_fits() {
            return;
        }
        let pass = self.grant(&mut self.inner().queues);
        pass.finish(self);
    }

    /// Whether the head of some queue fits now, by the atomics alone. A head blocked behind an
    /// older one is passed over: it is tried in the pass that grants the older one.
    fn some_head_fits(&self) -> bool {
        Resource::ALL.into_iter().any(|queue| {
            let at = queue.index();
            self.line.queued[at].load(Ordering::SeqCst) > 0
                && !self.line.blocked[at].load(Ordering::SeqCst)
                && self.head_fits(queue)
        })
    }

    /// Whether the head of `queue` fits now in every resource of its charge.
    fn head_fits(&self, queue: Resource) -> bool {
        let head = &self.line.heads[queue.index()];
        Resource::ALL.into_iter().all(|r| {
            let n = head.get(r);
            n == 0 || self.account(r).fits(n)
        })
    }

    /// Grants the queues' heads their whole charges while they fit, the head that came first
    /// first, across every queue. A head that does not fit stops its queue for this pass, and no
    /// head that came after it may take any resource it needs (so that small requests in one
    /// queue cannot starve a large one in another). A head left waiting behind heads granted in
    /// this pass is asked to make room for itself, since the room its last try found is gone.
    /// Runs under the manager's lock.
    ///
    /// Each head is published before it is tried, with a fence between: a release that comes
    /// meanwhile either is seen by the try or sees the head it lets fit, and grants it then.
    fn grant(&self, queues: &mut Queues) -> Pass {
        let mut pass = Pass::default();
        let mut done = [false; Resource::COUNT];
        let mut granted = [false; Resource::COUNT];
        // The resources a head that came first and was not granted needs.
        let mut needed = [false; Resource::COUNT];
        while let Some(queue) = queues.oldest(&done) {
            let at = queue.index();
            let fifo = &mut queues.fifo[at];
            let next = fifo.front().map_or(Charge::EMPTY, |head| head.charge());
            self.line.heads[at].publish(&next);
            let Some(head) = fifo.pop_front() else {
                self.line.blocked[at].store(false, Ordering::SeqCst);
                fence(Ordering::SeqCst);
                done[at] = true;
                continue;
            };
            let charge = head.charge();
            let blocked = charge.parts().any(|(r, _)| needed[r.index()]);
            self.line.blocked[at].store(blocked, Ordering::SeqCst);
            fence(Ordering::SeqCst);
            if !blocked {
                match self.charge_within(&charge) {
                    // Charged before its claim is dropped, so that no request takes the room
                    // between; a take that reads both meanwhile counts the head twice and is told
                    // `Claimed` once, a few instructions' wide window it shares with any race of
                    // a release.
                    Ok(()) => {
                        self.line.leave(&head);
                        let mut state = lock(&head.state);
                        state.granted = true;
                        pass.wakers.extend(state.waker.take());
                        drop(state);
                        pass.granted.push(charge);
                        granted[at] = true;
                        continue;
                    }
                    Err((_, back)) => pass.rolled_back |= !back.is_empty(),
                }
            }
            for (r, _) in charge.parts() {
                needed[r.index()] = true;
            }
            if granted[at] {
                pass.wakers.extend(head.retry());
            }
            fifo.push_front(head);
            done[at] = true;
        }
        pass
    }

    /// Grants what fits, and asks every head that is left to try again to make room for itself
    /// (an item turned unused, a budget changed, a sweep ran). Takes no lock while no request
    /// waits.
    pub(crate) fn kick(&self) {
        if !self.line.any() {
            return;
        }
        let pass = {
            let mut inner = self.inner();
            let mut pass = self.grant(&mut inner.queues);
            for fifo in &inner.queues.fifo {
                pass.wakers
                    .extend(fifo.front().and_then(|head| head.retry()));
            }
            pass
        };
        pass.finish(self);
    }

    /// Puts a request for `charge` at the back of the queue of `queue`, or refuses it when the
    /// queue is full. It may be granted at once, if room came since it last tried.
    fn join(self: &Arc<Self>, charge: Charge, queue: Resource) -> Result<Ticket, Refusal> {
        self.join_with(queue, || charge, |_| {}, None)
    }

    /// [`Shared::join`] of the charge `charge` gives, asked under the manager's lock, and
    /// `seated` told of the waiter under it before any grant, and `leaving` called when the ticket
    /// is dropped ungranted, before the request leaves its queue: a request whose charge may grow
    /// while it waits ([`crate::Job`]) joins with what it needs then, knows where it waits, and
    /// stops growing before it is no longer there.
    pub(crate) fn join_with(
        self: &Arc<Self>,
        queue: Resource,
        charge: impl FnOnce() -> Charge,
        seated: impl FnOnce(&Arc<Waiter>),
        leaving: Option<Leaving>,
    ) -> Result<Ticket, Refusal> {
        let (pass, waiter) = {
            let mut inner = self.inner();
            let charge = charge();
            let queues = &mut inner.queues;
            let waiting = queues.fifo[queue.index()].len() as u64;
            if waiting >= self.queue_limit {
                let full = Why::QueueFull {
                    waiting,
                    limit: self.queue_limit,
                };
                return Err(self.refuse(queue, &charge, full));
            }
            let waiter = Arc::new(Waiter {
                charge: Mutex::new(charge),
                queue,
                seq: queues.next,
                state: Mutex::default(),
            });
            queues.next += 1;
            queues.fifo[queue.index()].push_back(Arc::clone(&waiter));
            self.line.enter(&waiter);
            self.account(queue).wait();
            seated(&waiter);
            (self.grant(queues), waiter)
        };
        // The ticket first: should a callback of `finish` panic, its drop takes the request out
        // of its queue, and releases its grant.
        let ticket = Ticket {
            shared: Arc::clone(self),
            waiter,
            settled: false,
            leaving,
        };
        pass.finish(self);
        Ok(ticket)
    }

    /// Takes a request out of its queue: one that gave up or whose future was dropped. A grant it
    /// had and did not take is released, and the new head of its queue is woken.
    fn cancel(&self, waiter: &Arc<Waiter>) {
        let (pass, back) = {
            let mut inner = self.inner();
            let queues = &mut inner.queues;
            let granted = lock(&waiter.state).granted;
            let fifo = &mut queues.fifo[waiter.queue.index()];
            let was_head = fifo.front().is_some_and(|head| Arc::ptr_eq(head, waiter));
            let back = if granted {
                waiter.charge()
            } else {
                fifo.retain(|other| !Arc::ptr_eq(other, waiter));
                self.line.leave(waiter);
                Charge::EMPTY
            };
            let mut pass = self.grant(queues);
            if was_head {
                let fifo = &queues.fifo[waiter.queue.index()];
                pass.wakers
                    .extend(fifo.front().and_then(|head| head.retry()));
            }
            (pass, back)
        };
        // The grant given back first, so that a callback of `finish` that panics does not leak it.
        self.release_all(&back, How::Reserved);
        pass.finish(self);
    }

    /// Grows the charge of `waiter`, which waits in its queue and is not granted, to `charge`,
    /// in place: it keeps its place, its claim grows, and, as the head of its queue, it is tried
    /// again at once and asked to make room for what it needs now. Runs under the manager's lock
    /// (`queues`); the pass is finished once it is dropped.
    pub(crate) fn regrow(&self, queues: &mut Queues, waiter: &Arc<Waiter>, charge: Charge) -> Pass {
        let from = waiter.charge();
        *lock(&waiter.charge) = charge;
        let at = waiter.queue.index();
        self.line.reclaim(&from, &charge);
        let head = queues.fifo[at]
            .front()
            .is_some_and(|head| Arc::ptr_eq(head, waiter));
        if head {
            self.line.heads[at].publish(&charge);
            fence(Ordering::SeqCst);
        }
        let mut pass = self.grant(queues);
        if head && !waiter.granted() {
            pass.wakers.extend(waiter.retry());
        }
        pass
    }

    /// Counts one refusal of a request for `charge` for want of `resource`, and its numbers.
    pub(crate) fn refuse(&self, resource: Resource, charge: &Charge, why: Why) -> Refusal {
        let account = self.account(resource);
        account.refuse();
        account.over(resource, charge.get(resource)).refusal(why)
    }
}

/// What woke a waiting request.
pub(crate) enum Wake {
    /// Its charge was granted.
    Granted,
    /// It is the head of its queue and should try again to make room.
    Retry,
}

/// A request's place in a queue: dropped before it is granted and taken, it leaves the queue.
pub(crate) struct Ticket {
    shared: Arc<Shared>,
    waiter: Arc<Waiter>,
    /// The grant was taken.
    settled: bool,
    /// Called when the ticket is dropped ungranted, before the request leaves its queue.
    leaving: Option<Leaving>,
}

/// What a ticket dropped ungranted calls before its request leaves its queue.
pub(crate) type Leaving = Box<dyn FnOnce() + Send + Sync>;

impl Ticket {
    pub(crate) fn poll_wait(&self, cx: &mut Context<'_>) -> Poll<Wake> {
        let mut state = lock(&self.waiter.state);
        if state.granted {
            return Poll::Ready(Wake::Granted);
        }
        if mem::take(&mut state.retry) {
            return Poll::Ready(Wake::Retry);
        }
        let old = state.waker.replace(cx.waker().clone());
        // The waker it replaces is dropped with no lock held.
        drop(state);
        drop(old);
        Poll::Pending
    }

    /// The granted charge, as the request's reservation.
    pub(crate) fn into_reservation(mut self) -> Reservation {
        self.settled = true;
        Reservation::new(Arc::clone(&self.shared), self.waiter.charge())
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        if !self.settled {
            if let Some(leaving) = self.leaving.take() {
                leaving();
            }
            self.shared.cancel(&self.waiter);
        }
    }
}

/// How a race of some work against `give_up` ended.
pub(crate) enum Raced<T> {
    Done(T),
    GaveUp,
}

/// Runs `work` until it is done or `give_up` fires; work done wins a tie.
pub(crate) async fn race<T>(
    mut give_up: Pin<&mut impl Future<Output = ()>>,
    work: impl Future<Output = T>,
) -> Raced<T> {
    let mut work = pin!(work);
    poll_fn(|cx| {
        if let Poll::Ready(done) = work.as_mut().poll(cx) {
            return Poll::Ready(Raced::Done(done));
        }
        if give_up.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Raced::GaveUp);
        }
        Poll::Pending
    })
    .await
}

impl Manager {
    /// Charges the whole of `charge` if it fits now beside what the requests that wait in the
    /// queues of [`Manager::admit`] claim, or nothing: it makes no room, does not wait and counts
    /// no refusal. So a caller that holds something while it would wait (an open answer of a
    /// store) learns whether it is admitted at once, and if not lets go of it and calls
    /// [`Manager::admit`], which keeps its place behind the requests already waiting.
    pub fn try_admit(&self, charge: &Charge) -> Option<Reservation> {
        self.shared
            .take(charge)
            .ok()
            .map(|()| self.reservation(*charge))
    }

    /// Refuses a request for `charge` at once when it asks more of a resource than the
    /// resource's admission limit holds with nothing else held (the budget, times this process's
    /// share, less the carve-outs, times the admission limit): what such a request would wait
    /// for in [`Manager::admit`] is a raised budget or share alone. A caller that would rather
    /// not wait for that asks this first.
    ///
    /// # Errors
    ///
    /// A [`Refusal`] ([`Why::Full`]) of the first such resource, with its numbers, counted.
    pub fn refuse_beyond_limit(&self, charge: &Charge) -> Result<(), Refusal> {
        match charge
            .parts()
            .find(|&(resource, n)| n > self.shared.account(resource).limit())
        {
            Some((resource, _)) => Err(self.shared.refuse(resource, charge, Why::Full)),
            None => Ok(()),
        }
    }

    /// Admits a request for the whole of `charge`: at once if it fits; else after letting go of
    /// unused items to make room ([`Manager::reserve`], run on the [`Blocking`] runner); else it
    /// waits whole, holding nothing, in the queue of the first resource it lacks, until it is
    /// granted all of it or `give_up` fires.
    ///
    /// A request that does not wait takes only room the waiting requests do not claim. While it
    /// waits, the head of its queue is granted its charge as soon as a release lets it fit, and
    /// tries again to make room for itself when an item turns unused, a budget, share or
    /// carve-out changes, and at each sweep. `give_up` is the caller's own deadline (or any other end of its patience).
    /// A request for more than the budget now allows waits too, since a budget or a share may be
    /// raised again (a hand-over halves a share for a while); its queue's limit and its
    /// `give_up` bound that wait like any other.
    ///
    /// # Errors
    ///
    /// A [`Refusal`] naming the resource and its numbers: [`Why::QueueFull`] when the queue it
    /// would join holds [`Builder::queue_limit`](crate::Builder::queue_limit) requests;
    /// [`Why::WaitedOut`] when `give_up` fired first. Each refusal is counted once, and each
    /// request that waited once.
    pub async fn admit(
        &self,
        charge: &Charge,
        give_up: impl Future<Output = ()>,
    ) -> Result<Reservation, Refusal> {
        let charge = *charge;
        let mut give_up = pin!(give_up);
        let first = match self.shared.take(&charge) {
            Ok(()) => return Ok(self.reservation(charge)),
            Err(short) => short.over.resource,
        };
        let got: Got = Arc::default();
        let job: Box<dyn FnOnce() + Send> = {
            let manager = self.clone();
            let got = Arc::clone(&got);
            Box::new(move || {
                let reserved = manager
                    .reserve_quiet(&charge)
                    .map(|()| manager.reservation(charge));
                *lock(&got) = Some(reserved);
            })
        };
        let ran = race(give_up.as_mut(), self.shared.blocking.run(job)).await;
        if let Raced::GaveUp = ran {
            return Err(self.shared.refuse(first, &charge, Why::WaitedOut));
        }
        let reserved = lock(&got).take();
        let queue = match reserved {
            Some(Ok(reservation)) => return Ok(reservation),
            Some(Err(short)) => short.over.resource,
            // A runner that dropped the job: the request waits as one that found no room.
            None => first,
        };
        let ticket = self.shared.join(charge, queue)?;
        loop {
            let woke = race(give_up.as_mut(), poll_fn(|cx| ticket.poll_wait(cx))).await;
            match woke {
                Raced::Done(Wake::Granted) => return Ok(ticket.into_reservation()),
                Raced::Done(Wake::Retry) => {
                    let manager = self.clone();
                    let job: Box<dyn FnOnce() + Send> = Box::new(move || {
                        let _room = manager.make_room(&charge);
                    });
                    let ran = race(give_up.as_mut(), self.shared.blocking.run(job)).await;
                    if let Raced::GaveUp = ran {
                        break;
                    }
                    self.shared.wake();
                }
                Raced::GaveUp => break,
            }
        }
        drop(ticket);
        Err(self.shared.refuse(queue, &charge, Why::WaitedOut))
    }
}
