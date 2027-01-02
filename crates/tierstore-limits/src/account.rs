//! The account of one resource: its budget and what is charged against it, all atomics, so a
//! charge, a release and a read never take a lock.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};

use crate::refusal::Over;
use crate::resource::Resource;

/// Thousandths: a share or an admission limit of 1000 is the whole budget.
pub(crate) const WHOLE: u32 = 1000;

/// The sweep of the resource may scan its items.
const FREE: u8 = 0;
/// A pass of the sweep runs; a release, an item turning unused, a budget change or a new item
/// since it began sets [`FREE`] again.
const PROBING: u8 = 1;
/// The last pass freed nothing: the sweep does not scan again until [`FREE`] is set.
const STUCK: u8 = 2;

/// How a charge is held: what decides whether it counts in use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum How {
    /// The charge of an item on the list: held, and in use only as a census or its owner says.
    Listed,
    /// A fixed lease, or a listed lease its owner marks in use: in use, except on an account of
    /// holds ([`Account::count_holds`]), where it is held alone.
    Fixed,
    /// What a reservation holds (and a pool, and a grant): in use on every account; on an account
    /// of holds, a hold.
    Reserved,
}

/// The account of one resource.
///
/// `held` is everything charged; `in_use` the part of it that cannot be let go, counted exactly as
/// reservations and fixed leases come and go; `sampled` the in-use part a census last measured
/// (items on the list, in use only while something holds them), set whole by
/// [`Account::set_sampled`]. A charge of an item on the list adds to `held` alone.
///
/// An account of holds ([`Account::count_holds`]) counts in use what reservations hold of it, and
/// nothing else (its fixed leases, marked leases and census add to `held` alone), and its
/// admission limit bounds that, not `held`: the holds of the disk cache, where what is held is the
/// cache's cells and files, which its own shedder lets go of, and what is in use is what holders
/// said they will read. What of the holds is charged a second time as items (the cells of a held
/// group present on disk) is measured by the holder ([`Account::set_present`]) and counted once:
/// `held` is what is charged less it, so it is what is on disk plus what is held and not on disk
/// yet, and never below in use.
pub(crate) struct Account {
    /// The budget as read at start or set since, before the share and the carve-outs.
    budget: AtomicU64,
    /// The thousandths of `budget` this process has (less than 1000 during a hand-over).
    share: AtomicU32,
    /// A limit that is the process's own, which no share splits: the budget used is at most this
    /// less the carve-outs (`u64::MAX`: none).
    process_limit: AtomicU64,
    /// The thousandths of the effective budget a reservation may fill.
    admit: AtomicU32,
    /// The sum of the carve-outs taken from the budget.
    carved: AtomicU64,
    /// What of the resource the sweep cannot let go of and no reservation holds: taken from the
    /// admission limit ([`Account::set_cannot_go`]).
    cannot_go: AtomicU64,
    /// Whether this is an account of holds.
    holds: AtomicBool,
    /// Everything charged, the holds and the items they cover both: `held` is this less `present`.
    held: AtomicU64,
    /// What of the holds is charged as items too, as the holder last measured it
    /// ([`Account::set_present`]): taken off what is charged, so it is counted once.
    present: AtomicU64,
    in_use: AtomicU64,
    sampled: AtomicU64,
    in_use_peak: AtomicU64,
    waits: AtomicU64,
    refusals: AtomicU64,
    /// Whether the resource has an adopter, so that it is exported.
    charged: AtomicBool,
    /// Whether an adopter said it charges the resource ([`Account::adopt`]), not only a carve-out
    /// or a watch marked it.
    adopted: AtomicBool,
    /// Whether a sweep is letting go of items of this resource now (one at a time).
    sweeping: AtomicBool,
    /// Whether the last pass of the sweep left the resource above the low mark (it stopped at its
    /// scan cap, or found the rest in use): the next sweep goes on down to the low mark, though
    /// the resource is under the high mark by then. Ended once a sweep or a release finds it at
    /// or below the low mark.
    draining: AtomicBool,
    /// The back-off of the sweep: [`FREE`], [`PROBING`] or [`STUCK`].
    stuck: AtomicU8,
    /// Whether the next crossing of the high mark calls the pressure callback.
    armed: AtomicBool,
}

/// The numbers of one account at one moment (each read on its own, not as one atomic picture).
pub(crate) struct Numbers {
    pub(crate) budget: u64,
    pub(crate) carved: u64,
    pub(crate) held: u64,
    pub(crate) in_use: u64,
    pub(crate) in_use_peak: u64,
    pub(crate) waits: u64,
    pub(crate) refusals: u64,
    pub(crate) charged: bool,
    pub(crate) stuck: bool,
}

/// `n` thousandths of `of`, rounded down, with no overflow.
fn permille(of: u64, n: u32) -> u64 {
    let part = u128::from(of) * u128::from(n) / u128::from(WHOLE);
    // `n` is at most 1000, so the part is at most `of`.
    u64::try_from(part).unwrap_or(of)
}

impl Account {
    pub(crate) fn new(budget: u64, admit: u32) -> Account {
        Account {
            budget: AtomicU64::new(budget),
            share: AtomicU32::new(WHOLE),
            process_limit: AtomicU64::new(u64::MAX),
            admit: AtomicU32::new(admit.min(WHOLE)),
            carved: AtomicU64::new(0),
            cannot_go: AtomicU64::new(0),
            holds: AtomicBool::new(false),
            held: AtomicU64::new(0),
            present: AtomicU64::new(0),
            in_use: AtomicU64::new(0),
            sampled: AtomicU64::new(0),
            in_use_peak: AtomicU64::new(0),
            waits: AtomicU64::new(0),
            refusals: AtomicU64::new(0),
            charged: AtomicBool::new(false),
            adopted: AtomicBool::new(false),
            sweeping: AtomicBool::new(false),
            draining: AtomicBool::new(false),
            stuck: AtomicU8::new(FREE),
            armed: AtomicBool::new(true),
        }
    }

    pub(crate) fn set_budget(&self, n: u64) {
        self.budget.store(n, Ordering::Release);
        self.unstick();
    }

    pub(crate) fn set_admit(&self, permille: u32) {
        self.admit.store(permille.min(WHOLE), Ordering::Release);
        self.unstick();
    }

    pub(crate) fn set_share(&self, permille: u32) {
        self.share.store(permille.min(WHOLE), Ordering::Release);
        self.unstick();
    }

    /// Sets the limit that is the process's own (see the field). Called before anything is
    /// charged.
    pub(crate) fn set_process_limit(&self, n: u64) {
        self.process_limit.store(n, Ordering::Release);
    }

    pub(crate) fn set_carved(&self, n: u64) {
        self.carved.store(n, Ordering::Release);
        self.mark();
        self.unstick();
    }

    /// Makes this an account of holds, whose admission limit is `admit` thousandths of the budget
    /// used (see the type). Called before anything is charged.
    pub(crate) fn count_holds(&self, admit: u32) {
        self.holds.store(true, Ordering::Release);
        self.set_admit(admit);
    }

    /// Whether this is an account of holds.
    pub(crate) fn is_holds(&self) -> bool {
        self.holds.load(Ordering::Acquire)
    }

    /// Sets what of the resource cannot be let go of and no reservation holds: the admission limit
    /// is lowered by it. Less than before ends the sweep's back-off (something that could not go
    /// may go now); as much or more does not, so a shedder that measures it in the pass that finds
    /// nothing to let go of leaves the sweep backing off.
    pub(crate) fn set_cannot_go(&self, n: u64) {
        if self.cannot_go.swap(n, Ordering::AcqRel) > n {
            self.unstick();
        }
    }

    /// Sets what of the holds is charged as items too (the cells of held groups present on disk),
    /// as the holder measured it: `held` counts it once from now on. It frees nothing and admits
    /// nothing, so it neither ends the sweep's back-off nor grants a waiting request.
    pub(crate) fn set_present(&self, n: u64) {
        self.present.store(n, Ordering::Release);
    }

    /// What the admission limit bounds: what is held, or, on an account of holds, what
    /// reservations hold.
    fn bounded(&self) -> u64 {
        if self.is_holds() {
            self.in_use.load(Ordering::Acquire)
        } else {
            self.held()
        }
    }

    /// Whether a charge held so counts in use on this account.
    fn counts_in_use(&self, how: How) -> bool {
        match how {
            How::Listed => false,
            How::Fixed => !self.is_holds(),
            How::Reserved => true,
        }
    }

    /// The budget used: the share of the budget or the process's own limit, whichever is lower,
    /// less the carve-outs.
    pub(crate) fn effective(&self) -> u64 {
        let budget = self.budget.load(Ordering::Acquire);
        let share = self.share.load(Ordering::Acquire);
        let own = self.process_limit.load(Ordering::Acquire);
        permille(budget, share)
            .min(own)
            .saturating_sub(self.carved.load(Ordering::Acquire))
    }

    /// The most a reservation may bring `held` to (on an account of holds, what reservations
    /// hold): the admission limit's thousandths of the budget used, less what cannot go.
    pub(crate) fn limit(&self) -> u64 {
        permille(self.effective(), self.admit.load(Ordering::Acquire))
            .saturating_sub(self.cannot_go.load(Ordering::Acquire))
    }

    /// Whether `n` more would keep what the limit bounds within it now.
    pub(crate) fn fits(&self, n: u64) -> bool {
        self.bounded()
            .checked_add(n)
            .is_some_and(|total| total <= self.limit())
    }

    /// The most `held` may be brought to: the admission limit, or, on an account of holds (whose
    /// limit bounds the holds alone), the budget used.
    pub(crate) fn bytes_limit(&self) -> u64 {
        if self.is_holds() {
            self.effective()
        } else {
            self.limit()
        }
    }

    /// How much `n` more would take `held` past [`Account::bytes_limit`] now (0 when it fits).
    pub(crate) fn bytes_short(&self, n: u64) -> u64 {
        self.held()
            .saturating_add(n)
            .saturating_sub(self.bytes_limit())
    }

    /// The least budget (before the share and the carve-outs) at which `n` more would keep what
    /// the limit bounds within it, with the share, the process's own limit, the admission limit,
    /// the carve-outs and what cannot go as they are now; `None` when no budget would (the
    /// process's own limit or the carve-outs leave too little). The limit grows with the budget,
    /// so the least one is found by halving the range.
    pub(crate) fn budget_for(&self, n: u64) -> Option<u64> {
        let wanted = self.bounded().checked_add(n)?;
        let share = self.share.load(Ordering::Acquire);
        let own = self.process_limit.load(Ordering::Acquire);
        let admit = self.admit.load(Ordering::Acquire);
        let carved = self.carved.load(Ordering::Acquire);
        let cannot_go = self.cannot_go.load(Ordering::Acquire);
        let limit_at = |budget: u64| {
            let effective = permille(budget, share).min(own).saturating_sub(carved);
            permille(effective, admit).saturating_sub(cannot_go)
        };
        if limit_at(u64::MAX) < wanted {
            return None;
        }
        // The least budget is in `low..=high`: `high` is one whose limit holds `wanted`.
        let (mut low, mut high) = (0u64, u64::MAX);
        while low < high {
            let mid = low + (high - low) / 2;
            if limit_at(mid) >= wanted {
                high = mid;
            } else {
                low = mid + 1;
            }
        }
        Some(high)
    }

    /// How much `n` more would take what the limit bounds past it now (0 when it fits).
    pub(crate) fn short(&self, n: u64) -> u64 {
        self.bounded()
            .saturating_add(n)
            .saturating_sub(self.limit())
    }

    /// The numbers of a request for `n` of `resource` that does not fit, as they are now.
    pub(crate) fn over(&self, resource: Resource, n: u64) -> Over {
        self.over_at(resource, self.held(), n)
    }

    /// The numbers of a request for `n` of `resource` that did not fit when `held` was held.
    fn over_at(&self, resource: Resource, held: u64, n: u64) -> Over {
        Over {
            resource,
            budget: self.limit(),
            held,
            needed: n,
            in_use: self.in_use(),
        }
    }

    /// The numbers of a request for `n` of an account of holds that did not fit when its
    /// reservations held `in_use`.
    fn over_holds(&self, resource: Resource, in_use: u64, n: u64) -> Over {
        Over {
            resource,
            budget: self.limit(),
            held: self.held(),
            needed: n,
            in_use,
        }
    }

    /// Counts one refusal of a request for want of this resource.
    pub(crate) fn refuse(&self) {
        self.refusals.fetch_add(1, Ordering::Relaxed);
    }

    /// Counts one request that waits for this resource.
    pub(crate) fn wait(&self) {
        self.waits.fetch_add(1, Ordering::Relaxed);
    }

    /// Marks the resource as having an adopter.
    pub(crate) fn mark(&self) {
        self.charged.store(true, Ordering::Release);
    }

    /// Marks the resource as charged by an adopter of its own.
    pub(crate) fn adopt(&self) {
        self.mark();
        self.adopted.store(true, Ordering::Release);
    }

    /// Whether an adopter said it charges the resource.
    pub(crate) fn adopted(&self) -> bool {
        self.adopted.load(Ordering::Acquire)
    }

    /// Charges `n` as in use if `held` stays within the admission limit, without raising the peak
    /// ([`Account::note_peak`] does, once the whole charge holds); otherwise charges nothing and
    /// says what was over. A refusal is counted by the caller ([`Account::refuse`]), once per
    /// request refused, not once per try.
    pub(crate) fn try_charge(&self, resource: Resource, n: u64) -> Result<(), Over> {
        self.mark();
        let limit = self.limit();
        let fit = |held: u64| held.checked_add(n).filter(|&total| total <= limit);
        if self.is_holds() {
            // The holds are bounded: they are charged first, then held.
            return match self
                .in_use
                .try_update(Ordering::AcqRel, Ordering::Acquire, fit)
            {
                Ok(_) => {
                    self.held.fetch_add(n, Ordering::AcqRel);
                    Ok(())
                }
                Err(in_use) => Err(self.over_holds(resource, in_use, n)),
            };
        }
        match self
            .held
            .try_update(Ordering::AcqRel, Ordering::Acquire, fit)
        {
            Ok(_) => {
                // The peak is raised by the caller once every part of the charge holds, so a part
                // released again by a rollback never moves it.
                self.in_use.fetch_add(n, Ordering::AcqRel);
                Ok(())
            }
            Err(held) => Err(self.over_at(resource, held, n)),
        }
    }

    /// Charges `n` whatever the budget, held `how`: as in use (what a process must keep: an
    /// adopted item), or, when it does not count in use ([`How`]), to `held` alone, which also
    /// ends a sweep's back-off (there is more that could be let go).
    pub(crate) fn charge(&self, n: u64, how: How) {
        self.mark();
        self.held.fetch_add(n, Ordering::AcqRel);
        if self.counts_in_use(how) {
            self.add_in_use(n);
        } else {
            self.unstick();
        }
    }

    /// Releases `n` that was charged the same way, without ending a sweep's back-off (a charge
    /// rolled back frees nothing that was held).
    pub(crate) fn release(&self, n: u64, how: How) {
        if self.counts_in_use(how) {
            self.in_use.fetch_sub(n, Ordering::AcqRel);
        }
        self.held.fetch_sub(n, Ordering::AcqRel);
    }

    /// Counts `n` that a reservation held as a fixed lease's from now on: on an account of holds
    /// it is held alone, no longer in use; on any other it stays in use.
    pub(crate) fn fix_reserved(&self, n: u64) {
        if self.is_holds() {
            self.in_use.fetch_sub(n, Ordering::AcqRel);
        }
    }

    /// What is held now: everything charged, less what of it the holds and the items both charge
    /// ([`Account::set_present`]).
    pub(crate) fn held(&self) -> u64 {
        self.held
            .load(Ordering::Acquire)
            .saturating_sub(self.present.load(Ordering::Acquire))
    }

    /// Whether `held` is above `mark` thousandths of the budget used.
    pub(crate) fn above(&self, mark: u32) -> bool {
        u128::from(self.held()) * u128::from(WHOLE)
            > u128::from(self.effective()) * u128::from(mark)
    }

    /// How much `held` is above `mark` thousandths of the budget used (0 when it is not).
    pub(crate) fn excess(&self, mark: u32) -> u64 {
        self.held().saturating_sub(self.at(mark))
    }

    /// `mark` thousandths of the budget used: what a sweep down to that mark brings `held` to.
    pub(crate) fn at(&self, mark: u32) -> u64 {
        permille(self.effective(), mark)
    }

    /// Whether this charge took `held` above `high` thousandths of the budget used while the
    /// callback was armed: true once per crossing, until [`Account::rearm`].
    pub(crate) fn cross(&self, high: u32) -> bool {
        self.above(high) && self.armed.swap(false, Ordering::AcqRel)
    }

    /// Arms the callback again once `held` is back at or below `high` thousandths.
    pub(crate) fn rearm(&self, high: u32) {
        if !self.armed.load(Ordering::Acquire) && !self.above(high) {
            self.armed.store(true, Ordering::Release);
        }
    }

    /// Ends the sweep's back-off: something changed that may let a pass free room.
    pub(crate) fn unstick(&self) {
        if self.stuck.load(Ordering::Acquire) != FREE {
            self.stuck.store(FREE, Ordering::Release);
        }
    }

    /// Whether the sweep is backing off.
    pub(crate) fn is_stuck(&self) -> bool {
        self.stuck.load(Ordering::Acquire) == STUCK
    }

    /// Takes the resource for one sweep: false when another sweep has it.
    pub(crate) fn begin_sweep(&self) -> bool {
        !self.sweeping.swap(true, Ordering::AcqRel)
    }

    /// Gives the resource back after a sweep.
    pub(crate) fn end_sweep(&self) {
        self.sweeping.store(false, Ordering::Release);
    }

    /// Whether a sweep lets go of items of this resource: it is above `high` thousandths of the
    /// budget used, or above `low` while the last pass left it so ([`Account::drained`]). Found
    /// at or below `low`, the mark the last pass left is ended (a release that brings it there
    /// ends it too, [`Account::undrain`]).
    pub(crate) fn wants_sweep(&self, high: u32, low: u32) -> bool {
        if self.above(high) {
            return true;
        }
        if !self.above(low) {
            self.draining.store(false, Ordering::Release);
            return false;
        }
        self.draining.load(Ordering::Acquire)
    }

    /// Notes, at the end of a pass of the sweep, whether it left the resource above `low`.
    pub(crate) fn drained(&self, low: u32) {
        self.draining.store(self.above(low), Ordering::Release);
    }

    /// Ends the mark the last pass left once a release brings the resource to `low` or below, so
    /// that a resource charged up again under the high mark is not swept until it crosses it.
    /// One atomic load while no pass left a mark.
    pub(crate) fn undrain(&self, low: u32) {
        if self.draining.load(Ordering::Acquire) && !self.above(low) {
            self.draining.store(false, Ordering::Release);
        }
    }

    /// Notes that a pass begins, so that a trigger during the pass is not lost.
    pub(crate) fn probe(&self) {
        self.stuck.store(PROBING, Ordering::Release);
    }

    /// Ends a pass. One that freed nothing makes the sweep back off, unless a trigger came during
    /// it; says whether it does.
    pub(crate) fn end_probe(&self, freed_nothing: bool) -> bool {
        let to = if freed_nothing { STUCK } else { FREE };
        self.stuck
            .compare_exchange(PROBING, to, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
            && freed_nothing
    }

    /// Counts `n` of a listed lease its owner marks in use (`true`) or unmarks as in use exactly,
    /// or no longer, as [`Account::set_exact`] does; on an account of holds, which counts only its
    /// reservations in use, it changes nothing.
    pub(crate) fn mark_in_use(&self, n: u64, in_use: bool) {
        if !self.is_holds() {
            self.set_exact(n, in_use);
        }
    }

    /// Counts `n` that is held already as in use exactly (`true`), or no longer (`false`): what a
    /// reservation held, made the charge of an item on the list.
    pub(crate) fn set_exact(&self, n: u64, in_use: bool) {
        if in_use {
            self.add_in_use(n);
        } else {
            self.in_use.fetch_sub(n, Ordering::AcqRel);
        }
    }

    fn add_in_use(&self, n: u64) {
        let exact = self.in_use.fetch_add(n, Ordering::AcqRel).saturating_add(n);
        self.peak(exact.saturating_add(self.sampled.load(Ordering::Acquire)));
    }

    /// Sets the sampled in-use part, as a census measured it; on an account of holds, which
    /// counts only its reservations in use, it stays 0.
    pub(crate) fn set_sampled(&self, n: u64) {
        self.mark();
        if !self.is_holds() {
            self.sampled.store(n, Ordering::Release);
        }
        self.note_peak();
    }

    /// Raises the peak to `n` if it is lower.
    pub(crate) fn peak(&self, n: u64) {
        self.in_use_peak.fetch_max(n, Ordering::AcqRel);
    }

    /// Raises the peak to what is in use now.
    pub(crate) fn note_peak(&self) {
        self.peak(self.in_use());
    }

    /// The in-use amount: the exact part and the sampled part.
    fn in_use(&self) -> u64 {
        self.in_use
            .load(Ordering::Acquire)
            .saturating_add(self.sampled.load(Ordering::Acquire))
    }

    pub(crate) fn numbers(&self) -> Numbers {
        Numbers {
            budget: self.effective(),
            carved: self.carved.load(Ordering::Acquire),
            held: self.held(),
            in_use: self.in_use(),
            in_use_peak: self.in_use_peak.load(Ordering::Acquire),
            waits: self.waits.load(Ordering::Relaxed),
            refusals: self.refusals.load(Ordering::Relaxed),
            charged: self.charged.load(Ordering::Acquire),
            stuck: self.is_stuck(),
        }
    }
}
