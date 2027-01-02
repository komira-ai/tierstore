//! Accounts of holds: a resource whose in use is what holders said they will use, held as
//! reservations, and whose admission limit bounds that in use, not what is held (section 5a.4 of
//! `docs/design/resource-budgets.md`).
//!
//! The disk of the cache is one: what is held of it is the cells and files the cache keeps, which
//! its own shedder (the evictor) lets go of from 90% of the budget down to 80%; what is in use is
//! the held groups of cells, charged by the store that keeps the holds as one reservation and
//! released as the last holder of a group ends. So the holds are admitted against the low mark,
//! less what the shedder cannot let go of and no hold covers ([`Manager::set_cannot_go`]): the
//! holds and that together stay under the low mark, and a sweep from the high mark can always
//! reach it by letting go of what nobody holds. A request refused for want of it is told
//! `cache_disk: budget N, held N (N in use), needed N`: the limit, all that is held, the holds, and
//! what the request needed.
//!
//! A held group whose cells are on disk is charged twice, as the cells of its entry and as its
//! hold: the store that keeps the holds measures what of them is present
//! ([`Manager::set_held_present`]) and the account counts it once, so what is held is what is on
//! disk plus the held groups not present yet, never below what is in use.

use crate::charge::Charge;
use crate::manager::{Manager, Reservation};
use crate::resource::Resource;
use crate::sweep::LOW_PERMILLE;

impl Manager {
    /// Makes `resource` an account of holds: from now on what is in use of it is what
    /// reservations hold of it ([`Manager::try_reserve`], [`Manager::admit`], a pool and a draw),
    /// and only that, since a fixed lease, a listed lease marked in use and a census add to what
    /// is held alone; and its admission limit is [`LOW_PERMILLE`] of its budget used, less what
    /// [`Manager::set_cannot_go`] says, and bounds what is in use, not what is held. Call it before
    /// anything is charged against `resource`. A later [`Manager::set_bound`] may set another
    /// admission limit.
    pub fn count_holds(&self, resource: Resource) {
        self.shared.account(resource).count_holds(LOW_PERMILLE);
        self.shared.kick();
    }

    /// A reservation of nothing on this manager: what a holder that gathers reservations of the
    /// manager into one ([`Reservation::absorb`]) starts from.
    pub fn empty_reservation(&self) -> Reservation {
        self.reservation(Charge::EMPTY)
    }

    /// The least budget of `resource` (as [`Manager::set_budget`] takes it) at which `n` more of
    /// it would fit its admission limit beside what that limit bounds now (on an account of holds,
    /// what reservations hold), with its share, carve-outs and what cannot go as they are now;
    /// `None` when no budget would (the process's own limit or the carve-outs leave too little).
    /// It looks at no waiting request. For a holder whose budget is what another user of the same
    /// bytes leaves it, which has that user give back what a request lacks and no more. Takes no
    /// lock.
    pub fn budget_for(&self, resource: Resource, n: u64) -> Option<u64> {
        self.shared.account(resource).budget_for(n)
    }

    /// Whether `n` more of `resource` would fit its admission limit beside what that limit bounds
    /// now (on an account of holds, what reservations hold). It charges nothing, looks at no
    /// waiting request and takes no lock: a caller's cheap look before it asks for more room.
    pub fn fits(&self, resource: Resource, n: u64) -> bool {
        self.shared.account(resource).fits(n)
    }

    /// Whether `resource` is an account of holds ([`Manager::count_holds`]).
    pub fn counts_holds(&self, resource: Resource) -> bool {
        self.shared.account(resource).is_holds()
    }

    /// Sets what of `resource` cannot be let go of and no reservation holds (for the disk of the
    /// cache: cells being fetched for no holder, files another process has open), read like a
    /// budget whenever it is measured: the admission limit of `resource` is lowered by it, so that
    /// what is held in use and it stay within the limit. A raise of the limit is granted to the
    /// waiting requests it lets fit, as [`Manager::set_budget`] grants it. A measure lower than the
    /// last ends the back-off of the sweep of `resource` (something that could not go may go
    /// now); one as high or higher leaves it, so that a shedder that measures it in its own pass
    /// and frees nothing makes the sweep back off.
    pub fn set_cannot_go(&self, resource: Resource, n: u64) {
        self.shared.account(resource).set_cannot_go(n);
        self.shared.kick();
    }

    /// Sets what of the holds of `resource`, an account of holds, is charged on it as items or
    /// leases too (for the disk of the cache: the cells of held groups present on disk), as the
    /// holder last measured it: what is held of `resource` is what is charged less it from now on,
    /// so those bytes are counted once. Measured anew whenever the holds change and at each pass
    /// of the cache's evictor; a measure frees nothing and admits nothing (the admission limit
    /// bounds the holds, not what is held), so it neither ends the sweep's back-off nor wakes a
    /// waiting request. Takes no lock.
    pub fn set_held_present(&self, resource: Resource, n: u64) {
        self.shared.account(resource).set_present(n);
    }
}
