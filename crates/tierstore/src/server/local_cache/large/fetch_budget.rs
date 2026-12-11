//! The budget of the fetch engine of a read path over an S3 cold store
//! ([`stack::start`](super::stack::start)): the parts it sends the store at once.
//!
//! An S3 store is not a drive. Every request to it takes one of the process's connections to the
//! store, whose number is the `s3_connections` budget of the process's resource manager
//! (`tierstore-limits`, from the settings: `docs/design/resource-budgets.md`), so the parts the
//! engine has in flight are bounded by that budget and by nothing else. A part that finds every
//! connection taken waits for one, in the order of the store's queue of requests waiting for a
//! connection (`objstore_s3::s3::RequestClass`): a connection let go goes to the waiting part of
//! the best class, demand, then prepare, then background, the oldest of that class first, and a
//! part finds one free only when none waits. A part of several connections (a degraded read's
//! `k`) that does not fit the connections let go so far keeps them for itself until it does, so
//! no worse class passes it. No part is paced, and no connection is set aside for a class. A part
//! waits here with no bound of time: a worse class waits while better ones keep every connection,
//! and the engine has at most `acquire_slots` parts of each class waiting at once. The budget is
//! read once, at the start.
//!
//! The budget learns nothing from the store's answers, and keeps nothing of a slow spell: a node
//! idle since has the whole budget at its next request. The store says it is overloaded itself,
//! with `503 Slow Down`, and that is answered for the part it refused alone: the upstream gives the
//! engine `Unavailable` with a wait of [`RETRY_AFTER_MS`](super::upstream::RETRY_AFTER_MS), and the
//! engine sends that part again after the longer of that wait and its own backoff.
//!
//! The part size `P` of a pack is the design's size for the pack's size class (4.4), with no
//! ladder.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tierstore_fetch::plan::size_class;
use tierstore_fetch_api::budget::{Budget, Charge, Observation, Permit};
use tierstore_fetch_api::ids::Class;
use tierstore_limits::{Manager, Resource};
use tokio::sync::Notify;

/// One mebibyte.
const MIB: u64 = 1 << 20;

/// The parts the engine sends the store at once: one for each of the process's connections to
/// it.
#[derive(Debug)]
pub(crate) struct FetchBudget {
    /// The connections free and the parts waiting for them.
    grants: Arc<Grants>,
    /// The number of connections (at least one).
    total: u32,
}

/// The connections of a [`FetchBudget`] not granted, and the parts waiting for them, a queue for
/// each class, best first.
#[derive(Debug)]
struct Grants {
    state: Mutex<Granting>,
}

#[derive(Debug, Default)]
struct Granting {
    /// The connections granted to no part.
    free: u32,
    /// The parts waiting, a queue for each class in the order of [`rank`].
    queues: [VecDeque<Waiter>; CLASSES],
    /// The number of the next part to wait.
    next: u64,
}

/// A part waiting for its connections.
#[derive(Debug)]
struct Waiter {
    /// Its number, to find it again when it stops waiting.
    id: u64,
    /// The connections it needs.
    parts: u32,
    /// Told once its connections are granted.
    granted: Arc<Granted>,
}

/// Whether the connections of a waiting part were granted, and the wake of the part.
#[derive(Debug, Default)]
struct Granted {
    done: Mutex<bool>,
    wake: Notify,
}

/// The classes of the engine, a queue of waiting parts for each.
const CLASSES: usize = 3;

/// The place of `class` in the order of the queues: demand, prepare, background.
fn rank(class: Class) -> usize {
    match class {
        Class::Demand => 0,
        Class::Prepare => 1,
        Class::Background => 2,
    }
}

/// `mutex`, locked; a holder that panicked left nothing half done that a later holder trips on
/// (each change is one assignment or one queue operation).
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Grants {
    /// `parts` connections let go: granted to the waiting parts, in their order, as long as the
    /// first of them fits.
    fn let_go(&self, parts: u32) {
        let mut state = lock(&self.state);
        state.free += parts;
        state.grant();
    }
}

impl Granting {
    /// Grants the connections free to the first waiting part of the best class, as long as it
    /// fits.
    fn grant(&mut self) {
        let first = |queues: &[VecDeque<Waiter>; CLASSES]| {
            let mut firsts = queues.iter().enumerate();
            firsts.find_map(|(class, queue)| Some((class, queue.front()?.parts)))
        };
        while let Some((class, parts)) = first(&self.queues) {
            if parts > self.free {
                return;
            }
            self.free -= parts;
            let granted = self.queues[class].pop_front();
            granted.into_iter().for_each(|first| first.granted.grant());
        }
    }
}

impl Granted {
    /// The part's connections are granted: it is woken to take them.
    fn grant(&self) {
        *lock(&self.done) = true;
        self.wake.notify_one();
    }
}

/// A part in the queue of its class until it is granted its connections or stops waiting: when
/// it stops waiting, it leaves the queue, and connections granted to it that it did not take go
/// to the next waiting part.
struct Queued {
    grants: Arc<Grants>,
    class: usize,
    id: u64,
    parts: u32,
    granted: Arc<Granted>,
    /// Whether it took its connections: its permit now gives them back.
    taken: bool,
}

impl Queued {
    /// Waits until the part's connections are granted, and takes them.
    async fn granted(&mut self) {
        loop {
            let notified = self.granted.wake.notified();
            if *lock(&self.granted.done) {
                self.taken = true;
                return;
            }
            notified.await;
        }
    }
}

impl Drop for Queued {
    fn drop(&mut self) {
        if self.taken {
            return;
        }
        let mut state = lock(&self.grants.state);
        let queue = &mut state.queues[self.class];
        match queue.iter().position(|waiter| waiter.id == self.id) {
            Some(at) => {
                queue.remove(at);
                // A part of several connections that left the head may let a smaller one fit.
                state.grant();
            }
            // Granted, and not taken: its connections go to the next waiting part.
            None => {
                state.free += self.parts;
                state.grant();
            }
        }
    }
}

impl FetchBudget {
    /// A budget of `connections` parts at once (at least one).
    #[must_use]
    pub(crate) fn of_connections(connections: u64) -> Self {
        let total = u32::try_from(connections).unwrap_or(u32::MAX).max(1);
        let state = Granting {
            free: total,
            ..Granting::default()
        };
        Self {
            grants: Arc::new(Grants {
                state: Mutex::new(state),
            }),
            total,
        }
    }

    /// The parts that may be in flight at once.
    #[must_use]
    pub(crate) fn ceiling(&self) -> u32 {
        self.total
    }

    /// The parts in flight now.
    #[must_use]
    pub(crate) fn in_flight(&self) -> u32 {
        self.total.saturating_sub(lock(&self.grants.state).free)
    }

    /// The permit of `parts` connections taken: dropped, it lets them go.
    fn permit(&self, parts: u32) -> Permit {
        let grants = Arc::clone(&self.grants);
        Permit::new(move || grants.let_go(parts))
    }
}

/// The budget of the engine of a read path in a process whose resources `limits` manages: its
/// `s3_connections` budget now.
#[must_use]
pub(super) fn of(limits: &Manager) -> FetchBudget {
    FetchBudget::of_connections(limits.row(Resource::S3Connections).budget)
}

#[async_trait::async_trait]
impl Budget for FetchBudget {
    async fn acquire(&self, charge: Charge) -> Permit {
        // A degraded read is charged its `k` parts; never more than the whole budget, so that it
        // can be granted.
        let parts = charge.parts.clamp(1, self.total);
        let class = rank(charge.class);
        let mut queued = {
            let mut state = lock(&self.grants.state);
            // A part finds connections free only when no part waits: one let go goes to them.
            let waits = state.queues.iter().any(|queue| !queue.is_empty());
            if !waits && parts <= state.free {
                state.free -= parts;
                return self.permit(parts);
            }
            let id = state.next;
            state.next += 1;
            let granted = Arc::new(Granted::default());
            state.queues[class].push_back(Waiter {
                id,
                parts,
                granted: Arc::clone(&granted),
            });
            Queued {
                grants: Arc::clone(&self.grants),
                class,
                id,
                parts,
                granted,
                taken: false,
            }
        };
        queued.granted().await;
        self.permit(parts)
    }

    fn observe(&self, _observation: Observation) {}

    fn part_size(&self, pack_size: u64) -> u64 {
        // 4.4: 32 MiB parts for a pack up to 512 MiB, 64 MiB above.
        match size_class(pack_size) {
            0 | 1 => 32 * MIB,
            _ => 64 * MIB,
        }
    }
}
