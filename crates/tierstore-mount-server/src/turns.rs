//! The turns of the blocking calls that open packs: where the server runs them ([`Lane`]), how
//! many at once (the lane's [`Lane::limit`]), and in what order the calls past that wait
//! ([`Turns`]).
//!
//! Every `open-pack` runs one blocking call (the entry's open and the attach of the holder's
//! region, which create, sync and fold the entry's files). A mount opens every pack of its tree at
//! once, so a wave of mounts asks for many of them together. They run on the lane the process
//! gives the server, at most its limit at once; the others wait here, holding no thread, each in
//! the queue of its holder.

use std::collections::VecDeque;
use std::future::Future;
use std::num::NonZeroUsize;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use tierstore_fetch_api::clock::Clock;
use tierstore_fetch_api::ids::HolderId;
use tokio::sync::oneshot;
use tokio::task::JoinError;

use crate::registry::{Holder, lock};

/// A blocking call, boxed.
pub type Call = Box<dyn FnOnce() + Send>;

/// What [`Lane::run`] gives: ready once the call has run.
pub type Ran = Pin<Box<dyn Future<Output = Result<(), JoinError>> + Send>>;

/// Where the server runs the blocking calls that open packs, and how many of them may run at
/// once: the process that runs the server gives it one of its own (tierstore's work lane of its
/// blocking calls), or [`PoolLane`].
pub trait Lane: Send + Sync {
    /// How many of the server's calls may run at once: the rest wait for their turn.
    fn limit(&self) -> NonZeroUsize;

    /// Runs `call` on a blocking thread; ready once it has run, with tokio's error if it panicked
    /// or the runtime shut down first.
    fn run(&self, call: Call) -> Ran;
}

/// A [`Lane`] of tokio's blocking pool, `limit` calls at once.
#[derive(Debug, Clone, Copy)]
pub struct PoolLane {
    limit: NonZeroUsize,
}

impl PoolLane {
    /// The pool of the runtime, `limit` calls at once.
    #[must_use]
    pub fn new(limit: NonZeroUsize) -> Self {
        Self { limit }
    }
}

impl Lane for PoolLane {
    fn limit(&self) -> NonZeroUsize {
        self.limit
    }

    fn run(&self, call: Call) -> Ran {
        let spawned = tokio::task::spawn_blocking(call);
        Box::pin(spawned)
    }
}

/// The calls that wait for a turn, by the key of their queue, and how many run: a call starts
/// when fewer than `limit` run, else once one ends; the keys take their turns one call each, in
/// the order they asked, and a key's calls run in the order they came. So a key of one call waits
/// behind one call of each key ahead of it, not behind their whole queues.
#[derive(Debug)]
pub(crate) struct Turns<K, C> {
    /// The keys with calls that wait, in the order they take their next turn: each with its next
    /// call and the calls after it.
    order: VecDeque<(K, C, VecDeque<C>)>,
    running: usize,
    limit: usize,
    waiting: usize,
}

impl<K: PartialEq, C> Turns<K, C> {
    /// No call, `limit` at once.
    pub(crate) fn new(limit: NonZeroUsize) -> Self {
        Self {
            order: VecDeque::new(),
            running: 0,
            limit: limit.get(),
            waiting: 0,
        }
    }

    /// `call` of `key` asks for its turn, after the calls of `key` that wait; a key with none
    /// joins at the back. The calls that start now (it, if fewer than the limit run).
    pub(crate) fn push(&mut self, key: K, call: C) -> Vec<C> {
        match self.order.iter_mut().find(|(k, _, _)| *k == key) {
            Some((_, _, rest)) => rest.push_back(call),
            None => self.order.push_back((key, call, VecDeque::new())),
        }
        self.waiting += 1;
        self.start()
    }

    /// A call that ran ended: the calls that start now.
    pub(crate) fn done(&mut self) -> Vec<C> {
        self.running = self.running.saturating_sub(1);
        self.start()
    }

    /// The calls that wait for their turn.
    pub(crate) fn waiting(&self) -> usize {
        self.waiting
    }

    /// Takes the next calls while fewer than the limit run, one of each key in turn: a key with
    /// more goes to the back.
    fn start(&mut self) -> Vec<C> {
        let mut started = Vec::new();
        while self.running < self.limit
            && let Some((key, call, mut rest)) = self.order.pop_front()
        {
            if let Some(next) = rest.pop_front() {
                self.order.push_back((key, next, rest));
            }
            self.running += 1;
            self.waiting -= 1;
            started.push(call);
        }
        started
    }
}

/// A call that waits for its turn: the holder it opens a pack for, when it asked, the call, and
/// where its end is told.
struct Waiting {
    holder: Arc<Holder>,
    asked_ms: u64,
    call: Call,
    ran: oneshot::Sender<Result<(), JoinError>>,
}

/// The turns of the server's pack opens on its lane, timed on its clock.
pub(crate) struct Opens {
    lane: Arc<dyn Lane>,
    clock: Arc<dyn Clock>,
    turns: Mutex<Turns<HolderId, Waiting>>,
    /// Told the count of the calls that wait, each time it moves, under the lock of `turns`: it
    /// must not block.
    waiting: Box<dyn Fn(usize) + Send + Sync>,
}

impl Opens {
    /// The turns of `lane`, timed on `clock`, telling `waiting` the count of the calls that wait.
    pub(crate) fn new(
        lane: Arc<dyn Lane>,
        clock: Arc<dyn Clock>,
        waiting: Box<dyn Fn(usize) + Send + Sync>,
    ) -> Arc<Self> {
        let turns = Mutex::new(Turns::new(lane.limit()));
        Arc::new(Self {
            lane,
            clock,
            turns,
            waiting,
        })
    }

    /// Runs `f`, a blocking call that opens a pack for `holder`, in the holder's turn; its answer,
    /// or `None` when it never ran (the runtime stopped first). A panic of `f` is this task's
    /// panic. The call runs whether or not its caller still waits for it, as a call on tokio's
    /// blocking pool does.
    pub(crate) async fn run<T: Send + 'static>(
        self: &Arc<Self>,
        holder: &Arc<Holder>,
        f: impl FnOnce() -> T + Send + 'static,
    ) -> Option<T> {
        let answer = Arc::new(Mutex::new(None));
        let (ran, done) = oneshot::channel();
        let call: Call = {
            let answer = Arc::clone(&answer);
            Box::new(move || *lock(&answer) = Some(f()))
        };
        let waiting = Waiting {
            holder: Arc::clone(holder),
            asked_ms: self.clock.now_ms(),
            call,
            ran,
        };
        let started = {
            let mut turns = lock(&self.turns);
            let started = turns.push(holder.id, waiting);
            // Told under the lock, so the counts are told in the order they were.
            (self.waiting)(turns.waiting());
            started
        };
        self.start(started);
        // The sender is dropped without a word only when the task that ran the call was dropped
        // with the runtime.
        if let Ok(Err(error)) = done.await
            && error.is_panic()
        {
            std::panic::resume_unwind(error.into_panic());
        }
        lock(&answer).take()
    }

    /// Runs each of `started` on the lane, in a task of its own; as each ends, the calls whose
    /// turn it gives.
    fn start(self: &Arc<Self>, started: Vec<Waiting>) {
        for waiting in started {
            let Waiting {
                holder,
                asked_ms,
                call,
                ran,
            } = waiting;
            holder.waited_turn(self.clock.now_ms().saturating_sub(asked_ms));
            let running = self.lane.run(call);
            let opens = Arc::clone(self);
            tokio::spawn(async move {
                let _ = ran.send(running.await);
                let next = {
                    let mut turns = lock(&opens.turns);
                    let next = turns.done();
                    (opens.waiting)(turns.waiting());
                    next
                };
                opens.start(next);
            });
        }
    }
}

#[cfg(test)]
#[path = "turns_tests.rs"]
mod tests;
