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

/// The account of one resource.
///
/// `held` is everything charged; `in_use` the part of it that cannot be let go, counted exactly as
/// reservations and fixed leases come and go; `sampled` the in-use part a census last measured
/// (items on the list, in use only while something holds them), set whole by
/// [`Account::set_sampled`]. A charge of an item on the list adds to `held` alone.
pub(crate) struct Account {
    /// The budget as read at start or set since, before the share and the carve-outs.
    budget: AtomicU64,
    /// The thousandths of `budget` this process has (less than 1000 during a hand-over).
    share: AtomicU32,
    /// The thousandths of the effective budget a reservation may fill.
    admit: AtomicU32,
    /// The sum of the carve-outs taken from the budget.
    carved: AtomicU64,
    held: AtomicU64,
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
            admit: AtomicU32::new(admit.min(WHOLE)),
            carved: AtomicU64::new(0),
            held: AtomicU64::new(0),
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

    pub(crate) fn set_carved(&self, n: u64) {
        self.carved.store(n, Ordering::Release);
        self.mark();
        self.unstick();
    }

    /// The budget used: the share of the budget, less the carve-outs.
    pub(crate) fn effective(&self) -> u64 {
        let budget = self.budget.load(Ordering::Acquire);
        let share = self.share.load(Ordering::Acquire);
        permille(budget, share).saturating_sub(self.carved.load(Ordering::Acquire))
    }

    /// The most a reservation may bring `held` to.
    pub(crate) fn limit(&self) -> u64 {
        permille(self.effective(), self.admit.load(Ordering::Acquire))
    }

    /// Whether `n` more would keep `held` within the admission limit now.
    pub(crate) fn fits(&self, n: u64) -> bool {
        self.held()
            .checked_add(n)
            .is_some_and(|total| total <= self.limit())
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

    /// Charges `n` whatever the budget: as in use (what a process must keep: an adopted item),
    /// or, for an item on the list (`listed`), to `held` alone, which also ends a sweep's back-off
    /// (there is more that could be let go).
    pub(crate) fn charge(&self, n: u64, listed: bool) {
        self.mark();
        self.held.fetch_add(n, Ordering::AcqRel);
        if listed {
            self.unstick();
        } else {
            self.add_in_use(n);
        }
    }

    /// Releases `n` that was charged the same way, without ending a sweep's back-off (a charge
    /// rolled back frees nothing that was held).
    pub(crate) fn release(&self, n: u64, listed: bool) {
        if !listed {
            self.in_use.fetch_sub(n, Ordering::AcqRel);
        }
        self.held.fetch_sub(n, Ordering::AcqRel);
    }

    /// What is held now.
    pub(crate) fn held(&self) -> u64 {
        self.held.load(Ordering::Acquire)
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

    /// Counts `n` that is held already as in use exactly (`true`), or no longer (`false`): a
    /// listed lease its owner marks in use, or unmarks.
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

    /// Sets the sampled in-use part, as a census measured it.
    pub(crate) fn set_sampled(&self, n: u64) {
        self.mark();
        self.sampled.store(n, Ordering::Release);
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
            held: self.held.load(Ordering::Acquire),
            in_use: self.in_use(),
            in_use_peak: self.in_use_peak.load(Ordering::Acquire),
            waits: self.waits.load(Ordering::Relaxed),
            refusals: self.refusals.load(Ordering::Relaxed),
            charged: self.charged.load(Ordering::Acquire),
            stuck: self.is_stuck(),
        }
    }
}
