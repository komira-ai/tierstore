//! The tree lists the preparations hold in memory, as the resource `tree_lists` of the process's
//! resource manager (`tierstore-limits`), its budget an eighth of the memory budget read at start
//! (`server/limits.rs`), or `trees.tree_lists_bytes` when the file sets it ([`adopt`]).
//!
//! A preparation holds its tree's list whole (the L2 sidecar, or the list for want of one, at most
//! [`MAX_TREE_LIST_BYTES`]) while it reads it, and the list and its walk while it makes the tree.
//! So before it reads any of it, it learns the list's size from the store's answer (the size the
//! answer's headers give, or the entry of the cache), and is admitted whole by that size:
//!
//! - at once, if it fits beside what the waiting preparations claim ([`now`]); it then reads the
//!   answer it holds;
//! - else it lets go of that answer (its connection to the store, with the body unread) and waits
//!   in the manager's bounded queue of the resource, first in, first out, holding nothing of its
//!   list ([`wait`]); once admitted it asks the store again, and reads that answer;
//! - or it is refused, when the queue is at its bound, with the numbers of the account
//!   ([`refused`]): `UNAVAILABLE`, and the next `Mount` begins it again.
//!
//! An admitted preparation is in use: nothing lets go of it. It gives the room back once its tree
//! is made (or refused, or the source released), before it writes the tree's root and opens the
//! tree's session, which wait for the store and the read path and hold none of the list.
//!
//! [`MAX_TREE_LIST_BYTES`]: crate::MAX_TREE_LIST_BYTES

use tierstore_limits::{Charge, Refusal, Reservation, Resource};

use crate::server::local_cache::Preparing;
use crate::server::local_cache::trees::TreeStore;

/// A preparation's admission: its list's bytes of the account, and its count among the
/// preparations that read their list or make their tree (`tierstore_provider_preparing`), both
/// given back when it is dropped.
pub(super) struct Admitted {
    _bytes: Reservation,
    _preparing: Preparing,
}

impl Admitted {
    /// The admission of `bytes`, counted by `preparing`.
    pub(super) fn new(bytes: Reservation, preparing: Preparing) -> Self {
        Self {
            _bytes: bytes,
            _preparing: preparing,
        }
    }
}

/// The charge of a list of `bytes`.
fn charge(bytes: u64) -> Charge {
    Charge::of(Resource::TreeLists, bytes)
}

/// The source of the budget of the tree lists when `trees.tree_lists_bytes` sets it.
pub(super) const CONFIGURED: &str = "trees.tree_lists_bytes";

/// Shows the account of the tree lists of `store`'s resource manager on `/metricz`, its budget
/// `trees.tree_lists_bytes` when the file sets it (logged once here, as the budgets read at start
/// are), the budget read at start if not.
pub(super) fn adopt(store: &TreeStore) {
    let limits = store.limits();
    limits.adopt(Resource::TreeLists);
    if let Some(budget) = store.config().tree_lists_bytes {
        limits.set_bound(Resource::TreeLists, budget, 1000, CONFIGURED);
        tracing::info!(
            resource = Resource::TreeLists.label(),
            budget,
            unit = Resource::TreeLists.unit(),
            source = CONFIGURED,
            "tierstore: the budget of a resource"
        );
    }
}

/// The admission of a list of `bytes` if it fits now beside what the waiting preparations claim;
/// none, and nothing counted, if not.
pub(super) fn now(store: &TreeStore, bytes: u64) -> Option<Reservation> {
    store.limits().try_admit(&charge(bytes))
}

/// The admission of a list of `bytes`, once the queue of the tree lists comes to it and the room
/// is there; the refusal with the account's numbers if the queue is at its bound. A wait dropped
/// leaves the queue.
pub(super) async fn wait(store: &TreeStore, bytes: u64) -> Result<Reservation, Refusal> {
    store
        .limits()
        .admit(&charge(bytes), std::future::pending())
        .await
}

/// What a preparation that `refusal` left out reports.
pub(super) fn refused(refusal: &Refusal) -> String {
    format!("the tree list was not admitted: {refusal}")
}
