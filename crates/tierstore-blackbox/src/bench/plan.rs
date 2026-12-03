//! How many objects the bench puts and reads, and how many of them the node's cache holds.

/// The share of the cache's budget the bench's objects take, in percent: the rest is the node's
/// own files, so that nothing is evicted during a run.
const BUDGET_PERCENT: u64 = 80;

/// The fewest PUTs or misses of a paired pass a small cache cuts the pass to.
const LEAST_PAIRED: u32 = 8;

/// What a run does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Plan {
    /// The PUTs of `put-8m`, each arm.
    pub put_count: u32,
    /// The misses of `miss-8m`, each arm.
    pub miss_count: u32,
    /// The objects of the 16-reader passes.
    pub objects: u32,
    /// The readers (lanes) of those passes.
    pub readers: u32,
    /// The rounds of the hit passes.
    pub hit_rounds: u32,
    /// The size of every object, in bytes.
    pub object_bytes: u64,
}

impl Plan {
    /// The objects the node's cache takes: every PUT through the node, every miss and every object
    /// of the 16-reader passes.
    fn cached(&self) -> u64 {
        u64::from(self.put_count) + u64::from(self.miss_count) + u64::from(self.objects)
    }

    /// This plan cut to fit a cache of `budget_mib` MiB, with a line for each cut: the PUTs and
    /// misses first (down to [`LEAST_PAIRED`] each), then the objects of the 16-reader passes
    /// (down to the readers, one object each).
    ///
    /// # Errors
    /// Even the least plan does not fit.
    pub(super) fn fit(self, budget_mib: u64) -> Result<(Self, Vec<String>), String> {
        let object_mib = (self.object_bytes >> 20).max(1);
        let room = budget_mib * BUDGET_PERCENT / 100 / object_mib;
        let mut plan = self;
        while plan.cached() > room {
            if plan.put_count > LEAST_PAIRED && plan.put_count >= plan.miss_count {
                plan.put_count -= 1;
            } else if plan.miss_count > LEAST_PAIRED {
                plan.miss_count -= 1;
            } else if plan.objects > plan.readers {
                plan.objects -= 1;
            } else {
                return Err(format!(
                    "the scratch is too small: the cache's budget of {budget_mib} MiB holds {room} objects of {object_mib} MiB at {BUDGET_PERCENT}%, and the least run takes {}",
                    plan.cached()
                ));
            }
        }
        let mut notes = Vec::new();
        for (name, was, now) in [
            ("put-count", self.put_count, plan.put_count),
            ("miss-count", self.miss_count, plan.miss_count),
            ("objects", self.objects, plan.objects),
        ] {
            if was != now {
                notes.push(format!(
                    "{name} cut from {was} to {now}: the cache's budget of {budget_mib} MiB holds {room} objects of {object_mib} MiB at {BUDGET_PERCENT}%"
                ));
            }
        }
        Ok((plan, notes))
    }
}

#[cfg(test)]
#[path = "plan_tests.rs"]
mod tests;
