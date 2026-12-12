//! A request admitted whole whose charge grows while it waits: a job whose parts arrive one by one
//! (section 5a.3 of `docs/design/resource-budgets.md`).
//!
//! A job names its trees one request at a time, and each tree's holds and descriptors are part of
//! the job's one charge, all or none: a job never holds one tree while it waits for another, so
//! the holds of two jobs cannot wait on each other. A part that arrives while the job's request is
//! not granted yet is added to it ([`Job::grow`]): a request that waits in a queue grows in place
//! and keeps its place, and the head of its queue is tried again at once. Once the request is
//! granted (or refused, or gave up), it grows no more: a part that comes then is the caller's to
//! admit at once or refuse, never to queue behind its own job.

use std::future::{Future, poll_fn};
use std::pin::pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::charge::Charge;
use crate::manager::{Manager, Reservation};
use crate::queue::{Got, Leaving, Raced, Waiter, Wake, race};
use crate::refusal::{Refusal, Why};

/// What changes of a job's request, under its own small lock (taken after the manager's).
struct State {
    /// What the job needs: every part added so far.
    charge: Charge,
    /// The request's place in a queue, while it waits in one.
    waiter: Option<Arc<Waiter>>,
    /// The request was granted, refused or gave up: it grows no more.
    done: bool,
}

/// Ends the request whose state is `state`: it grows no more.
fn end(state: &Mutex<State>) {
    let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
    state.done = true;
    state.waiter = None;
}

/// Ends a job's request when its admission ends, however it ends.
struct Ends<'a>(&'a Job);

impl Drop for Ends<'_> {
    fn drop(&mut self) {
        self.0.end();
    }
}

/// The request of a job ([`Manager::job`]). Clones are handles of the one request: one task waits
/// for it ([`Job::admit`]), the others add their parts ([`Job::grow`]).
#[derive(Clone)]
pub struct Job {
    manager: Manager,
    state: Arc<Mutex<State>>,
}

impl std::fmt::Debug for Job {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Job")
            .field("charge", &self.charge())
            .finish_non_exhaustive()
    }
}

impl Manager {
    /// The request of a job whose first part needs `charge`: nothing is charged until it is
    /// admitted ([`Job::admit`]).
    pub fn job(&self, charge: &Charge) -> Job {
        Job {
            manager: self.clone(),
            state: Arc::new(Mutex::new(State {
                charge: *charge,
                waiter: None,
                done: false,
            })),
        }
    }
}

impl Job {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What the job needs now: every part added so far.
    pub fn charge(&self) -> Charge {
        self.state().charge
    }

    /// Adds `more` to what the job needs, while its request is not granted, refused or given up:
    /// whether it was added. A request that waits in a queue grows in place and keeps its place;
    /// the head of its queue is tried again at once (it may be granted now) and asked to make room
    /// for what it needs now. Takes the manager's lock, then the request's.
    pub fn grow(&self, more: &Charge) -> bool {
        let shared = &self.manager.shared;
        let pass = {
            let mut inner = shared.inner();
            let mut state = self.state();
            if state.done || state.waiter.as_ref().is_some_and(|w| w.granted()) {
                return false;
            }
            state.charge = state.charge.saturating_add(more);
            let charge = state.charge;
            match state.waiter.clone() {
                Some(waiter) => shared.regrow(&mut inner.queues, &waiter, charge),
                None => return true,
            }
        };
        pass.finish(shared);
        true
    }

    /// The reservation `got` of `charge`, if it is still all the job needs: the request is then
    /// done. A job that grew meanwhile releases it and is told to ask again.
    fn settle(&self, got: Reservation) -> Option<Reservation> {
        let mut state = self.state();
        if state.charge != got.charge() {
            return None;
        }
        state.done = true;
        Some(got)
    }

    /// Ends the request: it grows no more.
    fn end(&self) {
        end(&self.state);
    }

    /// Admits the job whole, as [`Manager::admit`] admits a request, with what it needs when it is
    /// granted: at once if that fits beside what waiting requests claim; else after unused items
    /// are let go of; else it waits, holding nothing, in the queue of the first resource it lacks,
    /// growing in place as parts are added ([`Job::grow`]), until it is granted all of it or
    /// `give_up` fires. A job that grew while it was charged without waiting releases what it
    /// was charged and asks again for all it needs, so it is never granted part of it. Call it
    /// once.
    ///
    /// # Errors
    ///
    /// As [`Manager::admit`], with the numbers of what the job needed when it was refused.
    pub async fn admit(&self, give_up: impl Future<Output = ()>) -> Result<Reservation, Refusal> {
        let manager = &self.manager;
        let shared = &manager.shared;
        // However the request ends, a dropped future included, it grows no more after.
        let _ends = Ends(self);
        let mut give_up = pin!(give_up);
        // At once, with what the job needs now; asked again if it grew meanwhile.
        let first = loop {
            let charge = self.charge();
            match shared.take(&charge) {
                Ok(()) => {
                    if let Some(granted) = self.settle(manager.reservation(charge)) {
                        return Ok(granted);
                    }
                }
                Err(short) => break short.over.resource,
            }
        };
        let got: Got = Arc::default();
        let job: Box<dyn FnOnce() + Send> = {
            let (manager, got, charge) = (manager.clone(), Arc::clone(&got), self.charge());
            Box::new(move || {
                let reserved = manager
                    .reserve_quiet(&charge)
                    .map(|()| manager.reservation(charge));
                *crate::queue::lock(&got) = Some(reserved);
            })
        };
        let ran = race(give_up.as_mut(), shared.blocking.run(job)).await;
        if let Raced::GaveUp = ran {
            return Err(shared.refuse(first, &self.charge(), Why::WaitedOut));
        }
        let reserved = crate::queue::lock(&got).take();
        let queue = match reserved {
            Some(Ok(reservation)) => match self.settle(reservation) {
                Some(granted) => return Ok(granted),
                // It grew while the room was made: it waits for all it needs now.
                None => first,
            },
            Some(Err(short)) => short.over.resource,
            None => first,
        };
        let state = Arc::clone(&self.state);
        let leaving: Leaving = Box::new(move || end(&state));
        let ticket = shared.join_with(
            queue,
            || self.charge(),
            |waiter| self.state().waiter = Some(Arc::clone(waiter)),
            Some(leaving),
        )?;
        loop {
            let woke = race(give_up.as_mut(), poll_fn(|cx| ticket.poll_wait(cx))).await;
            match woke {
                Raced::Done(Wake::Granted) => return Ok(ticket.into_reservation()),
                Raced::Done(Wake::Retry) => {
                    let (manager, charge) = (manager.clone(), self.charge());
                    let job: Box<dyn FnOnce() + Send> = Box::new(move || {
                        let _room = manager.make_room(&charge);
                    });
                    let ran = race(give_up.as_mut(), shared.blocking.run(job)).await;
                    if let Raced::GaveUp = ran {
                        break;
                    }
                    shared.wake();
                }
                Raced::GaveUp => break,
            }
        }
        let charge = self.charge();
        // Done before the ticket leaves its queue (its `leaving`): a part that comes after is
        // not added to a request no longer waiting.
        drop(ticket);
        Err(shared.refuse(queue, &charge, Why::WaitedOut))
    }
}
