//! The slots of the request bodies the S3 front takes at once (`server.max_concurrent_puts`):
//! who gets the next one when they are all taken, and how long a body waits for one.
//!
//! - **A free slot** is taken at once. When every slot is taken, the body waits in the queue of
//!   its client, the address its connection came from ([`Client`]), first come first served
//!   within that client. No byte of its body is read while it waits.
//! - **A slot that is freed** goes to the client that waits and holds the fewest slots; of
//!   clients that hold as many, to the one whose first waiting body came earliest. So the bodies
//!   of one client take every slot only while no other client waits, and a client with one body
//!   waiting gets the next slot that is freed, however many bodies another client has waiting
//!   before it.
//! - **A waiting body is refused** (503 `SlowDown`, by its caller) only when
//!   [`put_permit_wait`](super::ServerConfig::put_permit_wait) has passed with no slot freed:
//!   counted from when it began to wait, or from the last slot freed if that came later. While
//!   the server finishes bodies the queue moves and a body waits for its turn; only a server that
//!   finished none for that long, whose bodies are stuck, turns new ones away. A wait of zero
//!   refuses a body that finds no free slot at once.
//!
//! The wait is the runtime's time (`tokio::time`). The bodies waiting now are a gauge
//! (`bounds`).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::net::IpAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::Notify;
use tokio::time::Instant;

tokio::task_local! {
    /// The client of the request whose future this is: set once for the whole of the request
    /// ([`Client::scope`]), so that every call that takes a slot for it (a streamed body, a body
    /// read whole, a copy) takes it in that client's name.
    static CLIENT: Client;
}

/// Who a body is from, for the fair share of the slots: the IP address of the connection the
/// request came on, or none for a request handed to the server in the process
/// ([`Server::handle`](super::Server::handle)). The port is not part of it: the connections of
/// one client are one client. Clients behind one address (a NAT, a proxy) are one client, and
/// their bodies share its queue, first come first served.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Client(Option<IpAddr>);

impl Client {
    /// The client at `address`.
    pub(crate) const fn at(address: IpAddr) -> Self {
        Self(Some(address))
    }

    /// The client of the request being answered on this task, or the client of none outside a
    /// request's [`scope`](Self::scope).
    pub(crate) fn current() -> Self {
        CLIENT.try_with(|client| *client).unwrap_or_default()
    }

    /// Runs `answering`, the answer to a request of this client, with this client as
    /// [`current`](Self::current).
    pub(crate) async fn scope<F: Future>(self, answering: F) -> F::Output {
        CLIENT.scope(self, answering).await
    }
}

/// The slots of the bodies, shared by every request of a server.
#[derive(Debug)]
pub(crate) struct Slots {
    /// How many there are.
    most: usize,
    /// Who holds them and who waits.
    state: Mutex<State>,
}

/// Who holds the slots and who waits for one.
#[derive(Debug, Default)]
struct State {
    /// The slots taken, those given to a waiter that has not yet woken among them.
    taken: usize,
    /// The slots each client holds; a client that holds none is not in it.
    held: BTreeMap<Client, usize>,
    /// The waiting bodies of each client, in the order they came; a client with none waiting is
    /// not in it.
    queues: BTreeMap<Client, VecDeque<Waiter>>,
    /// The tickets of the waiters that were given a slot and have not yet woken to take it.
    granted: BTreeSet<u64>,
    /// The ticket of the next waiter.
    next: u64,
    /// When a slot was last freed, if one ever was.
    freed_at: Option<Instant>,
}

/// A body that waits for a slot.
#[derive(Debug)]
struct Waiter {
    /// Its place among all the waiters, which orders the clients of a tie.
    ticket: u64,
    /// Woken when it is given a slot.
    wake: Arc<Notify>,
}

/// A slot that a body holds: dropping it frees the slot, which goes to the next waiter.
#[derive(Debug)]
pub(crate) struct Slot {
    slots: Arc<Slots>,
    client: Client,
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.slots.free(self.client);
    }
}

/// What a waiter finds when it looks.
enum Look {
    /// It was given a slot.
    Granted,
    /// It waits on, until this deadline at the latest.
    Until(Instant),
    /// No slot was freed for the whole wait: it has left the queue.
    Refused,
}

impl Slots {
    /// `most` slots, none of them taken.
    pub(crate) fn new(most: usize) -> Arc<Self> {
        Arc::new(Self {
            most,
            state: Mutex::default(),
        })
    }

    /// The slots not taken now.
    pub(crate) fn free_count(&self) -> usize {
        self.most.saturating_sub(self.lock().taken)
    }

    /// The bodies waiting for a slot now.
    pub(crate) fn waiting(&self) -> usize {
        self.lock().queues.values().map(VecDeque::len).sum()
    }

    /// A free slot for `client` now, if there is one.
    pub(crate) fn try_take(self: &Arc<Self>, client: Client) -> Option<Slot> {
        let mut state = self.lock();
        if state.taken >= self.most {
            return None;
        }
        state.hold(client);
        Some(self.slot(client))
    }

    /// A slot for `client`: at once if one is free, otherwise once one is given to it (module
    /// docs), or none when `wait` passes with no slot freed.
    pub(crate) async fn take(self: &Arc<Self>, client: Client, wait: Duration) -> Option<Slot> {
        if wait.is_zero() {
            return self.try_take(client);
        }
        let since = Instant::now();
        let mut waiting = match self.take_or_queue(client) {
            Ok(slot) => return Some(slot),
            Err(waiting) => waiting,
        };
        let wake = Arc::clone(&waiting.wake);
        loop {
            let woken = wake.notified();
            match self.look(&waiting, since, wait) {
                Look::Granted => return Some(waiting.taken()),
                Look::Refused => {
                    waiting.left = true;
                    return None;
                }
                Look::Until(deadline) => {
                    tokio::select! {
                        () = woken => {}
                        () = tokio::time::sleep_until(deadline) => {}
                    }
                }
            }
        }
    }

    /// A free slot for `client`, or else its place at the end of its client's queue, under one
    /// lock: a slot freed between a look that found none free and the entry into the queue would
    /// otherwise stay free while the body waited behind it.
    fn take_or_queue(self: &Arc<Self>, client: Client) -> Result<Slot, Waiting> {
        let mut state = self.lock();
        if state.taken < self.most {
            state.hold(client);
            return Ok(self.slot(client));
        }
        let wake = Arc::new(Notify::new());
        let ticket = state.next;
        state.next += 1;
        let waiter = Waiter {
            ticket,
            wake: Arc::clone(&wake),
        };
        state.queues.entry(client).or_default().push_back(waiter);
        Err(Waiting {
            slots: Arc::clone(self),
            client,
            ticket,
            wake,
            left: false,
        })
    }

    /// Whether `waiting` was given a slot, and if not, until when it waits: `wait` after `since`
    /// or after the last slot freed, whichever is later. A waiter whose wait is over leaves the
    /// queue here, under the same lock as the look, so that no slot is given to it after.
    fn look(&self, waiting: &Waiting, since: Instant, wait: Duration) -> Look {
        let mut state = self.lock();
        if state.granted.remove(&waiting.ticket) {
            return Look::Granted;
        }
        let from = state.freed_at.map_or(since, |freed| freed.max(since));
        let deadline = from + wait;
        if Instant::now() < deadline {
            return Look::Until(deadline);
        }
        state.leave(waiting.client, waiting.ticket);
        Look::Refused
    }

    /// Frees a slot `client` held: it goes to the next waiter, if any (module docs).
    fn free(&self, client: Client) {
        let mut state = self.lock();
        state.freed_at = Some(Instant::now());
        state.unhold(client);
        state.give();
    }

    /// The slot `client` was counted to hold.
    fn slot(self: &Arc<Self>, client: Client) -> Slot {
        Slot {
            slots: Arc::clone(self),
            client,
        }
    }

    /// The state, which no holder leaves half changed: a panic under the lock leaves it as whole
    /// as it was.
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl State {
    /// Counts a slot taken by `client`.
    fn hold(&mut self, client: Client) {
        self.taken += 1;
        *self.held.entry(client).or_default() += 1;
    }

    /// Counts a slot `client` held as free.
    fn unhold(&mut self, client: Client) {
        self.taken = self.taken.saturating_sub(1);
        let held = self.held.entry(client).or_default();
        *held = held.saturating_sub(1);
        if *held == 0 {
            self.held.remove(&client);
        }
    }

    /// Gives the slot just freed to the first waiter of the client that waits and holds the
    /// fewest, the earliest first waiter breaking a tie; with no waiter it stays free.
    fn give(&mut self) {
        let held = &self.held;
        let order = |client: &Client, queue: &VecDeque<Waiter>| {
            let holds = held.get(client).copied().unwrap_or(0);
            (holds, queue.front().map_or(u64::MAX, |first| first.ticket))
        };
        let next = self
            .queues
            .iter_mut()
            .min_by_key(|(client, queue)| order(client, queue));
        let Some((client, queue)) = next else {
            return;
        };
        let client = *client;
        // A queue in the map is never empty, so this is its first waiter.
        let first = queue.pop_front();
        if queue.is_empty() {
            self.queues.remove(&client);
        }
        first
            .into_iter()
            .for_each(|waiter| self.grant(client, waiter));
    }

    /// Gives `waiter` of `client` a slot, and wakes it to take it.
    fn grant(&mut self, client: Client, waiter: Waiter) {
        self.hold(client);
        self.granted.insert(waiter.ticket);
        waiter.wake.notify_one();
    }

    /// Takes the waiter `ticket` of `client` off its queue.
    fn leave(&mut self, client: Client, ticket: u64) {
        if let Some(queue) = self.queues.get_mut(&client) {
            queue.retain(|waiter| waiter.ticket != ticket);
            if queue.is_empty() {
                self.queues.remove(&client);
            }
        }
    }
}

/// A body in the queue. Dropped before it took its slot (the request was dropped while it
/// waited), it leaves the queue, and frees a slot that was given to it in the meantime.
struct Waiting {
    slots: Arc<Slots>,
    client: Client,
    ticket: u64,
    wake: Arc<Notify>,
    /// Whether it has left the queue or taken its slot, so that there is nothing to undo.
    left: bool,
}

impl Waiting {
    /// The slot it was given.
    fn taken(mut self) -> Slot {
        self.left = true;
        self.slots.slot(self.client)
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        if self.left {
            return;
        }
        let given = {
            let mut state = self.slots.lock();
            state.leave(self.client, self.ticket);
            state.granted.remove(&self.ticket)
        };
        if given {
            self.slots.free(self.client);
        }
    }
}

#[cfg(test)]
#[path = "admission_tests.rs"]
mod tests;
