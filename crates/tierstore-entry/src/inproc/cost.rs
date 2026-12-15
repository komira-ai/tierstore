//! What the crate's tests count of the costly steps of the in-process store, on the thread that
//! takes them (each test runs on a thread of its own, so no test sees another's counts): the
//! acquisitions of the lock of a store's map of entries, the looks at the sizes of an entry's files
//! made while that lock is held, the folds of an entry's journal, the calls of an entry that make
//! something durable, and the packs a measure of the held bytes on disk looks at. A test reads the
//! counts before and after the step it measures ([`Costs::since`]), and may run a step of its own
//! at each look at an entry's files ([`at_look`]). Built only into the tests: nothing is counted
//! in a build of the crate.

use std::cell::{Cell, RefCell};
use std::path::Path;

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
    /// Packs a measure of what of the holds is on disk looked at (`store_charged.rs`): each open
    /// entry and each pack held by name it read the held bytes of.
    pub(crate) measured: u64,
}

impl Costs {
    /// No count.
    const ZERO: Costs = Costs {
        map_locks: 0,
        stats_under_map: 0,
        folds: 0,
        syncs: 0,
        measured: 0,
    };

    /// What was counted since `before`, the counts of the same thread then.
    pub(crate) fn since(self, before: Costs) -> Costs {
        Costs {
            map_locks: self.map_locks - before.map_locks,
            stats_under_map: self.stats_under_map - before.stats_under_map,
            folds: self.folds - before.folds,
            syncs: self.syncs - before.syncs,
            measured: self.measured - before.measured,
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

/// A step a test runs at a look at the sizes of an entry's files, given the entry's stem.
type Look = Box<dyn Fn(&Path)>;

thread_local! {
    static AT_LOOK: RefCell<Option<Look>> = const { RefCell::new(None) };
}

/// Runs `step` on this thread at each look at the sizes of an entry's files made through the
/// map of entries ([`Map::files_bytes`](super::store::Map)), before the look.
pub(crate) fn at_look(step: impl Fn(&Path) + 'static) {
    AT_LOOK.with(|cell| *cell.borrow_mut() = Some(Box::new(step)));
}

/// Runs this thread's step of [`at_look`], if one is set, for the entry `stem`. The step is taken
/// out while it runs, so a look the step makes runs no step.
pub(crate) fn look(stem: &Path) {
    if let Some(step) = AT_LOOK.with(RefCell::take) {
        step(stem);
        AT_LOOK.with(|cell| *cell.borrow_mut() = Some(step));
    }
}
