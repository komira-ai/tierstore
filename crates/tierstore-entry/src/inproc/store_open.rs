//! The open of a pack of the in-process store ([`InProcStore::open_for`]), whose file work runs
//! out of the map of entries, and the packs being opened so ([`Openings`]).
//!
//! **The opens in flight.** An open of a pack that is not open reserves its entry's charge and
//! marks its pack opening ([`Entries::opening`]) under one hold of the map's lock, then lets go
//! of the lock for the entry's file work ([`InProcEntry::open`]: its directory made, its data
//! file opened, locked and sized, its journal replayed, each with its syncs), and takes the lock
//! again to make the entry ([`Opened::register`]: its closed record forgotten, its lease made of
//! the reservation), put it in the map with the holds a holder took of the pack by name, and end
//! the mark, all in that second hold. So the opens of different packs make their files at once,
//! and every other call of the store waits for neither. What holds while a pack is opening:
//!
//! - **One open of a pack at a time.** A second open of the pack waits until the mark ends, as an
//!   open of a pack a let-go is closing does ([`Map::closed`]), and then finds the entry the first
//!   made, as a second open of an open pack finds it; when the first failed, it opens the pack
//!   itself.
//! - **Not open, so not taken.** The pack is not in [`Entries::open`] until its entry is: a get, an
//!   attach, a let-go, a fold, a removal ([`EntryStore::remove`] answers `false` at once, as for a
//!   pack not open) and the manager's sweep pass it over, and none waits for it.
//! - **Its files are the open's.** A removal of closed entries ([`InProcStore::remove_closed`])
//!   keeps the files of a pack opening, and a count of the entries left
//!   ([`InProcStore::count_left`]) takes them as the store's own, neither counting them nor
//!   forgetting the closed record they have, which the open forgets when it has made the entry. A
//!   failed open leaves the record as it was.
//! - **Holds go by name until the entry is in the map.** A hold of groups of the pack while it is
//!   opening is kept by name, as for any pack not open, refused at another size than the open's,
//!   and given to the entry as it is put in the map; a holder's drop meanwhile ends its holds by
//!   name, so the entry never gets them.
//! - **The lease is made with the entry in the map.** The reservation becomes the entry's lease
//!   under the same hold of the lock that puts the entry in the map, so the manager's sweep never
//!   meets a lease whose entry the map does not have; the reservation is held through the file
//!   work, so no two opens pass the budget together, and given back when the open fails. An open
//!   whose charge does not fit once room was made waits for the opens in flight, as for the closes
//!   in flight, before it is refused: one of them may fail and give its charge back.
//! - **A store's close waits for them.** [`InProcStore::close`] closes the entries the opens in
//!   flight make too: it waits until no pack is opening, as well as none closing.
//!
//! [`EntryStore::remove`]: tierstore_fetch_api::entry::EntryStore::remove
//! [`Opened::register`]: super::super::entry::Opened::register

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use tierstore_fetch_api::entry::{Entry, EntryError, EntrySpec};
use tierstore_fetch_api::ids::PackId;
use tierstore_fetch_api::page::StatePageLayout;
use tierstore_limits::{Owner, Why};

use super::super::charge::cost_of;
#[cfg(test)]
use super::super::fold_hooks::{FoldHooks, Step};
use super::super::{InProcEntry, pooled};
use super::{Entries, InProcStore, Map, unused};
use crate::layout::entry_dir;

/// The packs whose open runs its file work out of the map of entries (module docs): each with
/// the stem of its entry's files and the size it is opened at.
#[derive(Debug, Default)]
pub(super) struct Openings {
    packs: BTreeMap<PackId, (PathBuf, u64)>,
    stems: BTreeSet<PathBuf>,
}

impl Openings {
    /// Whether `pack` is being opened.
    pub(super) fn contains(&self, pack: &PackId) -> bool {
        self.packs.contains_key(pack)
    }

    /// Whether the entry of `stem` is being opened.
    pub(super) fn has_stem(&self, stem: &Path) -> bool {
        self.stems.contains(stem)
    }

    /// The stems of the entries being opened.
    pub(super) fn stems(&self) -> impl Iterator<Item = &PathBuf> {
        self.stems.iter()
    }

    /// How many packs are being opened.
    pub(super) fn count(&self) -> usize {
        self.packs.len()
    }

    /// [`EntryError::SizeMismatch`] when `pack` is being opened at another size than `size`.
    pub(super) fn check(&self, pack: &PackId, size: u64) -> Result<(), EntryError> {
        match self.packs.get(pack) {
            Some((_, opened)) if *opened != size => Err(EntryError::SizeMismatch {
                pack: pack.clone(),
                size,
                existing: *opened,
            }),
            _ => Ok(()),
        }
    }

    /// Marks `pack` opening, its entry's files `stem`, at `size`.
    fn start(&mut self, pack: PackId, stem: PathBuf, size: u64) {
        self.stems.insert(stem.clone());
        self.packs.insert(pack, (stem, size));
    }

    /// Ends the mark of `pack`, whose entry's files are `stem`.
    fn end(&mut self, pack: &PackId, stem: &Path) {
        self.packs.remove(pack);
        self.stems.remove(stem);
    }
}

/// The mark of a pack being opened ([`Entries::opening`]). Ended with the entry in the map
/// ([`Opening::end`]), or dropped when the open fails (also by a panic of its file work), it
/// takes the pack out of the set and wakes the opens that wait. The open's reservation is bound
/// after it, so a failed open has given its charge back by then.
struct Opening<'a> {
    map: &'a Map,
    pack: PackId,
    stem: PathBuf,
    ended: bool,
    /// The store's test hooks, told when the mark of a failed open ends.
    #[cfg(test)]
    hooks: &'a FoldHooks,
}

impl Opening<'_> {
    /// Ends the mark in `entries`, the map locked, in the same hold that put the entry in it.
    fn end(mut self, entries: &mut Entries) {
        entries.opening.end(&self.pack, &self.stem);
        self.ended = true;
    }
}

impl Drop for Opening<'_> {
    fn drop(&mut self) {
        if !self.ended {
            self.map.lock().opening.end(&self.pack, &self.stem);
        }
        self.map.closed.notify_all();
        #[cfg(test)]
        if !self.ended {
            self.hooks.saw_open(Step::FailedOpenEnds(self.pack.clone()));
        }
    }
}

impl InProcStore {
    /// [`EntryStore::open`], or [`EntryStore::open_as`] with `pool` the owner of the holder's pool:
    /// a new entry's charge is drawn from that pool if it covers it, once; a pack open already
    /// gives back what the pool held for it (`pooled.rs`). The entry's file work runs out of the
    /// map's lock (module docs).
    ///
    /// [`EntryStore::open`]: tierstore_fetch_api::entry::EntryStore::open
    /// [`EntryStore::open_as`]: tierstore_fetch_api::entry::EntryStore::open_as
    pub(super) fn open_for(
        &self,
        spec: &EntrySpec,
        mut pool: Option<Owner>,
    ) -> Result<Arc<dyn Entry>, EntryError> {
        let layout = StatePageLayout::for_pack(spec.size);
        let manager = &self.limits.manager.0;
        // The reservation a round of room-making gave, and whether one ran.
        let (mut reserved, mut made_room) = (None, false);
        let mut map = self.map.lock();
        let (reservation, layout) = loop {
            while map.closing.contains_key(&spec.pack) || map.opening.contains(&spec.pack) {
                #[cfg(test)]
                if map.opening.contains(&spec.pack) {
                    self.hooks.saw_open(Step::AwaitsOpen(spec.pack.clone()));
                } else {
                    self.hooks.saw(Step::OpenWaits(spec.pack.clone()));
                }
                map = self.wait_closed(map);
            }
            if let Some(e) = map.open.get(&spec.pack) {
                if e.size() != spec.size {
                    return Err(EntryError::SizeMismatch {
                        pack: spec.pack.clone(),
                        size: spec.size,
                        existing: e.size(),
                    });
                }
                pooled::give_back(manager, pool, spec.size);
                return Ok(e.clone());
            }
            let Some(layout) = layout else {
                return Err(EntryError::TooLarge {
                    pack: spec.pack.clone(),
                    size: spec.size,
                });
            };
            // A pack held by name at another size is refused before anything is reserved.
            map.held.named.check(&spec.pack, spec.size)?;
            let cost = cost_of(&layout);
            // The pool is drawn on once: an open past it reserves as any other open does.
            let over = match reserved
                .take()
                .or_else(|| pooled::draw(manager, pool.take(), &cost, &self.beyond_pool))
                .map_or_else(|| manager.try_reserve_uncounted(&cost), Ok)
            {
                Ok(reservation) => break (reservation, layout),
                Err(over) => over,
            };
            if made_room {
                // A close in flight gives back its entry's charge when it ends.
                if !map.closing.is_empty() {
                    #[cfg(test)]
                    self.hooks.saw(Step::AwaitsCloses);
                    map = self.wait_closed(map);
                    continue;
                }
                // An open in flight holds its entry's charge, and gives it back if it fails.
                if map.opening.count() > 0 {
                    #[cfg(test)]
                    self.hooks.saw_open(Step::AwaitsOpen(spec.pack.clone()));
                    map = self.wait_closed(map);
                    continue;
                }
                // Every entry holding the budget is in use: no room can be made. An entry still
                // unused is one another let-go is taking, which room-making passes over.
                if !map.open.values().any(unused) {
                    self.refused.fetch_add(1, Ordering::Relaxed);
                    manager.note_refusal(over.resource);
                    return Err(EntryError::Budget {
                        pack: spec.pack.clone(),
                        refusal: Box::new(over.refusal(Why::Full)),
                    });
                }
            }
            // The manager calls back into the store's kind, which takes the map's lock.
            drop(map);
            #[cfg(test)]
            self.hooks.saw(Step::MakesRoom(spec.pack.clone()));
            reserved = manager.reserve_uncounted(&cost).ok();
            made_room = true;
            map = self.map.lock();
        };
        let (dir, stem) = entry_dir(&self.dir, &spec.pack);
        let closed = dir.join(&stem);
        map.opening
            .start(spec.pack.clone(), closed.clone(), spec.size);
        let opening = Opening {
            map: &self.map,
            pack: spec.pack.clone(),
            stem: closed.clone(),
            ended: false,
            #[cfg(test)]
            hooks: &self.hooks,
        };
        // Bound after the mark, so dropped before it on every exit, a panic of the file work
        // included: the charge goes back before the mark ends and wakes the opens that wait.
        let reservation = reservation;
        drop(map);
        #[cfg(test)]
        self.hooks.before_open(&spec.pack);
        let opened = InProcEntry::open(spec, layout, (&dir, &stem), self.boot, self.punch)?;
        let mut map = self.map.lock();
        let entry = opened.register(|me, charge, stamp| {
            // The closed record's charge goes before the open entry's is made: the entry's files
            // are never charged twice.
            map.closed.forget(&closed);
            self.limits.lease(reservation, me, charge, stamp)
        });
        let held = map.held.named.is_held(&spec.pack);
        Self::put_open(&mut map, spec.pack.clone(), entry.clone());
        opening.end(&mut map);
        if held {
            // Its holds by name, counted by its closed entry, are counted by its cells now.
            self.measure_packs(&mut map, [&spec.pack]);
        }
        Ok(entry)
    }
}
