//! The charge of one live item, released when the item goes.

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::MANAGER_ITEM_BYTES;
use crate::account::How;
use crate::charge::Charge;
use crate::kind::ItemId;
use crate::lru::Cell;
use crate::manager::Shared;
use crate::resource::Resource;

/// The charge of one live item, held for as long as the lease lives.
///
/// A fixed lease (made by [`Manager::fixed`](crate::Manager::fixed) or
/// [`Reservation::into_fixed`](crate::Reservation::into_fixed)) is of an item that is never let
/// go: all of it is in use. A listed lease (made by [`Manager::register`](crate::Manager::register))
/// is of an item on the manager's list, which the sweep may let go while it is not in use: what it
/// holds is in use only as far as its kind's census says, or, while its owner marks it so
/// ([`Lease::set_in_use`]: something holds the item for sure), all of it, counted exactly.
///
/// A touch is one atomic operation on the item's cell and takes no lock. A change of the charge
/// takes the lease's own small lock, held for its atomic operations on the accounts and never
/// while it waits for another, so two changes of one lease are applied whole, one after the other.
/// Neither a change nor the drop takes the manager's lock unless what it releases lets a waiting
/// request fit (the manager's lock is the last one taken), so a lease may change and an item may
/// be dropped under its owner's lock. A dropped listed lease leaves its place on the list marked
/// dead; the sweep takes it out.
pub struct Lease {
    shared: Arc<Shared>,
    state: Mutex<State>,
    /// The item's id and cell, for a listed lease.
    item: Option<(ItemId, Arc<Cell>)>,
}

/// What a lease holds, and whether its owner marks it in use.
#[derive(Clone, Copy)]
struct State {
    charge: Charge,
    in_use: bool,
}

impl Lease {
    pub(crate) fn new(shared: Arc<Shared>, charge: Charge) -> Lease {
        Lease::with_item(shared, charge, None)
    }

    pub(crate) fn listed(
        shared: Arc<Shared>,
        charge: Charge,
        id: ItemId,
        cell: Arc<Cell>,
    ) -> Lease {
        Lease::with_item(shared, charge, Some((id, cell)))
    }

    fn with_item(shared: Arc<Shared>, charge: Charge, item: Option<(ItemId, Arc<Cell>)>) -> Lease {
        Lease {
            shared,
            state: Mutex::new(State {
                charge,
                in_use: false,
            }),
            item,
        }
    }

    /// The lease's state, under its own lock.
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// How what the lease holds in `state` is charged: as an item on the list (to `held` alone),
    /// for a listed lease its owner does not mark in use; else as a fixed lease's.
    fn how(&self, state: &State) -> How {
        if self.item.is_some() && !state.in_use {
            How::Listed
        } else {
            How::Fixed
        }
    }

    /// What the lease holds (for a listed lease, without the manager's own bytes for its place on
    /// the list).
    pub fn charge(&self) -> Charge {
        self.state().charge
    }

    /// The item's id on the list, or `None` for a fixed lease.
    pub fn id(&self) -> Option<ItemId> {
        self.item.as_ref().map(|(id, _)| *id)
    }

    /// Notes that the item was used at `now` (any clock that only moves forward, the same for
    /// every item of the manager): one `fetch_max` on the stamp the sweep reads, no lock, no move
    /// on the list. Does nothing for a fixed lease.
    pub fn touch(&self, now: u64) {
        if let Some((_, cell)) = &self.item {
            cell.touch(now);
        }
    }

    /// When the item was last used, as its registration and its touches since said: the stamp the
    /// sweep orders the list by (one atomic load, no lock). `None` for a fixed lease, which is on
    /// no list.
    pub fn stamp(&self) -> Option<u64> {
        self.item.as_ref().map(|(_, cell)| cell.stamp())
    }

    /// Marks the whole charge of a listed lease in use, counted exactly in `in_use` (`true`: a
    /// holder of the item holds it, so it cannot be let go), or no longer (`false`: it is in use
    /// again only as far as its kind's census says, and the sweep may let it go). A kind whose
    /// leases are marked leaves them out of its census, so that nothing is counted twice. A
    /// change of what the lease holds while it is marked is counted in use too. Unmarking notes,
    /// as [`Manager::note_unused`](crate::Manager::note_unused) does, that an item turned unused.
    /// Does nothing when the lease is already so marked, nor for a fixed lease, which is in use
    /// whole anyway. Takes the lease's own lock, and the manager's only as
    /// [`Manager::note_unused`](crate::Manager::note_unused) does.
    pub fn set_in_use(&self, in_use: bool) {
        let mut state = self.state();
        if self.item.is_none() || state.in_use == in_use {
            return;
        }
        state.in_use = in_use;
        for (resource, n) in state.charge.parts() {
            self.shared.account(resource).mark_in_use(n, in_use);
        }
        drop(state);
        if !in_use {
            self.shared.note_unused();
        }
    }

    /// Sets what the lease holds of `resource` to `n`, charging or releasing the difference
    /// whatever the budget (the item already holds it: a file that grew).
    ///
    /// # Panics
    ///
    /// When `resource` is not in the charge and it already names
    /// [`MAX_PARTS`](crate::MAX_PARTS) resources, as [`Charge::and`].
    pub fn resize(&self, resource: Resource, n: u64) {
        let mut state = self.state();
        let now = state.charge.get(resource);
        state.charge = state.charge.with(resource, n);
        let how = self.how(&state);
        if n > now {
            self.shared.charge(resource, n - now, how);
        } else {
            self.shared.release(resource, now - n, how);
        }
        self.publish(&state.charge);
    }

    /// Keeps only `keep` of the lease: each resource down to its amount in `keep` (a resource
    /// `keep` does not name, to 0), never up. The rest is released.
    pub fn shrink_to(&self, keep: &Charge) {
        let mut state = self.state();
        let kept = state.charge.min(keep);
        let how = self.how(&state);
        self.shared
            .release_all(&state.charge.saturating_sub(&kept), how);
        state.charge = kept;
        self.publish(&state.charge);
    }

    /// Publishes the charge of a listed lease to the sweep.
    fn publish(&self, charge: &Charge) {
        if let Some((_, cell)) = &self.item {
            cell.publish(charge);
        }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let state = *self.state.get_mut().unwrap_or_else(PoisonError::into_inner);
        let how = self.how(&state);
        self.shared.release_all(&state.charge, how);
        if let Some((_, cell)) = &self.item {
            self.shared
                .release(Resource::Memory, MANAGER_ITEM_BYTES, How::Listed);
            // Counted before the cell is marked, so the count is never below the dead slots the
            // list can see.
            self.shared
                .dead
                .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            cell.kill();
        }
    }
}

impl fmt::Debug for Lease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Lease")
            .field("charge", &self.charge())
            .finish()
    }
}
