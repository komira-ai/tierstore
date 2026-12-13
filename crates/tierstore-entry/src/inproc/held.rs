//! What keeps a closed entry of an [`InProcStore`] on the volume: a hold of its pack. Two holds
//! name a pack that is not open:
//!
//! - a hold of groups taken while the pack is not open ([`EntryStore::hold_groups`]), kept by pack
//!   id ([`NamedHolds`]) and given to the entry when the pack is opened;
//! - a hold of whole packs by key, whatever their root ([`InProcStore::hold_packs`]): what a live
//!   placement of the node's tree store holds of the trees it places, until its lease ends
//!   ([`InProcStore::hold_packs_until`]) or until its holder ends ([`EntryStore::drop_holder`]).
//!
//! A removal of closed entries ([`InProcStore::remove_closed`]) keeps an entry either names, and
//! every entry while the holds are not known ([`InProcStore::await_holds`], until
//! [`InProcStore::holds_known`]): the holds are in memory only, so a process that starts knows
//! none until its tree store has read its placements. Each hold is looked up by its pack, so a
//! removal looks at the holds of the packs it passes, not at every hold.
//!
//! [`EntryStore::hold_groups`]: tierstore_fetch_api::entry::EntryStore::hold_groups
//! [`EntryStore::drop_holder`]: tierstore_fetch_api::entry::EntryStore::drop_holder
//! [`InProcStore`]: super::InProcStore
//! [`InProcStore::hold_packs`]: super::InProcStore::hold_packs
//! [`InProcStore::hold_packs_until`]: super::InProcStore::hold_packs_until
//! [`InProcStore::remove_closed`]: super::InProcStore::remove_closed
//! [`InProcStore::await_holds`]: super::InProcStore::await_holds
//! [`InProcStore::holds_known`]: super::InProcStore::holds_known

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use tierstore_fetch_api::clock::Clock;
use tierstore_fetch_api::holds::{NamedHolds, Released};
use tierstore_fetch_api::ids::{HolderId, PackId, PackKey};

/// The keys of the packs one holder holds whole, and when the hold ends.
#[derive(Debug)]
struct Whole {
    keys: BTreeSet<PackKey>,
    /// When the hold ends, in milliseconds on the store's clock of holds; none: when its holder
    /// ends.
    until: Option<u64>,
}

/// The holds of a store's packs that are not open, and whether they are known (see the module).
#[derive(Default)]
pub(super) struct Held {
    /// The holds of groups of the packs that are not open.
    pub(super) named: NamedHolds,
    /// The packs each holder holds whole.
    whole: BTreeMap<HolderId, Whole>,
    /// The holders of each key held whole.
    by_key: BTreeMap<PackKey, BTreeSet<HolderId>>,
    /// Whether the holds are not known yet: no closed entry is removed while they are not.
    unknown: bool,
    /// The clock the ends of the holds of whole packs are read on, once the holds are known.
    clock: Option<Arc<dyn Clock>>,
}

impl std::fmt::Debug for Held {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Held")
            .field("named", &self.named)
            .field("whole", &self.whole)
            .field("unknown", &self.unknown)
            .finish_non_exhaustive()
    }
}

impl Held {
    /// Holds the packs of `keys`, whatever their roots, for `holder` until `until` (none: until
    /// the holder ends), in place of what it held whole before; no key ends its hold.
    pub(super) fn hold_whole(
        &mut self,
        holder: HolderId,
        keys: BTreeSet<PackKey>,
        until: Option<u64>,
    ) {
        self.end_whole(holder);
        if keys.is_empty() {
            return;
        }
        for key in &keys {
            self.by_key.entry(key.clone()).or_default().insert(holder);
        }
        self.whole.insert(holder, Whole { keys, until });
    }

    /// Has the hold of whole packs of `holder`, if it has one, end at `until` (none: when the
    /// holder ends).
    pub(super) fn hold_until(&mut self, holder: HolderId, until: Option<u64>) {
        if let Some(whole) = self.whole.get_mut(&holder) {
            whole.until = until;
        }
    }

    /// Ends every hold of `holder` that names a pack not open: how many packs it held, and the
    /// bytes of the groups held by name whose last holder it was.
    pub(super) fn release(&mut self, holder: HolderId) -> (u32, u64) {
        let by_name = self.named.release(holder);
        let freed = by_name.iter().map(Released::bytes).sum::<u64>();
        // At most the packs held by name, far fewer than 2^32.
        let packs = u32::try_from(by_name.len()).unwrap_or(u32::MAX);
        (packs.saturating_add(self.end_whole(holder)), freed)
    }

    /// Ends the hold of whole packs of `holder`: how many packs it held.
    fn end_whole(&mut self, holder: HolderId) -> u32 {
        let Some(whole) = self.whole.remove(&holder) else {
            return 0;
        };
        for key in &whole.keys {
            let holders = self.by_key.entry(key.clone()).or_default();
            holders.remove(&holder);
            if holders.is_empty() {
                self.by_key.remove(key);
            }
        }
        // At most the packs of the node's trees.
        u32::try_from(whole.keys.len()).unwrap_or(u32::MAX)
    }

    /// Whether any hold names a pack that is not open: a removal reads the pack of a closed entry
    /// only then.
    pub(super) fn any(&self) -> bool {
        !self.named.is_empty() || !self.whole.is_empty()
    }

    /// Whether a hold keeps the closed entry of `pack`: a hold of a group of it, or a hold of its
    /// key that has not ended.
    pub(super) fn keeps(&self, pack: &PackId) -> bool {
        self.named.is_held(pack) || self.holds_key(&pack.key)
    }

    /// Whether a holder holds the packs of `key` whole and its hold has not ended: one with no
    /// end, or one whose end the clock of holds has not reached (with no clock yet, none has).
    fn holds_key(&self, key: &PackKey) -> bool {
        let Some(holders) = self.by_key.get(key) else {
            return false;
        };
        let now = self.clock.as_ref().map(|clock| clock.now_ms());
        holders
            .iter()
            .filter_map(|holder| self.whole.get(holder))
            .any(|whole| match (whole.until, now) {
                (Some(end), Some(now)) => now < end,
                _ => true,
            })
    }

    /// Whether the holds are not known yet.
    pub(super) fn unknown(&self) -> bool {
        self.unknown
    }

    /// The holds are not known from now on.
    pub(super) fn wait(&mut self) {
        self.unknown = true;
    }

    /// The holds are known from now on, the ends of the holds of whole packs read on `clock`.
    pub(super) fn known(&mut self, clock: Arc<dyn Clock>) {
        self.unknown = false;
        self.clock = Some(clock);
    }
}
