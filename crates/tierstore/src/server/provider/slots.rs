//! The account of the sources in the process's resource manager (`tierstore-limits`): one slot
//! per source the provider holds in its table, from its `Prepare` to its `Release` or a `Sweep`,
//! its budget `trees.max_sources`.
//!
//! A source is in use for as long as the table holds it, and none is ever let go to make room:
//! its slot is a fixed lease that lives in the table's entry, released when the entry is taken
//! out. A `Prepare` of a source the table holds with the same ref takes no second slot. A
//! `Prepare` of a new source when every slot is held is refused `UNAVAILABLE` with the numbers of
//! the account. The table is empty at a start: a source prepared before a restart is found
//! through the tree store by its path (module `names`), not made again in the table, so a start
//! charges nothing here. The cache's gauge of the bound, `tierstore_provider_sources_limit`, is
//! the account's budget, so the two are one number.

use tierstore_limits::{Charge, Lease, Refusal, Reservation, Resource, Why};

use crate::server::local_cache::ProviderLimits;
use crate::server::local_cache::trees::TreeStore;

/// The charge of one source: one slot of [`Resource::Sources`].
fn one() -> Charge {
    Charge::of(Resource::Sources, 1)
}

/// Makes `trees.max_sources` of `store`'s settings the budget of the sources in the store's
/// resource manager, and gives the bounds the cache's counts show: that budget, and
/// `trees.prepare_concurrency`.
pub(super) fn budget(store: &TreeStore) -> ProviderLimits {
    let limits = store.limits();
    limits.set_budget(Resource::Sources, store.config().max_sources as u64);
    limits.adopt(Resource::Sources);
    ProviderLimits {
        sources: limits.row(Resource::Sources).budget,
        preparing: store.config().prepare_concurrency as u64,
    }
}

/// The slot of a new source, or the refusal with the numbers of the account when every slot is
/// held.
pub(super) fn charge(store: &TreeStore) -> Result<Lease, Refusal> {
    store
        .limits()
        .try_reserve(&one())
        .map(Reservation::into_fixed)
        .map_err(|over| over.refusal(Why::Full))
}

/// What a `Prepare` of a new source is told when `refusal` left it out.
pub(super) fn refused(refusal: &Refusal) -> String {
    format!("too many sources: {refusal} (trees.max_sources): release one, or retry")
}

/// The slot of a source a test holds, charged whatever the budget.
#[cfg(test)]
pub(super) fn held(store: &TreeStore) -> Lease {
    store.limits().fixed(one())
}
