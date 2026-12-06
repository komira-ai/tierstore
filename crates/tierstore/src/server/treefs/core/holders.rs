//! What the core tells the node of the holders it bounds by a count: the connections of the
//! control socket, the trees in memory that nothing holds, the commits of renames that run and the
//! numbers the table of trees has given (`local_cache/fs_holders.rs`).

use crate::server::local_cache::fs_holders::{Holder, HolderReport};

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
    /// Tells the node the tree numbers the table has given and how many there are. No number is
    /// taken back, since a number is an inode number the kernel and NFS clients may hold as long as
    /// the mount lives, so the count only grows, and nothing is refused until the last number is
    /// given (`TableError::Full`).
    pub(in crate::server::treefs) fn report_tree_numbers(&self) {
        let given = usize::try_from(self.table.given()).unwrap_or(usize::MAX);
        let most = usize::try_from(MOST_TREES).unwrap_or(usize::MAX);
        self.report_holder(Holder::TreeNumbers, (given, most), 0);
    }
}
