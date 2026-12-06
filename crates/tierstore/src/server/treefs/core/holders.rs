//! What the core tells the node of the holders it bounds by a count: the connections of the
//! control socket, the trees in memory that nothing holds and the commits of renames that run
//! (`local_cache/fs_holders.rs`).

use crate::server::local_cache::fs_holders::{Holder, HolderReport};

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
