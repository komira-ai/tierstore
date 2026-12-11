//! The admission of a tree's mount as a whole (the FUSE front; `served.rs`): a mount takes all it
//! needs or nothing, waits its turn, and is told the numbers when it cannot be admitted.
//!
//! [`Tree::open`](tierstore_tree::Tree::open) opens every pack of a tree at once, so two mounts at
//! the budget of descriptors used to refuse each other part way through their opens. A mount is
//! now one request of the process's resource manager ([`tierstore_limits::Manager::admit`]),
//! charged for all its tree holds (`charge_of`): the tree's bytes (`cache_reserved`, from the
//! evictor's admission), and for each pack the descriptors and the memory an open of its entry
//! reserves (an upper bound: a pack open already costs nothing more) and the descriptors of the
//! mount client's view of it, kept for the mount's life (`CLIENT_FDS_PER_PACK`). It is admitted
//! at once if that fits; else after unused entries are let go of to make room; else it waits,
//! holding nothing, in the manager's bounded queue, until a release, an entry turned unused or a
//! budget change lets it in, or until [`ADMIT_WAIT_MS`] have passed on the trees' timer: then it
//! is refused with the manager's refusal, which names the resource, its budget, what is held and
//! what the mount needed: the admission's refusal (`budget`) for want of the tree's bytes, as a
//! reservation of them alone was refused, `ServeError::Admit` for want of any other resource. A
//! mount that asks more than a budget's admission limit with nothing else held is refused so at
//! once (`full`), not at its deadline: it waits for no release. The wait runs in the async open of the tree,
//! its room-making on the blocking pool (`blocking::WorkLane`), under no lock but the tree's own
//! opening mutex, so the mounts of other trees go on; a second mount of the same tree waits on
//! that mutex, as long at most, then finds the session made.
//!
//! Once admitted, the tree's bytes are checked against the cache device by the admission
//! ([`tierstore_evict::Admission::adopt`], which asks the room of the object cache beside it
//! before it refuses with `enospc`); the client view's descriptors stay with the session
//! ([`Held`]); and the entries' charge is kept in a pool of the manager owned by the session's
//! holder (`Pooled`), which the mount server's opens of the tree draw on (`EntryStore::open_as`):
//! a draw is never refused, and the open of a pack already open gives its part back at once. When
//! the tree is opened, what the pool still holds goes back to the budgets.

use std::future::{Future, poll_fn};
use std::pin::pin;
use std::task::Poll;

use futures::future::BoxFuture;
use tierstore_evict::Reservation;

use super::{ServeError, ServedTrees};

/// The descriptors the mount client of this process keeps for each pack of a tree it opened: the
/// read-only descriptor of the pack's data file and its state memfd, which `open-pack` passes and
/// the mount holds for its life.
#[cfg(test)]
pub(super) const CLIENT_FDS_PER_PACK: u64 = 2;

/// How long a mount waits for its turn, on the trees' timer: for another mount of its tree to open
/// it, then for room in the budgets. Half the time an agent gives a mount before it calls the
/// mount not ready, so that it hears the refusal and its numbers first.
pub(super) const ADMIT_WAIT_MS: u64 = 60_000;

/// What a session holds for its tree: its bytes, reserved from the evictor's admission, and the
/// descriptors of its mount client's view of its packs (none for a tree read in this process).
/// Dropped with the session, which releases both.
pub(in crate::server) struct Held {
    _bytes: Reservation,
    _client: Option<tierstore_limits::Reservation>,
}

impl Held {
    /// The bytes `bytes` alone.
    pub(super) fn bytes(bytes: Reservation) -> Self {
        Self {
            _bytes: bytes,
            _client: None,
        }
    }
}

/// `work`, or `None` when `give_up` is ready first.
pub(super) async fn before<T>(
    work: impl Future<Output = T>,
    give_up: impl Future<Output = ()>,
) -> Option<T> {
    let (mut work, mut give_up) = (pin!(work), pin!(give_up));
    poll_fn(|cx| {
        if let Poll::Ready(done) = work.as_mut().poll(cx) {
            return Poll::Ready(Some(done));
        }
        give_up.as_mut().poll(cx).map(|()| None)
    })
    .await
}

impl ServedTrees {
    /// The trees with mounts that wait until `timer` reaches their deadline, rather than the
    /// machine's clock.
    #[cfg(test)]
    pub(in crate::server) fn with_timer(
        mut self,
        timer: std::sync::Arc<dyn tierstore_fetch::timer::Timer>,
    ) -> Self {
        self.timer = timer;
        self
    }

    /// The deadline of a mount that starts now: [`ADMIT_WAIT_MS`] on the trees' timer.
    pub(super) fn deadline(&self) -> u64 {
        self.timer.now_ms().saturating_add(ADMIT_WAIT_MS)
    }

    /// The lock of `opening`, a tree's opening mutex, once another mount of the tree has opened
    /// it, waited for until `deadline` at most.
    ///
    /// # Errors
    /// [`ServeError::Open`] when `deadline` came first.
    pub(super) async fn opening<'a>(
        &self,
        opening: &'a tokio::sync::Mutex<()>,
        deadline: u64,
    ) -> Result<tokio::sync::MutexGuard<'a, ()>, ServeError> {
        before(opening.lock(), self.give_up(deadline))
            .await
            .ok_or_else(|| {
                let why = "another mount of the tree was opening it until this one's deadline";
                ServeError::Open(why.to_owned())
            })
    }

    /// What is ready once the trees' timer reaches `deadline`.
    pub(super) fn give_up(&self, deadline: u64) -> BoxFuture<'static, ()> {
        self.timer.sleep_until(deadline)
    }

    /// `bytes` reserved from the admission, on a thread of the wait lane: a reservation the device
    /// is short of asks the room beside it, a pass of the local cache's eviction that removes files
    /// and waits for the pass that runs, which is no work for a runtime worker. A thread that
    /// gives no answer is an error of the open.
    pub(super) async fn reserve(&self, bytes: u64) -> Result<Reservation, ServeError> {
        let admission = self.admission.clone();
        crate::blocking::wait(move || admission.reserve(bytes))
            .await
            .map_err(|error| ServeError::Open(error.to_string()))?
            .map_err(ServeError::Refused)
    }

    /// The bytes the sessions reserve from the admission now.
    #[cfg(test)]
    pub(in crate::server) fn reserved(&self) -> u64 {
        self.admission.held_bytes()
    }

    /// The admission the sessions reserve their bytes from.
    #[cfg(test)]
    pub(in crate::server) fn admission(&self) -> tierstore_evict::Admission {
        self.admission.clone()
    }
}
