//! What the core tells the node of the holders it bounds by a count: the connections of the
//! control socket, the prefetches that run, the failures an attachment keeps and the commits of
//! renames that run (`local_cache/fs_holders.rs`).

use crate::server::local_cache::fs_holders::{Holder, HolderReport};

use super::super::attach::{Failure, MOST_FAILURES};
use super::super::fills::Report;
use super::Core;

impl Core {
    /// Tells the node that `holder` holds `held` of at most `limit` and has not taken `refused`
    /// since the process started; the caller does not wait.
    pub(in crate::server::treefs) fn report_holder(
        &self,
        holder: Holder,
        (held, limit): (usize, usize),
        refused: u64,
    ) {
        self.fills.report(Report::Holder(HolderReport {
            mount: self.settings.mount_id.clone(),
            process: u64::from(std::process::id()),
            holder,
            held: u64::try_from(held).unwrap_or(u64::MAX),
            limit: u64::try_from(limit).unwrap_or(u64::MAX),
            refused,
        }));
    }
}

impl Core {
    /// Records `failure` on every attachment of the tree `number` (`Attachments::fail`), and tells
    /// the node when an attachment held [`MOST_FAILURES`] and did not keep it.
    pub(in crate::server::treefs) fn record_failure(&self, number: u64, failure: &Failure) {
        let (omitted, held, total) = {
            let mut state = self.state();
            let omitted = state.attachments.fail(number, failure);
            (
                omitted,
                state.attachments.most_failures_held(),
                state.attachments.omitted(),
            )
        };
        if omitted > 0 {
            self.report_holder(Holder::AttachFailures, (held, MOST_FAILURES), total);
        }
    }

    /// Tells the node the most failures one attachment holds now, and how many failures were not
    /// kept since the start.
    pub(in crate::server::treefs) fn report_attach_failures(&self) {
        let (held, total) = {
            let state = self.state();
            (
                state.attachments.most_failures_held(),
                state.attachments.omitted(),
            )
        };
        self.report_holder(Holder::AttachFailures, (held, MOST_FAILURES), total);
    }
}

#[cfg(test)]
#[path = "holders_tests.rs"]
mod tests;
