//! The holds of whole packs of the in-process store ([`InProcStore::hold_packs`]) and its removal
//! of closed entries, which keeps the entries of the packs a hold names (the module docs of
//! `store.rs`: **Closed entries** and **Holds**).

use std::collections::BTreeSet;
use std::sync::Arc;

use tierstore_fetch_api::clock::Clock;
use tierstore_fetch_api::ids::{HolderId, PackKey};

use super::super::closed;
#[cfg(test)]
use super::super::fold_hooks::Step;
use super::{ClosedEntries, InProcStore};

impl InProcStore {
    /// Holds the packs of `keys`, whatever their roots, for `holder`, in place of the packs it
    /// held so before (no key ends that hold): a closed entry of one of them is kept on the volume
    /// ([`Self::remove_closed`]) until `until_ms` on the clock [`Self::holds_known`] gives (none:
    /// until the holder ends, [`EntryStore::drop_holder`]). What a live placement of the node's
    /// tree store holds: the packs its trees are read from.
    ///
    /// [`EntryStore::drop_holder`]: tierstore_fetch_api::entry::EntryStore::drop_holder
    pub fn hold_packs(&self, holder: HolderId, keys: BTreeSet<PackKey>, until_ms: Option<u64>) {
        self.map.lock().held.hold_whole(holder, keys, until_ms);
    }

    /// Has the hold of whole packs of `holder` ([`Self::hold_packs`]), if it has one, end at
    /// `until_ms` (none: when the holder ends): a placement whose lease was renewed, or that a
    /// mount or a read holds past it.
    pub fn hold_packs_until(&self, holder: HolderId, until_ms: Option<u64>) {
        self.map.lock().held.hold_until(holder, until_ms);
    }

    /// Says the holds are not known (the node's tree store has not read its placements yet, or is
    /// gone): from now on, until [`Self::holds_known`], a removal of closed entries removes none.
    pub fn await_holds(&self) {
        self.map.lock().held.wait();
    }

    /// Says the holds are known, and that the ends of the holds of whole packs are read on
    /// `clock` ([`Self::hold_packs`]): a removal of closed entries removes again what no hold
    /// keeps. A store never told [`Self::await_holds`] knows its holds from the start.
    pub fn holds_known(&self, clock: Arc<dyn Clock>) {
        self.map.lock().held.known(clock);
    }

    /// Removes closed entries, the first of the order first (those an earlier process left, the
    /// least recently written first, then those this store closed, in the order it closed them),
    /// until their files took at least `excess` bytes or none is left: what it removed, each entry
    /// by the bytes it was counted with or those its files take now, whichever is more. Each is
    /// removed under the map of entries, its data file locked (so an open of its pack, here or in
    /// another process, comes before the removal or after it, and makes the entry anew), with its
    /// journal and snapshot. An entry another process has open now (the instance an update hands
    /// the node to, or the one it took it from) is kept, and stays counted: its files take the
    /// volume still. So is one whose data file cannot be opened or whose files cannot all be
    /// unlinked, and one an open of this store is making (`store_open.rs`); one whose data file is
    /// gone already is removed. And so is the entry of a pack a hold names (module docs), by the
    /// pack its snapshot holds, read out of the map's lock once for as long as the entry is counted
    /// (one whose snapshot cannot be read is removed: an open of it starts it empty), and every
    /// entry while the holds are not known ([`Self::await_holds`]). The holds are looked at under
    /// the map, which every hold is taken under, as the entry is removed; the pack is read only
    /// while a hold names a pack not open.
    pub fn remove_closed(&self, excess: u64) -> ClosedEntries {
        let mut removed = ClosedEntries::default();
        let mut cursor = None;
        while removed.bytes < excess {
            let mut map = self.map.lock();
            if map.held.unknown() {
                break;
            }
            let Some((place, bytes)) = map.closed.after(cursor.as_ref()) else {
                break;
            };
            let mut pack = map.closed.pack(&place.1).cloned();
            if pack.is_none() && map.held.any() {
                // Out of the map's lock: a read of the snapshot is file work. An open of the pack
                // meanwhile takes the entry out of the count, and the removal passes it over.
                drop(map);
                #[cfg(test)]
                self.hooks.saw(Step::ReadsPack(place.1.clone()));
                pack = closed::pack_of(&place.1);
                map = self.map.lock();
                if !map.closed.counts(&place.1) {
                    cursor = Some(place);
                    continue;
                }
                if let Some(pack) = &pack {
                    map.closed.remember(&place.1, pack.clone());
                }
                if map.held.unknown() {
                    break;
                }
            }
            // The files of an entry being opened are its open's (`store_open.rs`).
            if !map.opening.has_stem(&place.1) && !pack.is_some_and(|pack| map.held.keeps(&pack)) {
                // Its files may have grown since it was counted (another process opened it
                // meanwhile).
                let freed = bytes.max(self.map.files_bytes(&place.1));
                if closed::remove_files(&place.1) {
                    map.closed.forget(&place.1);
                    removed.entries += 1;
                    removed.bytes = removed.bytes.saturating_add(freed);
                }
            }
            cursor = Some(place);
        }
        removed
    }
}
