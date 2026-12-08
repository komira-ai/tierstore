//! What a test asks of the connections a front of the service holds: how many are open now and
//! the most open at once ([`FakeS3::connections_open`], [`FakeS3::most_connections_open`]), and
//! the most requests it held at once between reading a head and writing the answer
//! ([`FakeS3::most_requests_at_once`]). For a test of the bound of a client's connections to
//! each endpoint.

use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::Notify;

use super::{FakeS3, State};

/// The counts of one front.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct FrontCounts {
    open: usize,
    most_open: usize,
    busy: usize,
    most_busy: usize,
}

/// Which count a [`Counted`] holds one of.
#[derive(Clone, Copy)]
pub(super) enum Count {
    /// A connection, from its accept until it closes.
    Open,
    /// A request, from its head read until its answer is written or its connection ends.
    Busy,
}

/// One of a front's [`Count`], taken back when dropped; each change wakes [`FakeS3::wait_for`].
pub(super) struct Counted {
    state: Arc<Mutex<State>>,
    changed: Arc<Notify>,
    front: usize,
    count: Count,
}

impl Counted {
    /// Counts one more `count` of front `front`.
    pub(super) fn begin(
        state: &Arc<Mutex<State>>,
        changed: &Arc<Notify>,
        front: usize,
        count: Count,
    ) -> Self {
        {
            let mut held = state.lock().unwrap_or_else(PoisonError::into_inner);
            let counts = held.conns.entry(front).or_default();
            let (now, most) = match count {
                Count::Open => (&mut counts.open, &mut counts.most_open),
                Count::Busy => (&mut counts.busy, &mut counts.most_busy),
            };
            *now += 1;
            *most = (*most).max(*now);
        }
        changed.notify_waiters();
        Self {
            state: Arc::clone(state),
            changed: Arc::clone(changed),
            front,
            count,
        }
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        {
            let mut held = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let counts = held.conns.entry(self.front).or_default();
            match self.count {
                Count::Open => counts.open -= 1,
                Count::Busy => counts.busy -= 1,
            }
        }
        self.changed.notify_waiters();
    }
}

/// The calls of a test on the connections of this front.
impl FakeS3 {
    fn counts(&self) -> FrontCounts {
        let state = self.lock();
        state.conns.get(&self.front).copied().unwrap_or_default()
    }

    /// How many connections to this front are open now: accepted and not yet closed.
    #[must_use]
    pub fn connections_open(&self) -> usize {
        self.counts().open
    }

    /// The most connections to this front that were open at once so far.
    #[must_use]
    pub fn most_connections_open(&self) -> usize {
        self.counts().most_open
    }

    /// The most requests this front held at once so far, each from the read of its head until
    /// its answer was written (or its connection ended): with one request on a connection at a
    /// time, the most connections that carried a request at once.
    #[must_use]
    pub fn most_requests_at_once(&self) -> usize {
        self.counts().most_busy
    }
}
