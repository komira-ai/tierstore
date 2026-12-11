//! The budget of the fetch engine of a read path over an S3 cold store
//! ([`stack::start`](super::stack::start)): the parts it sends the store at once.
//!
//! An S3 store is not a drive. Every request to it takes one of the process's connections to the
//! store, whose number is the `s3_connections` budget of the process's resource manager
//! (`tierstore-limits`, from the settings: `docs/design/resource-budgets.md`), so the parts the
//! engine has in flight are bounded by that budget and by nothing else. A part that finds every
//! connection taken waits for one, in the order it asked; no part is paced, and none is held back
//! for its class. The budget is read once, at the start.
//!
//! The budget learns nothing from the store's answers, and keeps nothing of a slow spell: a node
//! idle since has the whole budget at its next request. The store says it is overloaded itself,
//! with `503 Slow Down`, and that is answered for the part it refused alone: the upstream gives the
//! engine `Unavailable` with a wait of [`RETRY_AFTER_MS`](super::upstream::RETRY_AFTER_MS), and the
//! engine sends that part again after the longer of that wait and its own backoff.
//!
//! The part size `P` of a pack is the design's size for the pack's size class (4.4), with no
//! ladder.

use std::sync::Arc;

use tierstore_fetch::plan::size_class;
use tierstore_fetch_api::budget::{Budget, Charge, Observation, Permit};
use tierstore_limits::{Manager, Resource};
use tokio::sync::Semaphore;

/// One mebibyte.
const MIB: u64 = 1 << 20;

/// The parts the engine sends the store at once: one for each of the process's connections to
/// it.
#[derive(Debug)]
pub(crate) struct FetchBudget {
    /// One permit for each connection.
    connections: Arc<Semaphore>,
    /// The number of connections (at least one).
    total: u32,
}

impl FetchBudget {
    /// A budget of `connections` parts at once (at least one).
    #[must_use]
    pub(crate) fn of_connections(connections: u64) -> Self {
        let total = u32::try_from(connections).unwrap_or(u32::MAX).max(1);
        let permits = usize::try_from(total).unwrap_or(Semaphore::MAX_PERMITS);
        Self {
            connections: Arc::new(Semaphore::new(permits.min(Semaphore::MAX_PERMITS))),
            total,
        }
    }

    /// The parts that may be in flight at once.
    #[must_use]
    pub(crate) fn ceiling(&self) -> u32 {
        self.total
    }

    /// The parts in flight now.
    #[must_use]
    pub(crate) fn in_flight(&self) -> u32 {
        let free = u32::try_from(self.connections.available_permits()).unwrap_or(u32::MAX);
        self.total.saturating_sub(free)
    }
}

/// The budget of the engine of a read path in a process whose resources `limits` manages: its
/// `s3_connections` budget now.
#[must_use]
pub(super) fn of(limits: &Manager) -> FetchBudget {
    FetchBudget::of_connections(limits.row(Resource::S3Connections).budget)
}

#[async_trait::async_trait]
impl Budget for FetchBudget {
    async fn acquire(&self, charge: Charge) -> Permit {
        // A degraded read is charged its `k` parts; never more than the whole budget, so that it
        // can be granted.
        let parts = charge.parts.clamp(1, self.total);
        let connections = Arc::clone(&self.connections);
        // The semaphore is never closed, so the permit is always there; were it closed, the part
        // would go out without one rather than never.
        let permit = connections.acquire_many_owned(parts).await.ok();
        Permit::new(move || drop(permit))
    }

    fn observe(&self, _observation: Observation) {}

    fn part_size(&self, pack_size: u64) -> u64 {
        // 4.4: 32 MiB parts for a pack up to 512 MiB, 64 MiB above.
        match size_class(pack_size) {
            0 | 1 => 32 * MIB,
            _ => 64 * MIB,
        }
    }
}
