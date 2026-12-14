//! The admission of a tree's mount as a whole (`served.rs`): a mount takes all it needs or
//! nothing, waits its turn, and is told the numbers when it cannot be admitted. The FUSE front's
//! mount (Linux) and the open of a tree read in this process (the NFS front of macOS,
//! `in_process.rs`) are admitted the same way; the latter has no mount client, so no descriptors
//! of a client's view, and holds no groups (below).
//!
//! [`Tree::open`](tierstore_tree::Tree::open) opens every pack of a tree at once, so two mounts at
//! the budget of descriptors used to refuse each other part way through their opens. A mount is
//! one request of the process's resource manager, charged for all its tree holds (`charge_of`):
//! the bytes of the groups of cells it will read that no holder holds yet (`cache_disk`, section
//! 5a.4 of `docs/design/resource-budgets.md`: an account of holds, whose limit is the low mark of
//! the cache's budget less what cannot be let go of), and for each pack the descriptors and the
//! memory an open of its entry reserves (an upper bound: a pack open already costs nothing more)
//! and the descriptors of the mount client's view of it, kept for the mount's life
//! (`CLIENT_FDS_PER_PACK`). The mounts of one job's trees are one request (`jobs.rs`). It is
//! admitted at once if that fits; else after unused entries are let go of to make room; else it
//! waits, holding nothing, in the manager's bounded queue, until a release (a holder's end), an
//! entry turned unused or a budget change lets it in, or until [`ADMIT_WAIT_MS`] have passed on the
//! trees' timer: then it is refused with the manager's refusal, which names the resource, its
//! budget, what is held and what the mount needed: the admission's refusal (`budget`) for want of
//! the bytes of its holds, `ServeError::Admit` for want of any other resource. A mount that asks
//! more than a budget's admission limit with nothing else held is refused so at once (`full`), not
//! at its deadline: it waits for no release. The wait runs in the async open of the tree, its
//! room-making on the blocking pool (`blocking::WorkLane`), under no lock but the tree's own
//! opening mutex, so the mounts of other trees go on; a second mount of the same tree waits on
//! that mutex, as long at most, then finds the session made.
//!
//! Once admitted, the tree's groups are held in the store for the session's holder
//! ([`InProcStore::hold_tree`]), paid by the bytes the manager admitted, so no let-go of the cache
//! takes them until the session ends ([`Held`]); the client view's descriptors stay with the
//! session too; and the entries' charge is kept in a pool of the manager owned by the session's
//! holder (`Pooled`), which the mount server's opens of the tree draw on (`EntryStore::open_as`):
//! a draw is never refused, and the open of a pack already open gives its part back at once. When
//! the tree is opened, what the pool still holds goes back to the budgets. A tree read in this
//! process is admitted whole the same way (`ServedTrees::admit_tree`), but charged its bytes as
//! `cache_reserved`, from the evictor's admission, which checks them against the cache device once
//! admitted ([`tierstore_evict::Admission::adopt`]) and asks the room of the object cache beside it
//! before it refuses with `enospc`.

#[cfg(target_os = "linux")]
use std::collections::{BTreeMap, BTreeSet};
use std::future::{Future, poll_fn};
use std::pin::pin;
#[cfg(target_os = "linux")]
use std::sync::Arc;
use std::task::Poll;

use futures::future::BoxFuture;
use tierstore_entry::inproc::open_charge;
#[cfg(target_os = "linux")]
use tierstore_entry::inproc::{InProcStore, PackHold};
use tierstore_evict::{Reservation, ReserveError};
#[cfg(target_os = "linux")]
use tierstore_fetch_api::entry::{EntryError, EntrySpec, EntryStore};
use tierstore_fetch_api::ids::HolderId;
#[cfg(target_os = "linux")]
use tierstore_fetch_api::list::ListL2;
#[cfg(target_os = "linux")]
use tierstore_fetch_api::page::{CELL_SHIFT, GROUP_CELLS, StatePageLayout};
use tierstore_limits::{Charge, Manager, Owner, Refusal, Resource};
#[cfg(target_os = "linux")]
use tierstore_list::TreeListL2;

#[cfg(target_os = "linux")]
use super::holders::Holders;
#[cfg(target_os = "linux")]
use super::jobs::{Member, NotAdmitted};
use super::{ServeError, ServedTrees};
#[cfg(target_os = "linux")]
use crate::TreeDigest;

/// The descriptors the mount client of this process keeps for each pack of a tree it opened: the
/// read-only descriptor of the pack's data file and its state memfd, which `open-pack` passes and
/// the mount holds for its life.
#[cfg(target_os = "linux")]
pub(super) const CLIENT_FDS_PER_PACK: u64 = 2;

/// How long a mount waits for its turn, on the trees' timer: for another mount of its tree to open
/// it, then for room in the budgets. Half the time an agent gives a mount before it calls the
/// mount not ready, so that it hears the refusal and its numbers first.
pub(super) const ADMIT_WAIT_MS: u64 = 60_000;

/// The charge of a mount whose bytes' charge is `bytes` (of its holds on the FUSE front,
/// [`Admission::charge`] for a tree read in this process) and whose packs are `sizes` bytes each:
/// `bytes`, and for each pack what an open of a new entry of it reserves ([`open_charge`]) and
/// `client` descriptors of its mount client's view ([`CLIENT_FDS_PER_PACK`] for the FUSE front's
/// mount, none for a tree read in this process).
///
/// [`Admission::charge`]: tierstore_evict::Admission::charge
pub(super) fn charge_of(bytes: Charge, sizes: &[u64], client: u64) -> Charge {
    sizes.iter().fold(bytes, |charge, &size| {
        charge
            .saturating_add(&open_charge(size))
            .and(Resource::Descriptors, client)
    })
}

/// What a session holds for its tree: on the FUSE front the descriptors of its mount client's
/// view of its packs, and its holds with its place in its job; for a tree read in this process,
/// its bytes adopted by the evictor's admission. Dropped with the session, which releases them
/// all (the holds when its holder ends in the store).
pub(in crate::server) struct Held {
    _bytes: Option<Reservation>,
    _client: Option<tierstore_limits::Reservation>,
    #[cfg(target_os = "linux")]
    _holds: Option<(Holding, Member)>,
}

/// The holds of a session's holder in the store, registered among the holders an operator lists
/// (`holders.rs`): dropped, the holder ends there ([`EntryStore::drop_holder`]), which releases
/// each group it was the last holder of, and then leaves the registry.
#[cfg(target_os = "linux")]
pub(in crate::server) struct Holding {
    store: Arc<InProcStore>,
    holders: Arc<Holders>,
    holder: HolderId,
}

#[cfg(target_os = "linux")]
impl Drop for Holding {
    fn drop(&mut self) {
        self.store.drop_holder(self.holder);
        self.holders.remove(self.holder);
    }
}

/// What a mount is told when the mount that asked for its job ended before the job was answered:
/// its next `Mount` asks again.
#[cfg(target_os = "linux")]
const DROPPED: &str = "the mount that asked for the tree's job ended before the job was answered";

/// The holds of the tree of `list`: for each of its packs, the groups its ranges read (every group
/// of a pack with no range; a list need not say), each pack at the size its record gives.
#[cfg(target_os = "linux")]
pub(super) fn holds_of(list: &Arc<TreeListL2<Vec<u8>>>) -> Vec<PackHold> {
    let group = u64::from(GROUP_CELLS) << CELL_SHIFT;
    let mut read: BTreeMap<u32, BTreeSet<u32>> = BTreeMap::new();
    for range in list.ranges() {
        // A range lies within its pack (the list's open checked it), so its groups are u32s.
        let first = u32::try_from(range.offset / group).unwrap_or(u32::MAX);
        let end = range.offset.saturating_add(range.len).div_ceil(group);
        let end = u32::try_from(end).unwrap_or(u32::MAX);
        read.entry(range.pack).or_default().extend(first..end);
    }
    (0..list.pack_count())
        .filter_map(|pack| {
            let spec = super::spec_of(list, pack)?;
            let groups = StatePageLayout::for_pack(spec.size).map_or(0, |l| l.group_count());
            let held = read
                .remove(&pack)
                .map_or_else(|| (0..groups).collect(), |read| read.into_iter().collect());
            let entry = EntrySpec {
                pack: spec.id,
                size: spec.size,
            };
            Some((entry, held))
        })
        .collect()
}

/// The pool of a mount's holder on the manager while its tree is opened (or of an object
/// session's holder while it opens an object's entry, `objects.rs`): dropped, it gives what the
/// pool still holds back to the budgets (`Manager::refund_pool`).
pub(super) struct Pooled {
    manager: Manager,
    owner: Owner,
}

impl Pooled {
    /// `admitted` put in the pool of `holder` on `manager`, which the store's opens on behalf of
    /// `holder` draw on (`EntryStore::open_as`) until this is dropped.
    pub(super) fn of(
        manager: Manager,
        holder: HolderId,
        admitted: tierstore_limits::Reservation,
    ) -> Self {
        let owner = Owner(holder.0);
        manager.pool(owner, admitted);
        Self { manager, owner }
    }
}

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

    /// Admits the open of a tree read in this process whose packs are `sizes` bytes, for `holder`
    /// with `client` descriptors of a mount client's view of each pack (none: it has no client),
    /// waiting until `deadline` at most (module docs): what the session keeps, and the pool the
    /// mount's opens draw on until it is dropped.
    ///
    /// # Errors
    /// [`ServeError::Refused`] when the admission refuses the tree's bytes (`oversize` at once;
    /// `enospc` once admitted, the room asked), or the manager refuses them (`budget`);
    /// [`ServeError::Admit`] when the manager refuses the mount for want of another resource:
    /// `full` at once when it cannot fit with nothing else held, its queue full, or `deadline`
    /// reached first; [`ServeError::Open`] when the device check gave no answer.
    #[cfg(any(target_os = "macos", test))]
    pub(super) async fn admit_tree(
        &self,
        sizes: &[u64],
        (holder, client): (HolderId, u64),
        deadline: u64,
    ) -> Result<(Held, Pooled), ServeError> {
        let manager = self.store.limits().clone();
        let bytes = self.admission.charge(sizes.iter().sum());
        let charge = charge_of(bytes.map_err(ServeError::Refused)?, sizes, client);
        // A mount that cannot fit with nothing else held is told so now, not at its deadline.
        manager
            .refuse_beyond_limit(&charge)
            .map_err(|refusal| self.refused(refusal))?;
        let mut admitted = manager
            .admit(&charge, self.give_up(deadline))
            .await
            .map_err(|refusal| self.refused(refusal))?;
        let client = Charge::of(Resource::Descriptors, client * sizes.len() as u64);
        let client = admitted.split(&client);
        let bytes = admitted.take(Resource::CacheReserved);
        let admission = self.admission.clone();
        // The device check may ask the room beside it, which removes files and waits for its pass.
        let bytes = crate::blocking::wait(move || admission.adopt(bytes))
            .await
            .map_err(|error| ServeError::Open(error.to_string()))?
            .map_err(ServeError::Refused)?;
        let held = Held {
            _bytes: Some(bytes),
            _client: client,
            #[cfg(target_os = "linux")]
            _holds: None,
        };
        Ok((held, Pooled::of(manager, holder, admitted)))
    }

    /// Admits a mount of the tree `digest`, whose holds are `holds`, for the mount client of
    /// `holder`, as part of its job `job` (`jobs.rs`), waiting until `deadline` at most (module docs): what the
    /// session keeps (the tree's holds among them), and the pool the mount's opens draw on until it
    /// is dropped.
    ///
    /// # Errors
    /// [`ServeError::Refused`] when the manager refuses the bytes of the tree's holds
    /// (`cache_disk`, as the admission's `budget`); [`ServeError::Admit`] when it refuses the mount
    /// for want of another resource: `full` at once when it cannot fit with nothing else held, its
    /// queue full, or `deadline` reached first; [`ServeError::Open`] when the mount that asked for
    /// the tree's job ended first, or the store refused the holds.
    #[cfg(target_os = "linux")]
    pub(super) async fn admit_mount(
        &self,
        holds: Vec<PackHold>,
        (holder, digest): (HolderId, &TreeDigest),
        (deadline, job): (u64, Option<&str>),
    ) -> Result<(Held, Pooled), ServeError> {
        let manager = self.store.limits().clone();
        let sizes: Vec<u64> = holds.iter().map(|(spec, _)| spec.size).collect();
        let bytes = Charge::of(Resource::CacheDisk, self.store.unheld_bytes(&holds));
        let charge = charge_of(bytes, &sizes, CLIENT_FDS_PER_PACK);
        // A mount that cannot fit with nothing else held is told so now, not at its deadline.
        manager
            .refuse_beyond_limit(&charge)
            .map_err(|refusal| self.refused(refusal))?;
        let (mut admitted, member) = self
            .jobs
            .admit(job, &manager, charge, self.give_up(deadline))
            .await
            .map_err(|why| match why {
                NotAdmitted::Refused(refusal) => self.refused(refusal),
                NotAdmitted::Dropped => ServeError::Open(DROPPED.to_owned()),
            })?;
        let client = Charge::of(
            Resource::Descriptors,
            CLIENT_FDS_PER_PACK * sizes.len() as u64,
        );
        let client = admitted.split(&client);
        let paid = admitted.take(Resource::CacheDisk);
        // Registered before its holds are taken, so the list never shows a hold of the session
        // as another holder's; a refused hold leaves the registry as the holding drops.
        self.holders.add(holder, *digest, self.clock.now_ms());
        let holding = Holding {
            store: self.store.clone(),
            holders: self.holders.clone(),
            holder,
        };
        // What the estimate over-charged (a group another holder held meanwhile) goes back now;
        // what it lacked (a group another holder let go of meanwhile) is charged within the limit.
        let _left = self
            .store
            .hold_tree(holder, &holds, paid)
            .map_err(|error| match error {
                EntryError::Budget { refusal, .. } => self.refused(*refusal),
                other => ServeError::Open(other.to_string()),
            })?;
        let held = Held {
            _bytes: None,
            _client: client,
            _holds: Some((holding, member)),
        };
        #[cfg(test)]
        self.jobs.admitted().await;
        Ok((held, Pooled::of(manager, holder, admitted)))
    }

    /// The error of a mount the manager refused for `refusal`, counted by the admission: a
    /// refusal of the tree's bytes (of its holds, `cache_disk`, on the FUSE front; `cache_reserved`
    /// for a tree read in this process) is the admission's (`budget`), as a reservation of them
    /// alone was refused before; any other is the manager's own.
    fn refused(&self, refusal: Refusal) -> ServeError {
        self.admission.count_refusal(&refusal);
        if matches!(
            refusal.resource,
            Resource::CacheDisk | Resource::CacheReserved
        ) {
            ServeError::Refused(ReserveError::Budget(refusal))
        } else {
            ServeError::Admit(refusal)
        }
    }

    /// The bytes the sessions keep for their trees now: what they reserve from the admission (a
    /// tree read in this process) and what their holds charge in the store (the FUSE front).
    #[cfg(test)]
    pub(in crate::server) fn reserved(&self) -> u64 {
        self.admission.held_bytes() + self.store.held_bytes()
    }

    /// The admission the sessions reserve their bytes from.
    #[cfg(test)]
    pub(in crate::server) fn admission(&self) -> tierstore_evict::Admission {
        self.admission.clone()
    }
}
