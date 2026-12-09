//! The account of one resource: its budget and what is charged against it, all atomics, so a
//! charge, a release and a read never take a lock.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use crate::refusal::Over;
use crate::resource::Resource;

/// Thousandths: a share or an admission limit of 1000 is the whole budget.
pub(crate) const WHOLE: u32 = 1000;

/// The account of one resource.
///
/// `held` is everything charged; `in_use` the part of it that cannot be let go, counted exactly as
/// reservations and fixed leases come and go; `sampled` the in-use part a census last measured
/// (items held only through a reference count), set whole by [`Account::set_sampled`].
pub(crate) struct Account {
    /// The budget as read at start or set since, before the share and the carve-outs.
    budget: AtomicU64,
    /// The thousandths of `budget` this process has (less than 1000 during a hand-over).
    share: AtomicU32,
    /// The thousandths of the effective budget a reservation may fill (fixed at build).
    admit: u32,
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
            admit: admit.min(WHOLE),
            carved: AtomicU64::new(0),
            held: AtomicU64::new(0),
            in_use: AtomicU64::new(0),
            sampled: AtomicU64::new(0),
            in_use_peak: AtomicU64::new(0),
            waits: AtomicU64::new(0),
            refusals: AtomicU64::new(0),
            charged: AtomicBool::new(false),
        }
    }

    pub(crate) fn set_budget(&self, n: u64) {
        self.budget.store(n, Ordering::Release);
    }

    pub(crate) fn set_share(&self, permille: u32) {
        self.share.store(permille.min(WHOLE), Ordering::Release);
    }

    pub(crate) fn set_carved(&self, n: u64) {
        self.carved.store(n, Ordering::Release);
        self.mark();
    }

    /// The budget used: the share of the budget, less the carve-outs.
    pub(crate) fn effective(&self) -> u64 {
        let budget = self.budget.load(Ordering::Acquire);
        let share = self.share.load(Ordering::Acquire);
        permille(budget, share).saturating_sub(self.carved.load(Ordering::Acquire))
    }

    /// The most a reservation may bring `held` to.
    fn limit(&self) -> u64 {
        permille(self.effective(), self.admit)
    }

    /// Marks the resource as having an adopter.
    pub(crate) fn mark(&self) {
        self.charged.store(true, Ordering::Release);
    }

    /// Charges `n` as in use if `held` stays within the admission limit, without raising the peak
    /// ([`Account::note_peak`] does, once the whole charge holds); otherwise charges nothing,
    /// counts one refusal and says what was over.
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
            Err(held) => {
                self.refusals.fetch_add(1, Ordering::Relaxed);
                Err(Over {
                    resource,
                    budget: limit,
                    held,
                    needed: n,
                    in_use: self.in_use(),
                })
            }
        }
    }

    /// Charges `n` as in use whatever the budget (what a process must keep: an adopted item).
    pub(crate) fn charge(&self, n: u64) {
        self.mark();
        self.held.fetch_add(n, Ordering::AcqRel);
        self.add_in_use(n);
    }

    /// Releases `n` that was charged as in use.
    pub(crate) fn release(&self, n: u64) {
        self.in_use.fetch_sub(n, Ordering::AcqRel);
        self.held.fetch_sub(n, Ordering::AcqRel);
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
        }
    }
}
