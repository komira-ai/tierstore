//! The charge of the holds of groups of the in-process store (section 5a.4 of
//! `docs/design/resource-budgets.md`): every group a holder holds, open or by name, is charged on
//! the store's manager as what is in use of `cache_disk`, at its size
//! ([`group_bytes`](tierstore_fetch_api::holds::group_bytes)), once
//! however many holders hold it. The charge is one reservation, the store's ledger, which grows
//! when a hold holds a group no holder held and shrinks when the last holder of a group ends.
//!
//! The ledger's lock is the turn of the holds: a hold takes it before the map of entries, and so
//! does a holder's end, so that which groups are new to a hold is worked out and held in one step
//! against every other change of the holds (the lock order is the ledger, the map of entries, an
//! entry, the manager).
//!
//! What each holder holds is read under the same turn ([`InProcStore::held_now`]), so that the list
//! of holders an operator reads and the charge it sums to are of one moment. That read walks every
//! open entry with both locks held; so the bytes counted to each holder are also kept in the ledger
//! as the holds change ([`Ledger`]), and read from it alone ([`InProcStore::held_bytes_by_holder`]),
//! which is what a scrape of `/metricz` reads. A hold, and a holder's end, reads what each holder
//! holds of the packs it changes before and after the change, and moves the difference.

use std::collections::{BTreeMap, BTreeSet};

use tierstore_fetch_api::entry::{Entry, EntryError, EntrySpec};
use tierstore_fetch_api::holds::{HeldBy, check_groups, groups_bytes};
use tierstore_fetch_api::ids::{HolderId, PackId};
use tierstore_limits::{Charge, Reservation, Resource, Why};

use super::super::{InProcEntry, lock};
use super::{Entries, InProcStore};

/// One pack of a tree's hold: the entry asked for and the groups of it to hold.
pub type PackHold = (EntrySpec, Vec<u32>);

/// What each holder holds, by holder, as [`HeldNow::by_holder`] has it.
type ByHolder = BTreeMap<HolderId, HeldBy>;

/// The turn of the holds: the charge of the held groups, and the bytes counted to each holder,
/// changed together under its lock.
#[derive(Debug, Default)]
pub(super) struct Ledger {
    /// The charge of the held groups on the store's manager; none before the first hold charges.
    pub(super) held: Option<Reservation>,
    /// The bytes counted to each holder: each held group once, to the holder of the lowest id
    /// that holds it ([`HeldBy::bytes`]), a holder with none left out. They sum to `held`'s
    /// charge of `cache_disk` but after [`InProcStore::with_limits`], which drops the charge and
    /// keeps the holds (and these bytes) as they are.
    counted: BTreeMap<HolderId, u64>,
}

impl Ledger {
    /// Moves the bytes counted to each holder by a change of the holds of some packs: `before`
    /// and `after` are what each holder holds of those packs, read before and after the change.
    /// Each group is counted within its pack, so the packs the change did not touch count the
    /// same as they did.
    pub(super) fn shift(&mut self, before: &ByHolder, after: &ByHolder) {
        for (holder, held) in before {
            if let Some(counted) = self.counted.get_mut(holder) {
                *counted = counted.saturating_sub(held.bytes);
            }
        }
        for (holder, held) in after {
            let counted = self.counted.entry(*holder).or_default();
            *counted = counted.saturating_add(held.bytes);
        }
        self.counted.retain(|_, counted| *counted > 0);
    }

    /// Releases from the charge the bytes of the groups no holder holds since a holder's end.
    pub(super) fn release(&mut self, bytes: u64) {
        if let Some(held) = self.held.as_mut() {
            held.refund(&Charge::of(Resource::CacheDisk, bytes));
        }
    }
}

/// What each holder holds of `packs`, each read where its holds are: in its entry if the pack is
/// open, else by name.
fn held_by_packs<'a>(map: &Entries, packs: impl IntoIterator<Item = &'a PackId>) -> ByHolder {
    let mut by = BTreeMap::new();
    for pack in packs.into_iter().collect::<BTreeSet<_>>() {
        match map.open.get(pack) {
            Some(entry) => entry.held_by(&mut by),
            None => map.held.named.held_by_of(pack, &mut by),
        }
    }
    by
}

/// What each holder holds by name of `packs`: of a pack that is open, nothing (its holds are its
/// entry's, which a holder's end reads one by one).
pub(super) fn held_by_name<'a>(
    map: &Entries,
    packs: impl IntoIterator<Item = &'a PackId>,
) -> ByHolder {
    let mut by = BTreeMap::new();
    for pack in packs.into_iter().collect::<BTreeSet<_>>() {
        map.held.named.held_by_of(pack, &mut by);
    }
    by
}

/// What each holder holds of the entry `entry` alone.
pub(super) fn held_by_entry(entry: &InProcEntry) -> ByHolder {
    let mut by = BTreeMap::new();
    entry.held_by(&mut by);
    by
}

/// What each holder holds now, and what the store charges for the holds, read at one moment
/// ([`InProcStore::held_now`]): the bytes counted to the holders sum to `in_use`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HeldNow {
    /// Each holder that holds a group, open or by name, and what it holds: each group counted to
    /// the holder of the lowest id that holds it ([`HeldBy`]).
    pub by_holder: BTreeMap<HolderId, HeldBy>,
    /// What the store charges for its holds (on `cache_disk`), as [`InProcStore::held_bytes`].
    pub in_use: u64,
}

impl InProcStore {
    /// The bytes that holding `packs` would charge now: the groups of each that no holder holds,
    /// at their sizes. An estimate for an admission that charges the hold before it takes it
    /// ([`InProcStore::hold_tree`] charges what is new when it holds). A pack named twice is
    /// counted once, with the groups of both.
    pub fn unheld_bytes(&self, packs: &[PackHold]) -> u64 {
        let map = self.map.lock();
        merged(packs).iter().fold(0u64, |sum, (spec, groups)| {
            sum.saturating_add(groups_bytes(spec.size, &unheld(&map, spec, groups)))
        })
    }

    /// Holds the groups of each of `packs` for `holder`, all or none, and charges the groups no
    /// holder held before, at their sizes, from `paid` (what an admission charged for them, on
    /// the store's manager; an empty reservation pays nothing), and what `paid` lacks from the
    /// store's manager within the admission limit of `cache_disk`. What is left of `paid` is
    /// given back. A group shared with another holder is charged once, by the first hold.
    ///
    /// # Errors
    ///
    /// [`EntryError::SizeMismatch`] and the errors of [`check_groups`] for a pack whose holds are
    /// refused, and [`EntryError::Budget`] (naming the first pack) when what `paid` lacks does
    /// not fit: nothing is held then, and `paid` is dropped (released).
    pub fn hold_tree(
        &self,
        holder: HolderId,
        packs: &[PackHold],
        paid: Reservation,
    ) -> Result<Reservation, EntryError> {
        self.hold_charged(holder, packs, paid).map(|(left, _)| left)
    }

    /// [`EntryStore::hold_groups`](tierstore_fetch_api::entry::EntryStore::hold_groups) of the
    /// store: a hold of one pack's groups, charged as [`InProcStore::hold_tree`] charges it with
    /// nothing paid. How many groups no holder held before.
    pub(super) fn hold_groups_charged(
        &self,
        holder: HolderId,
        spec: EntrySpec,
        groups: Vec<u32>,
    ) -> Result<u32, EntryError> {
        let nothing = self.limits.manager.0.empty_reservation();
        self.hold_charged(holder, &[(spec, groups)], nothing)
            .map(|(_, new)| new)
    }

    /// [`InProcStore::hold_tree`], and how many groups no holder held before.
    fn hold_charged(
        &self,
        holder: HolderId,
        packs: &[PackHold],
        mut paid: Reservation,
    ) -> Result<(Reservation, u32), EntryError> {
        let packs = merged(packs);
        let Some((first, _)) = packs.first() else {
            return Ok((paid, 0));
        };
        let mut ledger = lock(&self.charged);
        let mut map = self.map.lock();
        let mut new = 0u64;
        for (at, (spec, groups)) in packs.iter().enumerate() {
            // `merged` puts a pack named at two sizes side by side.
            if let Some((before, _)) = at.checked_sub(1).and_then(|b| packs.get(b))
                && before.pack == spec.pack
            {
                return Err(EntryError::SizeMismatch {
                    pack: spec.pack.clone(),
                    size: spec.size,
                    existing: before.size,
                });
            }
            check(&map, spec, groups)?;
            new = new.saturating_add(groups_bytes(spec.size, &unheld(&map, spec, groups)));
        }
        let manager = &self.limits.manager.0;
        let mut charge = manager.empty_reservation();
        // What `paid` holds of the disk, unless it is of another manager: then it pays nothing
        // and is released as it is dropped here.
        let _of_another = charge.absorb(paid.take(Resource::CacheDisk));
        let have = charge.charge().get(Resource::CacheDisk);
        charge.refund(&Charge::of(Resource::CacheDisk, have.saturating_sub(new)));
        let lacking = Charge::of(Resource::CacheDisk, new.saturating_sub(have));
        let more = manager
            .try_reserve(&lacking)
            .map_err(|over| budget(first, over))?;
        // Both of the store's manager.
        let _same = charge.absorb(more);
        let touched = packs.iter().map(|(spec, _)| &spec.pack);
        let before = held_by_packs(&map, touched.clone());
        let new_groups = packs.iter().fold(0u32, |n, (spec, groups)| {
            n.saturating_add(hold(&mut map, holder, spec, groups))
        });
        ledger.shift(&before, &held_by_packs(&map, touched));
        match ledger.held.as_mut() {
            // Both of the store's manager: the ledger is dropped when the manager is replaced.
            Some(held) => {
                let _same = held.absorb(charge);
            }
            None => ledger.held = Some(charge),
        }
        Ok((paid, new_groups))
    }

    /// What each holder holds now, of the open entries and by name, and what the store charges for
    /// the holds, read under the turn of the holds so that no hold or end comes between them.
    #[must_use]
    pub fn held_now(&self) -> HeldNow {
        let ledger = lock(&self.charged);
        let map = self.map.lock();
        let mut by_holder = BTreeMap::new();
        map.held.named.held_by(&mut by_holder);
        for entry in map.open.values() {
            entry.held_by(&mut by_holder);
        }
        HeldNow {
            by_holder,
            in_use: charged_of(ledger.held.as_ref()),
        }
    }

    /// The bytes counted to each holder now, as [`InProcStore::held_now`] counts them (each held
    /// group once, to the holder of the lowest id that holds it: [`HeldBy::bytes`]), a holder with
    /// none left out. They are kept in the ledger as the holds change (module docs), so this takes
    /// the ledger's lock alone, for a copy of one number per holder: no lock of the map of entries
    /// and no walk of them, however many are open.
    #[must_use]
    pub fn held_bytes_by_holder(&self) -> BTreeMap<HolderId, u64> {
        lock(&self.charged).counted.clone()
    }

    /// What the store charges for its holds now (on `cache_disk`).
    #[must_use]
    pub fn held_bytes(&self) -> u64 {
        charged_of(lock(&self.charged).held.as_ref())
    }
}

/// What the ledger `ledger` charges (on `cache_disk`).
fn charged_of(ledger: Option<&Reservation>) -> u64 {
    ledger.map_or(0, |held| held.charge().get(Resource::CacheDisk))
}

/// `packs` with each pack once, its groups those of every time it is named, each once: a tree
/// that names a pack twice charges its groups once. A pack named at two sizes is kept twice, and
/// its second size refused when it is checked.
fn merged(packs: &[PackHold]) -> Vec<PackHold> {
    let mut by_pack: BTreeMap<(&PackId, u64), BTreeSet<u32>> = BTreeMap::new();
    for (spec, groups) in packs {
        by_pack
            .entry((&spec.pack, spec.size))
            .or_default()
            .extend(groups.iter().copied());
    }
    by_pack
        .into_iter()
        .map(|((pack, size), groups)| {
            let spec = EntrySpec {
                pack: pack.clone(),
                size,
            };
            (spec, groups.into_iter().collect())
        })
        .collect()
}

/// The refusal of a hold of the tree whose first pack is `first`, for want of `over`.
fn budget(first: &EntrySpec, over: tierstore_limits::Over) -> EntryError {
    EntryError::Budget {
        pack: first.pack.clone(),
        refusal: Box::new(over.refusal(Why::Full)),
    }
}

/// Checks that the groups of `spec` may be held: the pack's size is the one it is open or held
/// at, and each group is one of the pack's.
fn check(map: &Entries, spec: &EntrySpec, groups: &[u32]) -> Result<(), EntryError> {
    match map.open.get(&spec.pack) {
        Some(entry) if entry.size() != spec.size => Err(EntryError::SizeMismatch {
            pack: spec.pack.clone(),
            size: spec.size,
            existing: entry.size(),
        }),
        Some(_) => check_groups(&spec.pack, spec.size, groups),
        None => {
            map.held.named.check(&spec.pack, spec.size)?;
            check_groups(&spec.pack, spec.size, groups)
        }
    }
}

/// Which of `groups` of `spec` no holder holds now, open or by name.
fn unheld(map: &Entries, spec: &EntrySpec, groups: &[u32]) -> Vec<u32> {
    match map.open.get(&spec.pack) {
        Some(entry) => entry.unheld(groups),
        None => map.held.named.unheld(&spec.pack, groups),
    }
}

/// Holds `groups` of `spec`, checked, for `holder`: in its entry if the pack is open, else by name.
/// How many groups no holder held before.
pub(super) fn hold(map: &mut Entries, holder: HolderId, spec: &EntrySpec, groups: &[u32]) -> u32 {
    let Entries { open, held, .. } = map;
    match open.get(&spec.pack) {
        Some(entry) => entry.hold_groups(holder, groups),
        // Checked under the same lock: the pack is not held at another size.
        None => held
            .named
            .hold(holder, &spec.pack, spec.size, groups)
            .unwrap_or(0),
    }
}
