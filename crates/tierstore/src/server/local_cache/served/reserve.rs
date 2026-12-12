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
#[cfg(target_os = "linux")]
use tierstore_entry::inproc::open_charge;
use tierstore_evict::Reservation;
#[cfg(target_os = "linux")]
use tierstore_evict::ReserveError;
#[cfg(target_os = "linux")]
use tierstore_fetch_api::ids::HolderId;
#[cfg(target_os = "linux")]
use tierstore_limits::{Charge, Manager, Owner, Refusal, Resource};

use super::{ServeError, ServedTrees};

/// The descriptors the mount client of this process keeps for each pack of a tree it opened: the
/// read-only descriptor of the pack's data file and its state memfd, which `open-pack` passes and
/// the mount holds for its life.
#[cfg(target_os = "linux")]
pub(super) const CLIENT_FDS_PER_PACK: u64 = 2;

/// How long a mount waits for its turn, on the trees' timer: for another mount of its tree to open
/// it, then for room in the budgets. Half the time an agent gives a mount before it calls the
/// mount not ready, so that it hears the refusal and its numbers first.
pub(super) const ADMIT_WAIT_MS: u64 = 60_000;

/// The charge of a mount whose bytes' charge is `bytes` ([`Admission::charge`]) and whose packs
/// are `sizes` bytes each: `bytes`, and for each pack what an open of a new entry of it reserves
/// ([`open_charge`]) and [`CLIENT_FDS_PER_PACK`] descriptors.
///
/// [`Admission::charge`]: tierstore_evict::Admission::charge
#[cfg(target_os = "linux")]
pub(super) fn charge_of(bytes: Charge, sizes: &[u64]) -> Charge {
    sizes.iter().fold(bytes, |charge, &size| {
        charge
            .saturating_add(&open_charge(size))
            .and(Resource::Descriptors, CLIENT_FDS_PER_PACK)
    })
}

/// What a session holds for its tree: its bytes, reserved from the evictor's admission, and the
/// descriptors of its mount client's view of its packs (none for a tree read in this process).
/// Dropped with the session, which releases both.
pub(in crate::server) struct Held {
    _bytes: Reservation,
    _client: Option<tierstore_limits::Reservation>,
}

impl Held {
    /// The bytes `bytes` alone.
    #[cfg(any(target_os = "macos", test))]
    pub(super) fn bytes(bytes: Reservation) -> Self {
        Self {
            _bytes: bytes,
            _client: None,
        }
    }
}

/// The pool of a mount's holder on the manager while its tree is opened: dropped, it gives what
/// the pool still holds back to the budgets (`Manager::refund_pool`).
#[cfg(target_os = "linux")]
pub(super) struct Pooled {
    manager: Manager,
    owner: Owner,
}

#[cfg(target_os = "linux")]
impl Drop for Pooled {
    fn drop(&mut self) {
        self.manager.refund_pool(self.owner);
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

    /// Admits a mount of a tree whose packs are `sizes` bytes, for the mount client of `holder`,
    /// waiting until `deadline` at most (module docs): what the session keeps, and the pool the
    /// mount's opens draw on until it is dropped.
    ///
    /// # Errors
    /// [`ServeError::Refused`] when the admission refuses the tree's bytes (`oversize` at once;
    /// `enospc` once admitted, the room asked), or the manager refuses them (`budget`);
    /// [`ServeError::Admit`] when the manager refuses the mount for want of another resource:
    /// `full` at once when it cannot fit with nothing else held, its queue full, or `deadline`
    /// reached first; [`ServeError::Open`] when the device check gave no answer.
    #[cfg(target_os = "linux")]
    pub(super) async fn admit_mount(
        &self,
        sizes: &[u64],
        holder: HolderId,
        deadline: u64,
    ) -> Result<(Held, Pooled), ServeError> {
        let manager = self.store.limits().clone();
        let bytes = self.admission.charge(sizes.iter().sum());
        let charge = charge_of(bytes.map_err(ServeError::Refused)?, sizes);
        // A mount that cannot fit with nothing else held is told so now, not at its deadline.
        manager
            .refuse_beyond_limit(&charge)
            .map_err(|refusal| self.refused(refusal))?;
        let mut admitted = manager
            .admit(&charge, self.give_up(deadline))
            .await
            .map_err(|refusal| self.refused(refusal))?;
        let client = Charge::of(
            Resource::Descriptors,
            CLIENT_FDS_PER_PACK * sizes.len() as u64,
        );
        let client = admitted.split(&client);
        let bytes = admitted.take(Resource::CacheReserved);
        let admission = self.admission.clone();
        // The device check may ask the room beside it, which removes files and waits for its pass.
        let bytes = crate::blocking::wait(move || admission.adopt(bytes))
            .await
            .map_err(|error| ServeError::Open(error.to_string()))?
            .map_err(ServeError::Refused)?;
        let owner = Owner(holder.0);
        manager.pool(owner, admitted);
        let held = Held {
            _bytes: bytes,
            _client: client,
        };
        Ok((held, Pooled { manager, owner }))
    }

    /// The error of a mount the manager refused for `refusal`, counted by the admission: a
    /// refusal of the tree's bytes is the admission's (`budget`), as a reservation of them alone
    /// is refused; any other is the manager's own.
    #[cfg(target_os = "linux")]
    fn refused(&self, refusal: Refusal) -> ServeError {
        self.admission.count_refusal(&refusal);
        if refusal.resource == Resource::CacheReserved {
            ServeError::Refused(ReserveError::Budget(refusal))
        } else {
            ServeError::Admit(refusal)
        }
    }

    /// `bytes` reserved from the admission, on a thread of the wait lane: a reservation the device
    /// is short of asks the room beside it, a pass of the local cache's eviction that removes files
    /// and waits for the pass that runs, which is no work for a runtime worker. A thread that
    /// gives no answer is an error of the open.
    #[cfg(any(target_os = "macos", test))]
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
