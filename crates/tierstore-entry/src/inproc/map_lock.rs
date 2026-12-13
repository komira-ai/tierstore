//! The lock of a store's map of entries ([`Map::lock`], [`Map::wait`]) and the look at the sizes
//! of an entry's files ([`Map::files_bytes`]), the steps whose cost the crate's tests count
//! (`cost.rs`): how many times an operation takes the lock, and whether it looks at files while it
//! holds it.

use std::path::Path;
use std::sync::{MutexGuard, PoisonError};

use super::closed;
use super::lock;
use super::store::{Entries, Map};

impl Map {
    /// The lock of the map of entries.
    pub(super) fn lock(&self) -> MutexGuard<'_, Entries> {
        #[cfg(test)]
        super::cost::count(|c| c.map_locks += 1);
        lock(&self.entries)
    }

    /// Waits on [`Map::closed`] with `entries`, the lock of the map, which the wait gives up and
    /// takes again.
    pub(super) fn wait<'a>(&self, entries: MutexGuard<'a, Entries>) -> MutexGuard<'a, Entries> {
        #[cfg(test)]
        super::cost::count(|c| c.map_locks += 1);
        self.closed
            .wait(entries)
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The bytes the files of the entry `stem` take on the volume ([`closed::files_bytes`]): a
    /// look at each file's size, which a test counts when it is made with the map locked, and
    /// before which it may run a step of its own ([`super::cost::at_look`]).
    pub(super) fn files_bytes(&self, stem: &Path) -> u64 {
        #[cfg(test)]
        super::cost::look(stem);
        #[cfg(test)]
        if self.entries.try_lock().is_err() {
            super::cost::count(|c| c.stats_under_map += 1);
        }
        closed::files_bytes(stem)
    }
}
