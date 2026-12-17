//! The limits of a tierstore process: every bounded resource is an account of one resource
//! manager.
//!
//! - A [`Resource`] has one account: its budget (the real limit read at start, times this
//!   process's share during a hand-over, at most a limit that is the process's own, less what is
//!   carved out for users bounded by a constant), what is held of it, what of that is in use, the
//!   highest in use seen, and its waits and refusals.
//! - While the two processes of a hand-over run at once, [`Manager::begin_overlap`] splits the
//!   budgets of what the machine has once (its memory, its table of open files) between them and
//!   lets go of the unused items down to the split, and [`Manager::end_overlap`] makes them whole
//!   again; each resource's [`Overlap`] says how it is shared.
//! - Every item or request is charged for everything it holds, as one [`Charge`] of a few
//!   resources: [`Manager::try_reserve`] charges all of it or none of it, takes no lock while no
//!   request waits, and a charge that does not fit is told [`Over`], which a caller turns into a [`Refusal`] that
//!   names the resource, its budget, what is held and what was needed.
//! - A [`Reservation`] holds a request's charge before its items exist, and becomes the lease of
//!   an item on the list without its charge leaving the accounts ([`Reservation::into_lease`]); a
//!   fixed [`Lease`] holds the charge of an item that is never let go. Dropping either releases it
//!   with atomics alone.
//! - Items that can be let go are on one list, ordered by when each was last used: a [`Kind`]
//!   registers each of its items with [`Manager::register`], and a [`Lease::touch`] marks a use.
//!   [`Manager::sweep`] lets go of the least recently used items that are not in use and free a
//!   resource above [`HIGH_PERMILLE`] of its budget, down to [`LOW_PERMILLE`]; it never lets go of
//!   an item in use, moves an item only to the stamp of a later touch (an item it finds in use
//!   keeps its place), examines at most [`SCAN_CAP`]
//!   items a pass (a pass that stops there leaves the resource to the next call, which goes on
//!   down to the low mark), and backs off from a resource whose pass freed nothing.
//! - A resource held as a whole rather than as items (the files of a cache) is let go of in bulk:
//!   a [`Shedder`] registered for it with [`Manager::shed_with`] is asked, in place of the items on
//!   the list, to bring it from above [`HIGH_PERMILLE`] down to [`LOW_PERMILLE`] (at most
//!   [`SHED_ROUNDS`] asks a sweep), and for the room a request lacks ([`Manager::make_room`]), in its
//!   own order of recency.
//! - A request that may block is admitted whole: [`Manager::make_room`] lets go of the least
//!   recently used unused items that hold what it lacks, just enough and [`INLINE_BATCH`] items
//!   more; [`Manager::reserve`] makes room and charges the whole request, or refuses it with the
//!   numbers when only items in use hold what it lacks; [`Manager::admit`] instead waits, holding
//!   nothing, in a bounded first-in, first-out queue per resource, and is granted its whole charge
//!   by hand-off, so that small requests cannot starve a large one; [`Manager::try_admit`]
//!   admits a request only if it fits at once beside what the waiting requests claim, and
//!   otherwise leaves it to wait with [`Manager::admit`]. A head that needs more than
//!   is free blocks the requests behind it: that is chosen on purpose, as the price of no
//!   starvation; the queue's limit and each request's own deadline bound the wait.
//! - What a request was admitted for can be kept in a pool ([`Manager::pool`]) that its owner
//!   draws on, never refused, as it makes its items ([`Manager::draw`]).
//! - The accounts are exported per resource by [`Manager::render`]. A holder whose own counts
//!   already say what it holds (a semaphore, a count of open connections) is read at each export
//!   instead ([`Manager::watch`]), so that its hot path makes no call to the manager; a peak it
//!   records itself between two exports is read likewise ([`Manager::watch_peak`]).
//!
//! # Lock order
//!
//! The manager has one mutex (its `Inner`: the list, the kinds, the budget sources, carve-outs,
//! gauges, queues and pools; each waiting request has a small lock of its own, taken after it and
//! under which nothing else is taken; the table of shedders has one too, taken alone, held only
//! to read or set an entry, and never while a shedder runs). It is always the last lock taken: a caller's locks, then a
//! kind's locks, then the manager's. No callback runs with it held: [`Kind`]'s methods, a
//! [`Shedder`], the gauges of [`Manager::watch`] and the [`Pressure`] callback are called after it is
//! dropped, so each may
//! take its own locks and call the manager back. A charge ([`Manager::try_reserve`],
//! [`Manager::fixed`]), a release, a [`Lease`]'s changes and its drop take no lock while no
//! request waits in a queue, and take the manager's lock briefly only to grant a waiting request
//! the room a release lets it fit; a [`Lease::touch`], [`Manager::note_wait`] and
//! [`Manager::note_refusal`] (the waits and refusals of a holder that bounds its users itself and
//! reports what it saw, a semaphore or a listening socket) take none at all; so they may run under
//! any caller's lock.
//! [`Manager::register`], [`Manager::register_kind`], [`Manager::note_unused`], the pools, the
//! budget changes and [`Manager::end_overlap`] take the manager's lock briefly;
//! [`Manager::shed_with`] takes only the table of shedders. [`Manager::sweep`],
//! [`Manager::begin_overlap`], [`Manager::make_room`] and [`Manager::reserve`] run with no lock of
//! a caller or a kind held,
//! and not on an async runtime's thread; [`Manager::admit`] runs its room-making on the
//! [`Blocking`] runner it was built with.

#![forbid(unsafe_code)]

mod account;
mod charge;
mod holds;
mod job;
mod kind;
mod lease;
mod lru;
mod manager;
mod overlap;
mod pool;
mod queue;
mod refusal;
mod resource;
mod room;
mod shed;
mod snapshot;
mod sweep;

pub use charge::{Charge, MAX_PARTS};
pub use job::Job;
pub use kind::{ItemId, ItemRef, Kind, KindId, LetGo};
pub use lease::Lease;
pub use manager::{Builder, Manager, Peak, Pressure, Reservation, Source};
pub use pool::Owner;
pub use queue::{Blocking, BoxFuture};
pub use refusal::{Over, Refusal, Why};
pub use resource::{Overlap, Resource};
pub use room::{INLINE_BATCH, RoomResult};
pub use shed::{SHED_ROUNDS, Shedder};
pub use snapshot::{
    BUDGET, CARVED, HELD, IN_USE, IN_USE_PEAK, REFUSALS, Row, SWEEP_STUCK, Snapshot, UNUSED, WAITS,
};
pub use sweep::{HIGH_PERMILLE, LOW_PERMILLE, SCAN_CAP, SweepReport};

/// An estimate of the bytes of memory the manager's own bookkeeping takes per item on its list (a
/// slot and a node of the order of recency). [`Manager::register`] charges it to [`Resource::Memory`] beside
/// the item's own charge, so that the manager's own overhead is counted too, and a sweep of memory
/// counts it as freed by letting the item go.
pub const MANAGER_ITEM_BYTES: u64 = 64;

#[cfg(test)]
mod tests;
