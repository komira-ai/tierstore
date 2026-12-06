//! The time each step of the start of a node takes, said on stderr as the step ends, and the time
//! from the beginning of the start to the moment the fronts are bound and `/readyz` answers: what
//! a node's journal shows of where a start's time went.

use std::sync::{Arc, Mutex};

use crate::Clock;

/// The steps of one start, timed on a clock.
pub(super) struct StartTimes {
    clock: Arc<dyn Clock>,
    /// When the start began, on the clock.
    begun: u64,
    /// When the step before ended, on the clock, and the steps that ended, with what each took.
    steps: Mutex<(u64, Vec<(&'static str, u64)>)>,
}

impl StartTimes {
    /// A start that begins now, on `clock`.
    pub(super) fn new(clock: Arc<dyn Clock>) -> Self {
        let now = clock.now();
        Self {
            clock,
            begun: now,
            steps: Mutex::new((now, Vec::new())),
        }
    }

    /// Says that `step` is done, and how long it took: since the step before ended, or since the
    /// start began.
    pub(super) fn done(&self, step: &'static str) {
        let now = self.clock.now();
        let mut steps = self
            .steps
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let took = now.saturating_sub(steps.0);
        steps.0 = now;
        steps.1.push((step, took));
        tracing::info!("tierstore: start: {step} took {took} ms");
    }

    /// Says that the fronts are bound and the node answers `/readyz`: how long since the start
    /// began, and what each step took of it. Gives the milliseconds since the start began.
    pub(super) fn ready(&self) -> u64 {
        let total = self.clock.now().saturating_sub(self.begun);
        let steps = self
            .steps
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let each: Vec<String> = (steps.1.iter())
            .map(|(step, took)| format!("{step} {took} ms"))
            .collect();
        tracing::info!(
            "tierstore: start: ready {total} ms after the start began ({})",
            each.join(", ")
        );
        total
    }
}

#[cfg(test)]
#[path = "start_times_tests.rs"]
mod tests;
