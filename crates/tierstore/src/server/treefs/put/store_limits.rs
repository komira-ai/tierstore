//! The staged files and the committed names of the store, on a resource manager
//! (`tierstore-limits`) of the store's own, whose budgets are [`Resource::StagedFiles`] and
//! [`Resource::CommittedNames`]. Nothing is charged to it yet: the tests that follow say what
//! each charges.

use tierstore_limits::{Manager, Resource};

#[cfg(test)]
use super::store::StagedStore;

/// The bytes of memory one committed name is charged: 300, an estimate, inferred, not measured.
#[cfg(test)]
pub(super) const COMMITTED_NAME_BYTES: u64 = 300;

/// The manager of a store whose budgets are `staged` staged files and `committed` committed
/// names, each with where it was read.
pub(in crate::server) fn manager(staged: (u64, &str), committed: (u64, &str)) -> Manager {
    let manager = Manager::builder()
        .budget(Resource::StagedFiles, staged.0, staged.1)
        .budget(Resource::CommittedNames, committed.0, committed.1)
        .build();
    manager.adopt(Resource::StagedFiles);
    manager.adopt(Resource::CommittedNames);
    manager
}

/// The manager of the store of a process whose manager is `process`: no budget is read yet.
pub(in crate::server) fn for_process(_process: &Manager) -> Manager {
    manager((0, "unread"), (0, "unread"))
}

impl StagedStore {
    /// The manager's numbers of `resource`, for the tests.
    #[cfg(test)]
    pub(super) fn row(&self, resource: Resource) -> tierstore_limits::Row {
        self.limits.row(resource)
    }
}

#[cfg(test)]
#[path = "store_limits_tests.rs"]
mod tests;
