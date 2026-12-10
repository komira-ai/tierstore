//! What the core tells the node of the holders it bounds by a count: the connections of the
//! control socket, the prefetches that run, the failures a tree keeps for its attachments, the
//! attachments of runs and the commits of renames that run, and the numbers the table of trees has
//! given (`local_cache/fs_holders.rs`).

use tierstore_limits::Manager;

use crate::server::local_cache::fs_holders::{Holder, HolderReport};

use super::super::attach::{Failure, MOST_FAILURES};
use super::super::fills::Report;
use super::super::ino::MOST_TREES;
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
    /// Charges the attachments of runs to `limits`, the process's resource manager, from now on,
    /// and reports the core's other bounds to it (`core/limits.rs`): given at the start, before the
    /// file's attachments are made again.
    pub(in crate::server::treefs) fn use_limits(&self, limits: Manager) {
        self.report_to(&limits);
        self.state().attachments.set_limits(limits);
    }

    /// Records `failure` for every attachment of the tree `number` (`Attachments::fail`), and tells
    /// the node when the tree held [`MOST_FAILURES`] and did not keep it.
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

    /// Tells the node the attachments of runs there are, the most there may be, and the attaches
    /// refused since the start for want of room (`Attachments::add`).
    pub(in crate::server::treefs) fn report_attachments(&self) {
        let (held, most, refused) = {
            let state = self.state();
            (
                state.attachments.count(),
                state.attachments.most(),
                state.attachments.refused(),
            )
        };
        self.report_holder(Holder::Attachments, (held, most), refused);
    }

    /// Tells the node the tree numbers the table has given and how many there are. No number is
    /// taken back, since a number is an inode number the kernel and NFS clients may hold as long as
    /// the mount lives, so the count only grows, and nothing is refused until the last number is
    /// given (`TableError::Full`).
    pub(in crate::server::treefs) fn report_tree_numbers(&self) {
        let given = usize::try_from(self.table.given()).unwrap_or(usize::MAX);
        let most = usize::try_from(MOST_TREES).unwrap_or(usize::MAX);
        self.report_holder(Holder::TreeNumbers, (given, most), 0);
    }

    /// Tells the node the most failures one tree holds now, and how many failures were not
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
