//! The account of the placements in the process's resource manager (`tierstore-limits`): one
//! slot per placement the store holds in memory, its budget `trees.max_placements`.
//!
//! A placement is in use for as long as the store holds it: its lease has not ended, or an
//! attachment or a read holds it ([`Placement::retained`](super::state::Placement::retained)). Its
//! slot is a fixed lease that lives in the placement, so the slot is released when the placement
//! is taken out of the store (a purge, or a re-read of the directory that replaces the state) and
//! only then: a released placement that a read still holds stays charged until the read ends.
//! What a placement holds once its lease has ended and nothing holds it is purged before every
//! create is counted (`create.rs`), at the end of every release, detach and read, and at each
//! step of the loop (`life.rs`), so the bound never refuses a create for a placement that could
//! be let go: a refusal names the budget, what is held and what was needed
//! ([`CreateError::TooMany`]).
//!
//! A start, and a take of the write role, read the placements of `placements/` whatever the
//! budget: a node must start with what its directory holds. Each is charged as it is read, and a
//! warning says so when that holds more than the budget; the creates are refused until purges
//! bring it back under. The placements are the directory's, read by whichever process holds the
//! cache's lock; during a hand-over each process counts the placements it holds in memory, so
//! the two may count the same placements.

use tierstore_limits::{Charge, Lease, Reservation, Resource, Why};

use super::create::CreateError;
use super::state::Shared;

/// The charge of one placement: one slot of [`Resource::Placements`].
fn one() -> Charge {
    Charge::of(Resource::Placements, 1)
}

impl Shared {
    /// The slot of a placement a create makes, or [`CreateError::TooMany`] with the numbers of
    /// the account when every slot is held by a placement in use.
    pub(super) fn charge_placement(&self) -> Result<Lease, CreateError> {
        self.limits
            .try_reserve(&one())
            .map(Reservation::into_fixed)
            .map_err(|over| CreateError::TooMany(over.refusal(Why::Full)))
    }

    /// The slot of a placement read from the directory, charged whatever the budget.
    pub(super) fn adopt_placement(&self) -> Lease {
        self.limits.fixed(one())
    }

    /// Says on the log when the placements read hold more than the budget.
    pub(super) fn warn_if_over(&self) {
        let row = self.limits.row(Resource::Placements);
        if row.held > row.budget {
            tracing::warn!(
                "tierstore: trees: the directory holds {} placements, more than \
                 trees.max_placements ({}): each is kept, and creates are refused until enough \
                 of them end",
                row.held,
                row.budget
            );
        }
    }
}
