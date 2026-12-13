//! A resource let go of in bulk: a [`Shedder`] that holds a resource as a whole (the files of a
//! cache) rather than as items on the list, and that the sweep and the room-making ask in place
//! of the items.

use std::sync::{Arc, Weak};

use crate::kind::LetGo;
use crate::manager::Manager;
use crate::resource::Resource;
use crate::sweep::{LOW_PERMILLE, SweepReport};

/// The most times one sweep asks a resource's shedder, so that a sweep's cost is bounded however
/// little each ask frees: a resource still above the low mark after them is left marked, and the
/// next sweep goes on down to the low mark ([`Manager::sweep`]). A bound on the asks of one sweep,
/// not on bytes: each ask is to bring the account all the way to the low mark, and may free any
/// amount; nothing caps what one ask or one sweep lets go of.
pub const SHED_ROUNDS: usize = 4;

/// What lets go of a resource in bulk, in its own order (the cache's evictor: the files of the
/// closed entries, then the least recently used entries, then the coldest cells of held ones), in
/// place of the items on the list: registered for one resource with [`Manager::shed_with`]. The
/// manager calls it with no lock of its own held, as it calls a [`Kind`](crate::Kind), so it may
/// take its own locks and call the manager back.
pub trait Shedder: Send + Sync {
    /// Lets go of what it holds of `resource` until the account holds `to` or less, as far as it
    /// can. [`LetGo::Gone`] when it ran: the manager reads what it freed from the account.
    /// [`LetGo::Kept`] (or [`LetGo::Busy`]) when it may let go of nothing now (another process
    /// holds the role of letting go): the manager does not back off from the resource for it, and
    /// asks again at the next sweep.
    fn shed(&self, resource: Resource, to: u64) -> LetGo;
}

impl Manager {
    /// Makes `shedder` the one that lets go of `resource`, in place of the items on the list: a
    /// sweep that finds the resource above [`HIGH_PERMILLE`](crate::HIGH_PERMILLE) of its budget
    /// asks it to bring the account to [`LOW_PERMILLE`], at most [`SHED_ROUNDS`] times, and
    /// [`Manager::make_room`] asks it for what a request lacks. The manager keeps it weak, so it
    /// never keeps the shedder alive; once it is gone, the items on the list are asked again. A
    /// later call for the same resource replaces it. Takes the manager's lock briefly.
    pub fn shed_with(&self, resource: Resource, shedder: Weak<dyn Shedder>) {
        self.shared.set_shedder(resource, shedder);
        self.shared.account(resource).unstick();
    }

    /// One pass of the sweep of `resource` through its `shedder`: asked to bring the account to
    /// the low mark until it is there, an ask frees nothing, the shedder keeps, or it was asked
    /// [`SHED_ROUNDS`] times. A pass whose asks ran and freed nothing makes the sweep back off,
    /// as a pass over the items does; a shedder that keeps does not.
    pub(crate) fn shed_pass(
        &self,
        resource: Resource,
        shedder: &Arc<dyn Shedder>,
        report: &mut SweepReport,
    ) {
        let account = self.shared.account(resource);
        account.probe();
        self.census(resource);
        let before = account.held();
        let mut ran = false;
        for _ in 0..SHED_ROUNDS {
            let held = account.held();
            if !account.above(LOW_PERMILLE)
                || shedder.shed(resource, account.at(LOW_PERMILLE)) != LetGo::Gone
            {
                break;
            }
            ran = true;
            if account.held() >= held {
                break;
            }
        }
        let freed = before.saturating_sub(account.held());
        report.freed.push((resource, freed));
        account.drained(LOW_PERMILLE);
        if account.end_probe(ran && freed == 0) {
            report.stuck.push(resource);
        }
    }

    /// Room for `n` more of `resource` asked of its `shedder`: what the account holds brought to
    /// the most it may hold (`Account::bytes_limit`: its admission limit, or the budget on an
    /// account of holds) less `n`. What `held` fell by.
    pub(crate) fn shed_room(&self, resource: Resource, n: u64, shedder: &Arc<dyn Shedder>) -> u64 {
        let account = self.shared.account(resource);
        let held = account.held();
        let _ = shedder.shed(resource, account.bytes_limit().saturating_sub(n));
        held.saturating_sub(account.held())
    }

    /// Room for `n` more bytes of `resource`, an account of holds: asked of its shedder when what
    /// it holds and `n` pass the budget, and of none otherwise (an account of holds with no
    /// shedder frees nothing for bytes). What `held` fell by.
    pub(crate) fn shed_bytes(&self, resource: Resource, n: u64) -> u64 {
        if self.shared.account(resource).bytes_short(n) == 0 {
            return 0;
        }
        self.shared
            .shedder(resource)
            .map_or(0, |shedder| self.shed_room(resource, n, &shedder))
    }
}
