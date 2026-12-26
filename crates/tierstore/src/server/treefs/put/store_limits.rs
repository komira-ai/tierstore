//! The staged files and the committed names of the store, on a resource manager
//! (`tierstore-limits`) of the store's own, whose budgets are [`Resource::StagedFiles`] and
//! [`Resource::CommittedNames`]. It carries too the budget of [`Resource::PutDirs`], which the
//! put directory over the store takes for its own manager of directories (`limits.rs`); it
//! charges nothing of it.
//!
//! - **Staged files.** Each holds a fixed lease of one staged file (never on the manager's list:
//!   a staged file is never let go of, only its commit, its unlink or the stage TTL ends it), kept
//!   in its body, so that the take of the file out of the table releases it with atomics alone. A
//!   create charges it with no lock of the store held, after its first checks and before its
//!   number is taken and its file or journal line made ([`Manager::try_reserve`], which takes no
//!   lock and runs no callback), and a create refused after it lets the lease go; at
//!   the budget it is refused with [`PutError::Budget`] (`EDQUOT`), whose text names the budget,
//!   what is held and what was needed. A start charges every staged file it opens again, whatever
//!   the budget (the files exist), and says so when they are more than it. A handle a successor
//!   adopts is a handle of a file already charged, and charges nothing.
//! - **Committed names.** They are one item of the manager's list, whose lease is charged one
//!   committed name and [`COMMITTED_NAME_BYTES`] of memory for each name of the table's
//!   `committed_order`, stamped with the start of the store: the manager's kind of them,
//!   asked to let go, takes the lock `table` itself and lets go of the oldest names of that order
//!   (there is no lease per name and no second order). A commit's finish tries to reserve its
//!   name with the lock `table` held; over the budget, it drops the lock (the kind takes it, so
//!   room cannot be made under it), has the manager make room ([`Manager::make_room`]: the oldest
//!   names, those that take the table over the budget and [`INLINE_BATCH`] more, never below the
//!   low mark), takes the lock again and tries once more. A commit is never refused: if no name
//!   could go, its name is kept over the budget, and said. The sweep lets go of the oldest names
//!   from above [`HIGH_PERMILLE`](tierstore_limits::HIGH_PERMILLE) of the budget down to
//!   [`LOW_PERMILLE`]; a name past the committed TTL is removed by the sweep as before, which
//!   releases the same charge.

use std::any::Any;
use std::cell::Cell;
use std::sync::{Arc, Mutex, Weak};

use tierstore_limits::{
    Charge, INLINE_BATCH, ItemRef, Kind, LOW_PERMILLE, Lease, LetGo, Manager, Over, Reservation,
    Resource, Why,
};

use super::bounds::MOST_STAGED;
use super::error::PutError;
use super::journal::Record;
use super::store::{StagedStore, Table};
use crate::server::treefs::locked;

// The bytes of memory one committed name is charged: its entry, its name in the map of names and
// its place in the order of the committed names, as a test measured them; the bound of the
// committed names is derived with it (`server/limits_tables.rs`).
pub(super) use crate::server::runtime::limits::tables::COMMITTED_NAME_BYTES;

/// The carve-out of the descriptors the process makes for the staged files
/// (`server/limits.rs`).
const STAGED_CARVE: &str = "staged_files";

thread_local! {
    /// Whether the room-making on this thread (the manager asks the kind on the thread that makes
    /// room) is a commit's at the bound, so that the kind lets go of a few names rather than down
    /// to the low mark.
    static AT_BOUND: Cell<bool> = const { Cell::new(false) };
}

/// The charge of one staged file.
fn one_staged() -> Charge {
    Charge::of(Resource::StagedFiles, 1)
}

/// The charge of `n` committed names.
fn names(n: u64) -> Charge {
    Charge::of(Resource::CommittedNames, n)
        .and(Resource::Memory, n.saturating_mul(COMMITTED_NAME_BYTES))
}

/// `thousandths` thousandths of `n`, rounded down.
fn permille(n: u64, thousandths: u32) -> u64 {
    u64::try_from(u128::from(n) * u128::from(thousandths) / 1000).unwrap_or(u64::MAX)
}

/// The manager of a store whose budgets are `staged` staged files, `committed` committed names
/// and `dirs` directories of the put directory over it, each with where it was read.
pub(in crate::server) fn manager(
    staged: (u64, &str),
    committed: (u64, &str),
    dirs: (u64, &str),
) -> Manager {
    let manager = Manager::builder()
        .budget(Resource::StagedFiles, staged.0, staged.1)
        .budget(Resource::CommittedNames, committed.0, committed.1)
        .budget(Resource::PutDirs, dirs.0, dirs.1)
        .build();
    manager.adopt(Resource::StagedFiles);
    manager.adopt(Resource::CommittedNames);
    manager
}

/// The manager of the store of a process whose manager is `process`: as many staged files as the
/// process carved descriptors out for (the lower of [`MOST_STAGED`] and an eighth of its
/// descriptors, `server/limits.rs`), or [`MOST_STAGED`] when it carved none, and the bounds of
/// the committed names and of the put directory's directories the process derived at start
/// (`server/limits_tables.rs`), each with its source.
pub(in crate::server) fn for_process(process: &Manager) -> Manager {
    let carved = process
        .snapshot()
        .carves
        .into_iter()
        .find(|&(resource, user, _)| (resource, user) == (Resource::Descriptors, STAGED_CARVE))
        .map(|(_, _, n)| n);
    let staged = carved.map_or((MOST_STAGED as u64, "MOST_STAGED"), |n| {
        (n, "the descriptors carved out for staged files")
    });
    let committed = process.row(Resource::CommittedNames);
    let dirs = process.row(Resource::PutDirs);
    manager(
        staged,
        (committed.budget, committed.source.as_str()),
        (dirs.budget, dirs.source.as_str()),
    )
}

/// The table of a store whose manager is `limits`, made by `table` with the lease of its
/// committed names: the one item of the manager's list that stands for them, last used at `now`.
pub(super) fn new_table(
    limits: &Manager,
    now: u64,
    table: impl FnOnce(Lease) -> Table,
) -> Arc<Mutex<Table>> {
    let kind = limits.register_kind(Arc::new(Names));
    Arc::new_cyclic(|weak: &Weak<Mutex<Table>>| {
        let handle: Weak<dyn Any + Send + Sync> = weak.clone();
        Mutex::new(table(limits.register(kind, handle, Charge::EMPTY, now)))
    })
}

/// The fixed lease of a staged file a start opens again, charged whatever the budget.
pub(super) fn reopened(limits: &Manager) -> Lease {
    limits.fixed(one_staged())
}

/// Says so when the staged files a start opened again are more than the budget: each is kept, and
/// a create is refused until they are fewer.
pub(super) fn say_if_over(limits: &Manager) {
    let row = limits.row(Resource::StagedFiles);
    if row.held > row.budget {
        tracing::warn!(
            "tierstore fs: the put directory opened {} staged files again, over its budget of {} \
             ({}): each is kept, and a create is refused until they are fewer",
            row.held,
            row.budget,
            row.source
        );
    }
}

impl StagedStore {
    /// The lease of one new staged file, charged within the budget; it takes no lock of the store.
    ///
    /// # Errors
    /// [`PutError::Budget`]: the store holds its budget of staged files.
    pub(super) fn charge_staged(&self) -> Result<Lease, PutError> {
        self.limits
            .try_reserve(&one_staged())
            .map(Reservation::into_fixed)
            .map_err(|over| PutError::Budget(over.refusal(Why::Full)))
    }

    /// Reserves one committed name within the budget, with the lock `table` held.
    pub(super) fn reserve_name(&self) -> Result<Reservation, Over> {
        self.limits.try_reserve(&names(1))
    }

    /// Makes room for one committed name at the bound, with no lock of the store held (the
    /// manager's kind of the committed names takes the lock `table`).
    pub(super) fn make_room_for_name(&self) {
        AT_BOUND.with(|at| at.set(true));
        let _ = self.limits.make_room(&names(1));
        AT_BOUND.with(|at| at.set(false));
        #[cfg(test)]
        {
            let hook = locked(&self.while_making_room).clone();
            let _ = hook.map(|hook| hook());
        }
    }

    /// The manager's sweep, with no lock of the store held: the oldest committed names from
    /// above the high mark down to the low mark. Gives how many it let go of.
    pub(super) fn trim_names(&self) -> u64 {
        self.limits
            .sweep()
            .freed
            .into_iter()
            .filter(|&(resource, _)| resource == Resource::CommittedNames)
            .map(|(_, freed)| freed)
            .sum()
    }

    /// The manager's numbers of `resource`, for the tests.
    #[cfg(test)]
    pub(super) fn row(&self, resource: Resource) -> tierstore_limits::Row {
        self.limits.row(resource)
    }
}

impl Table {
    /// Charges the lease of the committed names for what `committed_order` holds. The lease is
    /// not touched: it is the one item of the committed names on the list, so a later stamp would
    /// order it against nothing, and moving the item a scan last stopped at would end the next
    /// scan before it met the item again.
    pub(super) fn charge_names(&mut self) {
        let held = names(self.committed_order.len() as u64);
        for resource in [Resource::CommittedNames, Resource::Memory] {
            self.committed_lease.resize(resource, held.get(resource));
        }
    }

    /// Lets go of the oldest committed names, each journaled as removed and counted as evicted:
    /// at the bound (`at_bound`), those that take the table over its budget for one more and
    /// [`INLINE_BATCH`] more, at least one, never below the low mark; else, for the sweep, down
    /// to the low mark.
    fn let_go_names(&mut self, at_bound: bool) {
        let budget = self.limits.row(Resource::CommittedNames).budget;
        let held = self.committed_order.len() as u64;
        let above_low = held.saturating_sub(permille(budget, LOW_PERMILLE));
        let n = if at_bound {
            let over = held.saturating_add(1 + INLINE_BATCH as u64);
            over.saturating_sub(budget).min(above_low).max(1)
        } else {
            above_low
        };
        let oldest: Vec<u64> = self
            .committed_order
            .iter()
            .take(usize::try_from(n).unwrap_or(usize::MAX))
            .map(|&(_, id)| id)
            .collect();
        self.committed_evicted += oldest.len() as u64;
        for id in oldest {
            let _ = self.take(id);
            self.note(&Record::Remove { id });
        }
    }
}

/// The store, as the manager's kind of its committed names: one item, the table.
struct Names;

impl Kind for Names {
    fn in_use(&self, _: &ItemRef, _: Resource) -> bool {
        false
    }

    fn let_go(&self, items: &[ItemRef], _: Resource) -> Vec<LetGo> {
        let at_bound = AT_BOUND.with(Cell::get);
        for table in items.iter().filter_map(ItemRef::get::<Mutex<Table>>) {
            locked(&table).let_go_names(at_bound);
        }
        // The item stays: the table, holding fewer names.
        vec![LetGo::Kept; items.len()]
    }

    fn census(&self, _: Resource) -> Charge {
        Charge::EMPTY
    }

    fn max_per_pass(&self) -> usize {
        1
    }
}

#[cfg(test)]
#[path = "store_limits_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "store_limits_cost_tests.rs"]
mod cost_tests;
