//! The opens of a holder whose mount was admitted as a whole ([`EntryStore::open_as`]): the
//! mount's admission put the charge of every pack of its tree in a pool of the manager owned by
//! the holder ([`Manager::pool`], `served/reserve.rs` of `tierstore`), so that an open of a new
//! entry draws its charge from that pool and is never refused, and an open of a pack that is open
//! already gives back at once what the pool held for it: a pack two mounts share is charged once.
//!
//! [`EntryStore::open_as`]: tierstore_fetch_api::entry::EntryStore::open_as

use std::sync::atomic::{AtomicU64, Ordering};

use tierstore_fetch_api::ids::HolderId;
use tierstore_limits::{Charge, Manager, Owner, Reservation};

use super::charge::open_charge;

/// The owner of the pool of `holder`'s mount: the holder's id.
pub(super) fn owner_of(holder: HolderId) -> Owner {
    Owner(holder.0)
}

/// Gives back to the budgets what the pool of `pool`, if any, holds for an entry of a pack of
/// `size` bytes that is open already: the mount needs no charge of its own for it.
pub(super) fn give_back(manager: &Manager, pool: Option<Owner>, size: u64) {
    if let Some(owner) = pool {
        manager.refund(owner, &open_charge(size));
    }
}

/// `cost`, the charge of a new entry, drawn from the pool of `pool`, if any, when it covers the
/// whole of it: a draw that is never refused. `None` when there is no such pool, and when the pool
/// does not cover `cost`, counted in `beyond` (the mount's estimate was short): the open then
/// reserves its charge as any other open does.
pub(super) fn draw(
    manager: &Manager,
    pool: Option<Owner>,
    cost: &Charge,
    beyond: &AtomicU64,
) -> Option<Reservation> {
    let owner = pool?;
    let pooled = manager.pooled(owner)?;
    if pooled.covers(cost) {
        return manager.draw(owner, cost);
    }
    beyond.fetch_add(1, Ordering::Relaxed);
    None
}
