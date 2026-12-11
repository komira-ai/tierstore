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
//! until its last holder ends.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::entry::EntryError;
use crate::ids::{HolderId, PackId};
use crate::page::{GROUP_CELLS, StatePageLayout};

/// The groups each holder holds.
type ByHolder = BTreeMap<HolderId, BTreeSet<u32>>;

/// The lock of a mutex whose data stays consistent across a panic of its holder (each critical
/// section is a plain update of a map and its counts).
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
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
        let Some(groups) = lock(&self.by_holder).remove(&holder) else {
            return false;
        };
        // Only a group of the entry is ever held, and it was counted when it was.
        for count in groups.iter().filter_map(|&g| self.counts.get(g as usize)) {
            count.fetch_sub(1, Ordering::SeqCst);
        }
        true
    }

    /// Whether a holder holds `group` (`SeqCst`). A group outside the entry is not held.
    #[must_use]
    pub fn is_held(&self, group: u32) -> bool {
        self.counts
            .get(group as usize)
            .is_some_and(|c| c.load(Ordering::SeqCst) > 0)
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
        let mut released = 0;
        for pack in packs {
            let Some(named) = self.packs.get_mut(pack) else {
                continue;
            };
            if named.by_holder.remove(&holder).is_some() {
                released += 1;
            }
            if named.by_holder.is_empty() {
                self.packs.remove(pack);
            }
        }
        released
    }

    /// Ends every hold of `holder` by name. The number of packs it held.
    pub fn forget(&mut self, holder: HolderId) -> u32 {
        let mut released = 0;
        self.packs.retain(|_, named| {
            if named.by_holder.remove(&holder).is_some() {
                released += 1;
            }
            !named.by_holder.is_empty()
        });
        released
    }
}
