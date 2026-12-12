//! What the crate's tests count of the costly steps of the in-process store, on the thread that
//! takes them (each test runs on a thread of its own, so no test sees another's counts): the
//! acquisitions of the lock of a store's map of entries, the looks at the sizes of an entry's files
//! made while that lock is held, the folds of an entry's journal, and the calls of an entry that
//! make something durable. A test reads the counts before and after the step it measures
//! ([`Costs::since`]). Built only into the tests: nothing is counted in a build of the crate.

use std::cell::Cell;

/// The counts of one thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Costs {
    /// Acquisitions of the lock of a map of entries ([`Map::lock`](super::store::Map)), a wait on
    /// its condition included: the wait takes the lock again.
    pub(crate) map_locks: u64,
    /// Looks at the sizes of an entry's files made while the map of entries was locked.
    pub(crate) stats_under_map: u64,
    /// Folds of an entry's journal at its close ([`InProcEntry::close`](super::InProcEntry::close)).
    pub(crate) folds: u64,
    /// Calls of an entry that make something durable: a fold, a commit of a batch, the record of
    /// a punch, and an open's directory syncs and journal open (each of which syncs).
    pub(crate) syncs: u64,
}

impl Costs {
    /// No count.
    const ZERO: Costs = Costs {
        map_locks: 0,
        stats_under_map: 0,
        folds: 0,
        syncs: 0,
    };

    /// What was counted since `before`, the counts of the same thread then.
    pub(crate) fn since(self, before: Costs) -> Costs {
        Costs {
            map_locks: self.map_locks - before.map_locks,
            stats_under_map: self.stats_under_map - before.stats_under_map,
            folds: self.folds - before.folds,
            syncs: self.syncs - before.syncs,
        }
    }
}

thread_local! {
    static COSTS: Cell<Costs> = const { Cell::new(Costs::ZERO) };
}

/// The counts of this thread so far.
pub(crate) fn costs() -> Costs {
    COSTS.with(Cell::get)
}

/// Counts one step on this thread: `step` adds it to the counts.
pub(crate) fn count(step: impl FnOnce(&mut Costs)) {
    COSTS.with(|cell| {
        let mut now = cell.get();
        step(&mut now);
        cell.set(now);
    });
}
