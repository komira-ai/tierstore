//! The limits of a tierstore process: every bounded resource is an account of one resource
//! manager.
//!
//! - A [`Resource`] has one account: its budget (the real limit read at start, times this
//!   process's share during a hand-over, less what is carved out for users bounded by a constant),
//!   what is held of it, what of that is in use, the highest in use seen, and its waits and
//!   refusals.
//! - Every item or request is charged for everything it holds, as one [`Charge`] of a few
//!   resources: [`Manager::try_reserve`] charges all of it or none of it, takes no lock, and a
//!   charge that does not fit is told [`Over`], which a caller turns into a [`Refusal`] that
//!   names the resource, its budget, what is held and what was needed.
//! - A [`Reservation`] holds a request's charge before its items exist; a fixed [`Lease`] holds
//!   the charge of an item that is never let go. Dropping either releases it with atomics alone.
//! - The accounts are exported per resource by [`Manager::render`].

#![forbid(unsafe_code)]

mod account;
mod charge;
mod lease;
mod manager;
mod refusal;
mod resource;
mod snapshot;

pub use charge::{Charge, MAX_PARTS};
pub use lease::Lease;
pub use manager::{Builder, Manager, Reservation, Source};
pub use refusal::{Over, Refusal, Why};
pub use resource::{Overlap, Resource};
pub use snapshot::{
    BUDGET, CARVED, HELD, IN_USE, IN_USE_PEAK, REFUSALS, Row, Snapshot, UNUSED, WAITS,
};

/// The bytes of memory the manager's own bookkeeping takes per item an adopter keeps on its list
/// (a slot and a node of the order of recency). Nothing in this crate charges it yet: the list
/// adds it to the [`Resource::Memory`] part of each item's charge, so that the manager's own
/// overhead is counted too.
pub const MANAGER_ITEM_BYTES: u64 = 64;

#[cfg(test)]
mod tests;
