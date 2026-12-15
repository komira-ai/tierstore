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
//!
//! **Counted once.** A held group whose cells are on disk is charged twice on `cache_disk`: as the
//! cells of its entry (or the files of its closed entry) and as its hold. So the store measures
//! what of its holds is on disk already ([`present`]) and says it to the manager
//! ([`Manager::set_held_present`]), which takes it off what the account holds: the account holds
//! what is on disk plus the held groups not present yet, and never less than the holds in use.
//! The measure is made under the map of entries whenever the holds change (a hold, after its
//! charge; a holder's end, before the ledger gives its bytes back; the open of a pack held by
//! name), so that what the account holds may read more than what is on disk plus the held groups
//! not present for a moment, never less (a release that found it under the low mark would end
//! the sweep's mark of a pass left above it), and when the evictor asks for it
//! ([`InProcStore::measure_held`]: at each of its passes, before the sweep, and before the room
//! a writer asks); a fill between two measures adds its cell to what is held until the next one.
//! The evictor's own let-go reads the last measure ([`InProcStore::held_missing`]) and makes
//! none, so what the account holds moves within a sweep only by what is let go of. Each measure
//! looks at the cells of the held groups of every open entry and at the holds by name, under the
//! map's lock.
//!
//! [`Manager::set_held_present`]: tierstore_limits::Manager::set_held_present

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::Ordering;

use tierstore_fetch_api::entry::{Entry, EntryError, EntrySpec};
use tierstore_fetch_api::holds::{HeldBy, check_groups, groups_bytes};
use tierstore_fetch_api::ids::{HolderId, PackId};
use tierstore_limits::{Charge, Reservation, Resource, Why};

use super::super::{InProcEntry, lock};
use super::{Entries, InProcStore};
use crate::layout::entry_dir;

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
        self.measure_under(&map);
        match ledger.held.as_mut() {
            // Both of the store's manager: the ledger is dropped when the manager is replaced.
            Some(held) => {
                let _same = held.absorb(charge);
            }
            None => ledger.held = Some(charge),
        }
        Ok((paid, new_groups))
    }

    /// Measures what of the holds is on disk, keeps it and says it to the store's manager (module
    /// docs), the map of entries `map` locked by the caller: after a hold, a holder's end, and the
    /// open of a pack held by name.
    pub(super) fn measure_under(&self, map: &Entries) {
        let n = present(map, &self.dir);
        self.present.store(n, Ordering::Release);
        self.limits
            .manager
            .0
            .set_held_present(Resource::CacheDisk, n);
    }

    /// Measures now what of the holds is on disk and says it to the store's manager (module
    /// docs), under the turn of the holds and the map's lock: what the evictor does at each of its
    /// passes, before the sweep, so that a fill since the last measure counts once from then on.
    pub fn measure_held(&self) {
        let _turn = lock(&self.charged);
        self.measure_under(&self.map.lock());
    }

    /// What the account of `cache_disk` holds for the holds of groups beyond what is on disk: what
    /// the store charges for them less what of them was present at the last measure, the one the
    /// account takes off (module docs); so what the account holds less it is the bytes on disk,
    /// nothing present taken off twice. Measures nothing: what the evictor lets go of the cache's
    /// bytes by.
    #[must_use]
    pub fn held_missing(&self) -> u64 {
        let ledger = lock(&self.charged);
        let present = self.present.load(Ordering::Acquire);
        charged_of(ledger.held.as_ref()).saturating_sub(present)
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

/// What of the held groups of the store whose packs are in `packs` is on disk, its map of entries
/// `map` locked: of each open entry, the cells of its held groups that count as use
/// (`InProcEntry::held_present`); of each pack held by name whose closed entry is counted, the
/// bytes of its held groups, at most what the entry is counted with (which cells its files hold
/// is not read, so the held groups are taken to be among them: what is held then errs low by the
/// held groups' cells its files lack, and is never below what is on disk nor below what is in
/// use).
fn present(map: &Entries, packs: &Path) -> u64 {
    let open = map.open.values().fold(0u64, |sum, entry| {
        #[cfg(test)]
        super::super::cost::count(|c| c.measured += 1);
        sum.saturating_add(entry.held_present())
    });
    map.held.named.held_bytes().fold(open, |sum, (pack, held)| {
        #[cfg(test)]
        super::super::cost::count(|c| c.measured += 1);
        let (dir, stem) = entry_dir(packs, pack);
        let closed = map.closed.bytes_of(&dir.join(stem));
        sum.saturating_add(held.min(closed))
    })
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
