//! The budgets of the two processes of a hand-over (`docs/design/resource-budgets.md`, section 8).
//!
//! From the taker's `ack` until one of the two has gone, two tierstore processes run on one
//! machine: what it has once, its memory and its table of open files, is split between them by
//! the process's resource manager ([`Manager::begin_overlap`]: each resource's
//! [`Overlap`](tierstore_limits::Overlap) says how), and what each has of its own (its S3 pools,
//! its listening sockets, its tables) or what one budget bounds for both (the volume's bytes) is
//! not.
//!
//! - The running instance splits at the taker's `ack` (`offer.rs`) and lets go of its unused items
//!   down to its share; it gives the whole budgets back when that taker does not complete (gone
//!   before `done`, or before `ready` when it asked for the step), and keeps the split until it
//!   exits when the taker completes.
//! - The successor splits before it serves when it has a predecessor that goes on running beside
//!   it (the `ready` step's, whose connection it follows), and makes its budgets whole once that
//!   predecessor has exited ([`successor`]): the same event that ends its wait for the write role.
//!   An image this process executed from (macOS: the same process, no second one) is no
//!   predecessor: nothing is split.
//!
//! Each end logs each split budget, and each budget made whole again.
//!
//! What is not enforced across the two: the bytes of the cache's volume. Each process's account
//! counts only the entries it holds open and the closed ones it can lock, so the two together may
//! reach twice the budget for the overlap's length; the free floor of the volume, which each
//! process's evictor or removal of closed entries checks on its own, is the one guard across both.

use std::time::Duration;

use tierstore_limits::{Manager, Overlap, Resource};

use crate::server::local_cache::LocalCache;
use crate::server::lock::Received;

use super::written::{self, Predecessor};

/// Which process of a hand-over this one is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum End {
    /// The running instance, which hands the node over.
    Predecessor,
    /// The process that takes it.
    Successor,
}

impl End {
    /// What the log lines call it.
    fn label(self) -> &'static str {
        match self {
            End::Predecessor => "predecessor",
            End::Successor => "successor",
        }
    }
}

/// Splits the budgets of what the machine has once with the other process of a hand-over, and
/// lets go of the unused items down to them, on a thread that may block; logs each split budget.
/// A second call changes nothing.
pub(crate) async fn begin(limits: &Manager, end: End) {
    let manager = limits.clone();
    if let Ok(Some(report)) = crate::blocking::work(move || manager.begin_overlap()).await {
        tracing::info!(
            end = end.label(),
            let_go = report.let_go,
            "tierstore: a hand-over began: the budgets of what the machine has once are split"
        );
        said(limits, end);
    }
}

/// Makes the budgets [`begin`] split whole again; logs each. Changes nothing if they are whole.
pub(crate) fn end(limits: &Manager, end: End) {
    if limits.end_overlap() {
        tracing::info!(
            end = end.label(),
            "tierstore: a hand-over ended: the budgets of what the machine has once are whole"
        );
        said(limits, end);
    }
}

/// Logs the budget of each resource the machine has once, with this process's share of it.
fn said(limits: &Manager, end: End) {
    for resource in Resource::ALL {
        if let Overlap::Split(_) = resource.overlap() {
            let row = limits.row(resource);
            tracing::info!(
                end = end.label(),
                resource = resource.label(),
                budget = row.budget,
                unit = resource.unit(),
                share = limits.share_of(resource),
                held = row.held,
                "tierstore: the budget of a resource in a hand-over"
            );
        }
    }
}

/// The successor's side of a hand-over whose predecessor goes on running beside it (`follow`, the
/// `ready` step's connection and the lock it handed over): the budgets are split before this
/// returns, so before the successor serves; the cache is promised the write role, which it takes
/// at the predecessor's `written` or end ([`written::follow`]); and once the predecessor has
/// exited the budgets are whole again. With no such predecessor (a start alone, or the image this
/// process executed from, which is this same process) nothing is split.
pub(crate) async fn successor(
    limits: Manager,
    follow: Option<(Predecessor, Received)>,
    cache: &LocalCache,
    bound: Duration,
) {
    let Some((predecessor, received)) = follow else {
        return;
    };
    begin(&limits, End::Successor).await;
    cache.promise_write_role();
    let cache = cache.clone();
    drop(tokio::spawn(async move {
        written::follow(predecessor, received, cache, bound).await;
        end(&limits, End::Successor);
    }));
}

#[cfg(test)]
#[path = "limits_tests.rs"]
mod tests;
