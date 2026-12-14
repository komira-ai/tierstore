//! Holds of 16-cell groups (section 5a.2 of `docs/design/resource-budgets.md`): what a holder has
//! said it will read, so no let-go of the cache takes it. A hold is a set of groups of one pack,
//! held for one [`HolderId`]; it lives in memory only and ends with its holder
//! ([`EntryStore::drop_holder`](crate::entry::EntryStore::drop_holder)).
//!
//! Every store keeps its holds with the two types here, so the rule is written once:
//! - [`GroupHolds`]: the holds of an open entry, beside its holders. Each group has a count of the
//!   holders that hold it, read `SeqCst` by the evictor ([`GroupHolds::is_held`]) after it has
//!   won a cell of the group, and raised `SeqCst` by a hold before the holder reads the cells: at
//!   least one of the two sees the other.
//! - [`NamedHolds`]: the holds of packs that are not open, by pack id, in the store's map of
//!   entries; a store moves a pack's holds into its entry when it opens it
//!   ([`NamedHolds::take`]), and keeps a closed entry whose pack is held.
//!
//! A group is counted once however many holders hold it: a hold says how many of its groups no
//! holder held before it ([`GroupHolds::hold`], [`NamedHolds::hold`]), and a group stays held
//! until its last holder ends. A store that charges what is held (section 5a.4) charges each group
//! at its size ([`group_bytes`]) when its first holder holds it, asking first which groups no
//! holder holds ([`GroupHolds::unheld`], [`NamedHolds::unheld`]), and releases it when its last
//! holder ends ([`GroupHolds::release`], [`NamedHolds::release`], [`NamedHolds::release_on`]).
//! What each holder holds is told the same way ([`GroupHolds::held_by`], [`NamedHolds::held_by`]):
//! each group is counted to the holder of the lowest id that holds it, so what the holders are
//! told they hold sums to what such a store charges. A store that keeps those bytes as the holds
//! change reads the packs a change touches before and after it ([`NamedHolds::held_by_of`]; a
//! holder's end touches [`NamedHolds::packs_of`] and the entries whose [`GroupHolds::holds`] say
//! it holds a group of them).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::entry::EntryError;
use crate::ids::{HolderId, PackId};
use crate::page::{CELL_SHIFT, GROUP_CELLS, StatePageLayout};

/// The groups each holder holds.
type ByHolder = BTreeMap<HolderId, BTreeSet<u32>>;

/// The lock of a mutex whose data stays consistent across a panic of its holder (each critical
/// section is a plain update of a map and its counts).
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The bytes of group `group` of a pack of `size` bytes: a whole group of 16 cells, or what is
/// left of the pack in its last group; 0 for a group past the pack's end.
#[must_use]
pub fn group_bytes(size: u64, group: u32) -> u64 {
    let whole = u64::from(GROUP_CELLS) << CELL_SHIFT;
    size.saturating_sub(u64::from(group).saturating_mul(whole))
        .min(whole)
}

/// The bytes of `groups` of a pack of `size` bytes, each at [`group_bytes`].
#[must_use]
pub fn groups_bytes(size: u64, groups: &[u32]) -> u64 {
    groups
        .iter()
        .fold(0u64, |sum, &g| sum.saturating_add(group_bytes(size, g)))
}

/// What one holder holds of the groups of some packs ([`GroupHolds::held_by`],
/// [`NamedHolds::held_by`]).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct HeldBy {
    /// The bytes of the groups counted to the holder: those it holds that no holder of a lower id
    /// holds, each at [`group_bytes`]. Summed over the holders, each held group once.
    pub bytes: u64,
    /// The bytes of the groups it holds that a holder of a lower id holds too, counted to that
    /// holder.
    pub shared: u64,
    /// The number of groups it holds, shared or not.
    pub groups: u32,
}

/// Adds to `into` what each holder of `by_holder` holds of a pack of `size` bytes: each group
/// counted to the first holder, by id, that holds it.
fn add_held_by(into: &mut BTreeMap<HolderId, HeldBy>, size: u64, by_holder: &ByHolder) {
    let mut counted = BTreeSet::new();
    for (holder, groups) in by_holder {
        let held = into.entry(*holder).or_default();
        for &group in groups {
            let bytes = group_bytes(size, group);
            if counted.insert(group) {
                held.bytes = held.bytes.saturating_add(bytes);
            } else {
                held.shared = held.shared.saturating_add(bytes);
            }
            held.groups = held.groups.saturating_add(1);
        }
    }
}

/// Checks that each of `groups` is a group of `pack`, a pack of `size` bytes: a group past the
/// pack's last is [`EntryError::CellOutOfRange`], naming the group's first cell, and a pack of more
/// than `u32::MAX` cells is [`EntryError::TooLarge`].
///
/// # Errors
///
/// As above; nothing is held by a call this refuses.
pub fn check_groups(pack: &PackId, size: u64, groups: &[u32]) -> Result<(), EntryError> {
    let layout = StatePageLayout::for_pack(size).ok_or_else(|| EntryError::TooLarge {
        pack: pack.clone(),
        size,
    })?;
    match groups.iter().find(|&&g| g >= layout.group_count()) {
        Some(&group) => Err(EntryError::CellOutOfRange {
            pack: pack.clone(),
            cell: group.saturating_mul(GROUP_CELLS),
            cells: layout.cell_count,
        }),
        None => Ok(()),
    }
}

/// The holds of the groups of one open entry.
#[derive(Debug)]
pub struct GroupHolds {
    /// The groups each holder holds.
    by_holder: Mutex<ByHolder>,
    /// The holders of each group.
    counts: Box<[AtomicU32]>,
}

impl GroupHolds {
    /// No hold of an entry of `groups` groups.
    #[must_use]
    pub fn new(groups: u32) -> Self {
        Self {
            by_holder: Mutex::new(BTreeMap::new()),
            counts: (0..groups).map(|_| AtomicU32::new(0)).collect(),
        }
    }

    /// Holds `groups` for `holder`: each group the holder does not hold yet gets one more holder
    /// (`SeqCst`). A group the holder holds already, or a group outside the entry, changes nothing
    /// (a store checks the groups first, [`check_groups`]). How many groups no holder held before.
    pub fn hold(&self, holder: HolderId, groups: &[u32]) -> u32 {
        let mut by_holder = lock(&self.by_holder);
        let held = by_holder.entry(holder).or_default();
        let mut new = 0;
        let of_the_entry = groups
            .iter()
            .filter_map(|&g| self.counts.get(g as usize).map(|count| (g, count)));
        for (group, count) in of_the_entry {
            if held.insert(group) && count.fetch_add(1, Ordering::SeqCst) == 0 {
                new += 1;
            }
        }
        if held.is_empty() {
            by_holder.remove(&holder);
        }
        new
    }

    /// Ends every hold of `holder`: each of its groups has one holder less. Whether it held any.
    pub fn forget(&self, holder: HolderId) -> bool {
        self.release(holder).is_some()
    }

    /// Ends every hold of `holder`, as [`GroupHolds::forget`] does: the groups it held whose last
    /// holder it was, which no holder holds now, or `None` when it held none.
    pub fn release(&self, holder: HolderId) -> Option<Vec<u32>> {
        let groups = lock(&self.by_holder).remove(&holder)?;
        // Only a group of the entry is ever held, and it was counted when it was.
        let counted = groups
            .iter()
            .filter_map(|&g| self.counts.get(g as usize).map(|count| (g, count)));
        let freed = counted
            .filter(|(_, count)| count.fetch_sub(1, Ordering::SeqCst) == 1)
            .map(|(g, _)| g)
            .collect();
        Some(freed)
    }

    /// Which of `groups` (each once, in order) no holder holds now: what a hold of them would hold
    /// first. A group outside the entry is left out.
    #[must_use]
    pub fn unheld(&self, groups: &[u32]) -> Vec<u32> {
        let wanted: BTreeSet<u32> = groups.iter().copied().collect();
        wanted
            .into_iter()
            .filter(|&g| {
                self.counts
                    .get(g as usize)
                    .is_some_and(|c| c.load(Ordering::SeqCst) == 0)
            })
            .collect()
    }

    /// Whether a holder holds `group` (`SeqCst`). A group outside the entry is not held.
    #[must_use]
    pub fn is_held(&self, group: u32) -> bool {
        self.counts
            .get(group as usize)
            .is_some_and(|c| c.load(Ordering::SeqCst) > 0)
    }

    /// Adds to `into` what each holder holds of the entry, a pack of `size` bytes: each group
    /// counted to the holder of the lowest id that holds it (module docs).
    pub fn held_by(&self, size: u64, into: &mut BTreeMap<HolderId, HeldBy>) {
        add_held_by(into, size, &lock(&self.by_holder));
    }

    /// Whether `holder` holds a group of the entry: what a store asks before it counts again what
    /// the holder's end moves to the other holders of the entry ([`GroupHolds::held_by`]).
    #[must_use]
    pub fn holds(&self, holder: HolderId) -> bool {
        lock(&self.by_holder).contains_key(&holder)
    }

    /// How many holders hold a group of the entry and are not `counted` already: an entry's
    /// holders are those of its hold and those of its groups, each once.
    #[must_use]
    pub fn holders_besides(&self, counted: impl Fn(&HolderId) -> bool) -> u32 {
        let besides = lock(&self.by_holder).keys().filter(|h| !counted(h)).count();
        // One holder per mount session and Prepare: far fewer than 2^32.
        u32::try_from(besides).unwrap_or(u32::MAX)
    }
}

/// The holds of one pack that is not open.
#[derive(Debug)]
struct Named {
    /// The pack's size, which its holds were checked against.
    size: u64,
    by_holder: ByHolder,
}

/// The holds of the packs a store does not have open, by name (pack id and group): what a holder
/// holds of a pack before the pack is opened, or after its entry was closed.
#[derive(Debug, Default)]
pub struct NamedHolds {
    packs: BTreeMap<PackId, Named>,
}

impl NamedHolds {
    /// Holds `groups` of `pack`, a pack of `size` bytes that is not open, for `holder`. How many
    /// groups no holder held before.
    ///
    /// # Errors
    ///
    /// [`EntryError::SizeMismatch`] when the pack is held already at another size, and the errors
    /// of [`check_groups`]; nothing is held by a call this refuses.
    pub fn hold(
        &mut self,
        holder: HolderId,
        pack: &PackId,
        size: u64,
        groups: &[u32],
    ) -> Result<u32, EntryError> {
        self.check(pack, size)?;
        check_groups(pack, size, groups)?;
        let named = self.packs.entry(pack.clone()).or_insert_with(|| Named {
            size,
            by_holder: BTreeMap::new(),
        });
        let before: BTreeSet<u32> = named.by_holder.values().flatten().copied().collect();
        let held = named.by_holder.entry(holder).or_default();
        held.extend(groups.iter().copied());
        if held.is_empty() {
            named.by_holder.remove(&holder);
        }
        let new: BTreeSet<u32> = groups
            .iter()
            .copied()
            .filter(|g| !before.contains(g))
            .collect();
        if named.by_holder.is_empty() {
            self.packs.remove(pack);
        }
        // At most the pack's group count, a u32.
        Ok(u32::try_from(new.len()).unwrap_or(u32::MAX))
    }

    /// Which of `groups` of `pack` (each once, in order) no holder holds by name now: what a
    /// hold of them would hold first.
    #[must_use]
    pub fn unheld(&self, pack: &PackId, groups: &[u32]) -> Vec<u32> {
        let wanted: BTreeSet<u32> = groups.iter().copied().collect();
        match self.packs.get(pack) {
            None => wanted.into_iter().collect(),
            Some(named) => wanted
                .into_iter()
                .filter(|g| !named.by_holder.values().any(|held| held.contains(g)))
                .collect(),
        }
    }

    /// Adds to `into` what each holder holds by name: of each pack, each group counted to the
    /// holder of the lowest id that holds it (module docs).
    pub fn held_by(&self, into: &mut BTreeMap<HolderId, HeldBy>) {
        for named in self.packs.values() {
            add_held_by(into, named.size, &named.by_holder);
        }
    }

    /// Adds to `into` what each holder holds by name of `pack` alone, as [`NamedHolds::held_by`]
    /// counts it: what a store reads of the one pack a hold or a holder's end changes, before and
    /// after, so that what it keeps of each holder's bytes moves with the change.
    pub fn held_by_of(&self, pack: &PackId, into: &mut BTreeMap<HolderId, HeldBy>) {
        if let Some(named) = self.packs.get(pack) {
            add_held_by(into, named.size, &named.by_holder);
        }
    }

    /// The packs `holder` holds a group of by name, in order: those its end changes.
    #[must_use]
    pub fn packs_of(&self, holder: HolderId) -> Vec<PackId> {
        self.packs
            .iter()
            .filter(|(_, named)| named.by_holder.contains_key(&holder))
            .map(|(pack, _)| pack.clone())
            .collect()
    }

    /// Each pack held by name and the bytes of its groups held, each group once at
    /// [`group_bytes`], in the order of the packs: what a store that charges what is held
    /// charges for the pack.
    pub fn held_bytes(&self) -> impl Iterator<Item = (&PackId, u64)> {
        self.packs.iter().map(|(pack, named)| {
            let groups: BTreeSet<u32> = named.by_holder.values().flatten().copied().collect();
            let bytes = groups.into_iter().fold(0u64, |sum, g| {
                sum.saturating_add(group_bytes(named.size, g))
            });
            (pack, bytes)
        })
    }

    /// Whether a holder holds a group of `pack`.
    #[must_use]
    pub fn is_held(&self, pack: &PackId) -> bool {
        self.packs.contains_key(pack)
    }

    /// Whether no holder holds a group of any pack.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.packs.is_empty()
    }

    /// Checks that `pack` is not held at a size other than `size`, as a store does before it opens
    /// the pack.
    ///
    /// # Errors
    ///
    /// [`EntryError::SizeMismatch`] when it is (a pack id names one size).
    pub fn check(&self, pack: &PackId, size: u64) -> Result<(), EntryError> {
        match self.packs.get(pack) {
            Some(named) if named.size != size => Err(EntryError::SizeMismatch {
                pack: pack.clone(),
                size,
                existing: named.size,
            }),
            _ => Ok(()),
        }
    }

    /// Takes the holds of `pack`, which the store has just opened (at the size
    /// [`NamedHolds::check`] passed): each holder and the groups it holds, to hold in the new
    /// entry, and none left by name.
    pub fn take(&mut self, pack: &PackId) -> Vec<(HolderId, Vec<u32>)> {
        self.packs
            .remove(pack)
            .map(|named| named.by_holder)
            .unwrap_or_default()
            .into_iter()
            .map(|(holder, groups)| (holder, groups.into_iter().collect()))
            .collect()
    }

    /// Ends the holds of `holder` by name of `packs` alone. The number of those packs it held; a
    /// pack named a second time releases nothing.
    pub fn forget_on(&mut self, holder: HolderId, packs: &[PackId]) -> u32 {
        count(&self.release_on(holder, packs))
    }

    /// Ends every hold of `holder` by name. The number of packs it held.
    pub fn forget(&mut self, holder: HolderId) -> u32 {
        count(&self.release(holder))
    }

    /// Ends the holds of `holder` by name of `packs` alone, as [`NamedHolds::forget_on`] does:
    /// for each of those packs it held, the pack's size and the groups whose last holder it was.
    pub fn release_on(&mut self, holder: HolderId, packs: &[PackId]) -> Vec<Released> {
        let mut released = Vec::new();
        for pack in packs {
            let Some(named) = self.packs.get_mut(pack) else {
                continue;
            };
            if let Some(freed) = named.release(holder) {
                released.push(freed);
            }
            if named.by_holder.is_empty() {
                self.packs.remove(pack);
            }
        }
        released
    }

    /// Ends every hold of `holder` by name, as [`NamedHolds::forget`] does: for each pack it held,
    /// the pack's size and the groups whose last holder it was.
    pub fn release(&mut self, holder: HolderId) -> Vec<Released> {
        let mut released = Vec::new();
        self.packs.retain(|_, named| {
            released.extend(named.release(holder));
            !named.by_holder.is_empty()
        });
        released
    }
}

/// What a holder's end released of one pack held by name: the pack's size and the groups no
/// holder holds now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Released {
    /// The pack's size.
    pub size: u64,
    /// The groups whose last holder it was.
    pub freed: Vec<u32>,
}

impl Released {
    /// The bytes of the groups freed ([`groups_bytes`]).
    #[must_use]
    pub fn bytes(&self) -> u64 {
        groups_bytes(self.size, &self.freed)
    }
}

/// How many packs a holder's end released: at most the packs held by name, far fewer than 2^32.
fn count(released: &[Released]) -> u32 {
    u32::try_from(released.len()).unwrap_or(u32::MAX)
}

impl Named {
    /// Ends the holds of `holder` on this pack: the pack's size and the groups whose last holder
    /// it was, or `None` when it held none.
    fn release(&mut self, holder: HolderId) -> Option<Released> {
        let groups = self.by_holder.remove(&holder)?;
        let freed = groups
            .into_iter()
            .filter(|g| !self.by_holder.values().any(|held| held.contains(g)))
            .collect();
        Some(Released {
            size: self.size,
            freed,
        })
    }
}
