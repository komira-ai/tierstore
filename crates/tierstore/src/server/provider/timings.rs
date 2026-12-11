//! How long one preparation took, step by step, on the cache's clock: each step sampled on
//! `/metricz` as it ends (`local_cache/prepare_times.rs`), and the steps of a tree placed kept for
//! the answer to `Mount` (`MountResponse.prepare_ms` and `prepare_steps`). The same handle holds
//! what the preparation does meanwhile, for the log of a `Mount` that waits (module `waits`).

use std::sync::{Arc, Mutex, PoisonError};

use tierstore_trees_api::provider::v1::{MountResponse, PrepareStep};

use super::waits::Progress;
use crate::server::local_cache::{LocalCache, PrepareStep as Step};

/// The steps of a preparation that placed its tree, and the whole of it, in milliseconds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Timings {
    /// From the `Prepare` that began the preparation to the tree placed.
    pub total_ms: u64,
    /// The steps taken, in the order they were.
    pub steps: Vec<(Step, u64)>,
}

impl Timings {
    /// The answer to `Mount` of the tree placed at `path`, with these times.
    pub(super) fn answer(self, path: String) -> MountResponse {
        let steps = self.steps.into_iter().map(|(step, ms)| PrepareStep {
            name: step.name().to_owned(),
            ms,
        });
        MountResponse {
            path,
            prepare_ms: self.total_ms,
            prepare_steps: steps.collect(),
        }
    }
}

/// Where a preparation leaves what it tells the `Mount`s of its source ([`Report`]).
pub(super) type Kept = Arc<Report>;

/// What a preparation tells the `Mount`s of its source: its times, none until it placed its tree,
/// and none again once it begins again; and what it does meanwhile (module `waits`).
#[derive(Debug, Default)]
pub(super) struct Report {
    timings: Mutex<Option<Timings>>,
    /// What the preparation does, and since when.
    pub progress: Progress,
}

/// Puts `timings` in `kept`.
pub(super) fn keep(kept: &Kept, timings: Option<Timings>) {
    *kept.timings.lock().unwrap_or_else(PoisonError::into_inner) = timings;
}

/// The times `kept` holds.
pub(super) fn kept(kept: &Kept) -> Option<Timings> {
    kept.timings
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// The clock of one preparation: when it began, when its last step ended, and the steps so far.
pub(super) struct Laps {
    cache: LocalCache,
    began_ms: u64,
    last_ms: u64,
    steps: Vec<(Step, u64)>,
}

impl Laps {
    /// The clock of a preparation that began at `began_ms` on the clock of `cache`.
    pub(super) fn new(cache: &LocalCache, began_ms: u64) -> Self {
        Self {
            cache: cache.clone(),
            began_ms,
            last_ms: began_ms,
            steps: Vec::new(),
        }
    }

    /// `step` ended now: sampled, and kept.
    pub(super) fn lap(&mut self, step: Step) {
        let now = self.cache.now_ms();
        self.lap_at(step, now);
    }

    /// `step` ended at `at_ms`: sampled, and kept.
    pub(super) fn lap_at(&mut self, step: Step, at_ms: u64) {
        let ms = at_ms.saturating_sub(self.last_ms);
        self.last_ms = self.last_ms.max(at_ms);
        self.cache.prepare_step(step, ms);
        self.steps.push((step, ms));
    }

    /// The tree is placed, now: the whole sampled, and the times of every step.
    pub(super) fn placed(self) -> Timings {
        let total_ms = self.cache.now_ms().saturating_sub(self.began_ms);
        self.cache.prepare_placed(total_ms);
        Timings {
            total_ms,
            steps: self.steps,
        }
    }
}
