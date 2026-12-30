//! The closed entries of the in-process store: the bytes they take, and the count of those an
//! earlier process left (the module docs of `store.rs`: **Closed entries**).

use std::collections::BTreeSet;
use std::path::PathBuf;

use tierstore_journal::FileKind;

use super::super::{closed, lock};
use super::{ClosedEntries, Entries, InProcStore};

impl InProcStore {
    /// The bytes on the volume of the closed entries: those a let-go or a drop of this store
    /// closed, and those an earlier process left that [`Self::count_left`] counted, which are not
    /// opened again nor removed. Their files take the volume as an open entry's do, and no open of
    /// this store holds them: the evictor counts them against its target and removes them first
    /// ([`Self::remove_closed`]).
    #[must_use]
    pub fn closed_bytes(&self) -> u64 {
        self.map.lock().closed.bytes()
    }

    /// Counts closed the entries another process left in the store's directory: each entry whose
    /// data file no open file holds the lock of, that this store neither has open nor closed
    /// itself. They come first in the order of [`Self::remove_closed`], the least recently written
    /// first. A count again looks again at the entries counted so before: one another process has
    /// opened since (its data file locked) or removed since leaves the count, and one written since
    /// is counted by the bytes its files take now. The successor of an update calls it when it
    /// takes the write role, while the process it took over from still runs (what that one let go
    /// of at the hand-over is then unlocked), and the evictor when it takes the evictor lock. The
    /// directory is read, and each data file locked and let go, without the map of entries; the
    /// entries found are counted under it, so an entry opened meanwhile is not. One count runs at
    /// a time. What it counted that was not counted before.
    pub fn count_left(&self) -> ClosedEntries {
        let _counting = lock(&self.counting);
        let own = self.own();
        let found = closed::unlocked_in(&self.dir, &own);
        let mut map = self.map.lock();
        let own = Self::own_in(&map);
        let before: BTreeSet<PathBuf> = map.closed.left_stems().cloned().collect();
        let mut seen = BTreeSet::new();
        let mut counted = ClosedEntries::default();
        for (stem, written, bytes) in found.into_iter().filter(|(stem, _, _)| !own.contains(stem)) {
            if !before.contains(&stem) {
                counted.entries += 1;
                counted.bytes = counted.bytes.saturating_add(bytes);
            }
            map.closed.left(stem.clone(), written, bytes);
            seen.insert(stem);
        }
        // An entry being opened keeps its record: its open forgets it once it has made the entry,
        // and a failed open leaves it counted.
        for stem in before.difference(&seen) {
            if !map.opening.has_stem(stem) {
                map.closed.forget(stem);
            }
        }
        counted
    }

    /// The stems of the entries the store has open, is opening, or closed itself.
    fn own(&self) -> BTreeSet<PathBuf> {
        Self::own_in(&self.map.lock())
    }

    /// The stems of the entries `map` has open, is opening or closing, or counts closed by this
    /// store.
    fn own_in(map: &Entries) -> BTreeSet<PathBuf> {
        map.open
            .values()
            .map(|e| closed::stem_of(&e.path(FileKind::Data)))
            .chain(map.opening.stems().cloned())
            .chain(map.closing.values().cloned())
            .chain(map.closed.closed_stems().cloned())
            .collect()
    }
}
