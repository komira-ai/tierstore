//! What the cache holds, in memory: each object's size and tag, and the order of last use.
//!
//! The order is a counter, not a time: an object that is used takes the next number, and the
//! oldest use is the lowest. The files' times are only the seed of the order at start and a
//! record kept for the next one (see [`Index::take_touched`]).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Bound;

use crate::Meta;

use super::extents::ExtentTable;
use super::layout::{Origin, Whole};
use super::pin_set::PinSet;
use super::span_checks::SpanChecks;

/// One object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Entry {
    pub size: u64,
    pub tag: String,
    pub modified: u64,
    /// When the entry was filled or last found to be the upstream's version, on the cache's
    /// clock in milliseconds; none for an entry that was found on the disk at start, whose age
    /// is not known (see `revalidate`).
    checked: Option<u64>,
    /// The place in the order of use.
    used: u64,
    /// Where the bytes came from: an entry of origin `span` is not an object of the upstream.
    pub(super) origin: Origin,
    /// The time of last change of the data file when a scan found it, in milliseconds: the seed
    /// of the order, kept so that the index can be made again from this one (see
    /// [`Index::listed`]). Zero for an object the cache put in itself.
    seed: u64,
    /// Whether the files were seen to be this entry since it was made: false for an entry loaded
    /// from the saved index (`saved_index`), which its first use checks against its manifest.
    pub(super) verified: bool,
}

impl Entry {
    /// What a HEAD says of the object.
    pub(super) fn meta(&self) -> Meta {
        Meta {
            size: self.size,
            tag: self.tag.clone(),
            modified: self.modified,
            write_token: None,
            stub: None,
            generation: None,
        }
    }
}

/// The objects of the cache, by name, and in the order of their last use.
#[derive(Debug, Default)]
pub(super) struct Index {
    /// By name, in the order of the names, so that a batch of the scrub is a walk of a range
    /// ([`Index::names_after`]), not a look at every name.
    entries: BTreeMap<String, Entry>,
    order: BTreeMap<u64, String>,
    pub(super) next: u64,
    bytes: u64,
    /// The objects used since the last [`Index::take_touched`], with the time of the last use.
    pub(super) touched: HashMap<String, u64>,
    /// The trees that pin objects (see `pins`).
    pub(super) pins: PinSet,
    /// The entries by extents (see `extents`): they are not objects, and `get` never gives one.
    pub(super) partials: ExtentTable,
    /// The changes of the entries, whole or by extents: each one added, removed, grown or found
    /// to be other than loaded (a use is not a change). What says whether the index changed since
    /// it was saved (`saved_index`).
    pub(super) changes: u64,
    /// The names removed while a check of the directory runs (`reconcile`), which it does not put
    /// back: none while no check runs.
    pub(super) removed_since: Option<HashSet<String>>,
    /// The ranges of the entries this process has seen to hash to the digests of their files
    /// (`span_checks`), forgotten with the entry.
    pub(super) span_checks: SpanChecks,
}

impl Index {
    /// The bytes of all the objects, and the filled bytes of the entries by extents.
    pub(super) fn bytes(&self) -> u64 {
        self.bytes + self.partials.bytes()
    }

    /// The number of objects.
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    /// The object `hex`, without counting it as used.
    pub(super) fn get(&self, hex: &str) -> Option<&Entry> {
        self.entries.get(hex)
    }

    /// Adds the object `hex`, as the most recently used; replaces one of that name. `checked` is
    /// when the upstream was last seen to hold this version of it (see [`Entry::checked`]).
    pub(super) fn insert(&mut self, hex: &str, meta: (u64, String, u64), checked: Option<u64>) {
        self.insert_from(hex, meta, checked, Origin::Object);
    }

    /// [`insert`](Self::insert) of an object of the given origin.
    pub(super) fn insert_from(
        &mut self,
        hex: &str,
        meta: (u64, String, u64),
        checked: Option<u64>,
        origin: Origin,
    ) {
        self.insert_seeded(hex, meta, checked, origin, (0, true));
    }

    /// The state of the index as far as a save is concerned: it changed since a save if this is
    /// not what it was then.
    pub(super) fn stamp(&self) -> u64 {
        self.changes
    }

    /// Notes that `hex` is gone, whether or not the index had it: a check of the directory that
    /// runs (`reconcile`) does not put back what it found of the name before.
    pub(super) fn note_gone(&mut self, hex: &str) {
        if let Some(removed) = self.removed_since.as_mut() {
            let _ = removed.insert(hex.to_owned());
        }
    }

    /// [`insert_from`](Self::insert_from), with `seed` as the seed of the order.
    fn insert_seeded(
        &mut self,
        hex: &str,
        (size, tag, modified): (u64, String, u64),
        checked: Option<u64>,
        origin: Origin,
        (seed, verified): (u64, bool),
    ) {
        let _ = self.detach(hex);
        let used = self.next;
        self.next += 1;
        self.changes += 1;
        let entry = Entry {
            size,
            tag,
            modified,
            checked,
            used,
            origin,
            seed,
            verified,
        };
        self.order.insert(used, hex.to_owned());
        self.entries.insert(hex.to_owned(), entry);
        self.bytes += size;
        // An object written over is still the one the trees pin.
        self.pins.resize(hex, size);
    }

    /// Adds an object a scan found on the disk, as [`insert_from`](Self::insert_from) does with no
    /// time of check (how long ago the upstream last held this version is not known), keeping
    /// the time of its data file as the seed of the order.
    pub(super) fn insert_found(&mut self, listed: Whole) {
        self.insert_listed(listed, true);
    }

    /// [`insert_found`](Self::insert_found) of an object the saved index holds: its files are
    /// checked at its first use (see `saved_index`).
    pub(super) fn insert_loaded(&mut self, listed: Whole) {
        self.insert_listed(listed, false);
    }

    /// The work of both: `verified` says whether the files were seen to be the entry.
    fn insert_listed(&mut self, listed: Whole, verified: bool) {
        let Whole {
            hex,
            size,
            tag,
            modified,
            origin,
            used,
        } = listed;
        let meta = (size, tag, modified);
        self.insert_seeded(&hex, meta, None, origin, (used, verified));
    }

    /// Whether the object `hex` is in the index and was loaded from the saved index and not
    /// checked since.
    pub(super) fn unverified(&self, hex: &str) -> bool {
        self.entries.get(hex).is_some_and(|entry| !entry.verified)
    }

    /// Notes that the files of the object `hex` were found to be what the entry says, if it is the
    /// entry loaded and not checked with the size and the tag `size` and `tag`, and takes from its
    /// manifest the time `modified` and the origin `origin`, which the size and the tag do not
    /// say. An entry a fill made since is left as it is.
    pub(super) fn verify(
        &mut self,
        hex: &str,
        (size, tag, modified, origin): (u64, &str, u64, Origin),
    ) {
        let loaded = self
            .entries
            .get_mut(hex)
            .filter(|entry| (entry.verified, entry.size, entry.tag.as_str()) == (false, size, tag));
        let Some(entry) = loaded else {
            return;
        };
        let changed = (entry.modified, entry.origin) != (modified, origin);
        entry.modified = modified;
        entry.origin = origin;
        entry.verified = true;
        self.changes += u64::from(changed);
    }

    /// The names of the objects and of the entries by extents loaded from the saved index and not
    /// checked since.
    pub(super) fn unverified_names(&self) -> Vec<String> {
        let wholes = self.entries.iter().filter(|(_, entry)| !entry.verified);
        let mut names: Vec<String> = wholes.map(|(hex, _)| hex.clone()).collect();
        names.extend(self.partials.unverified_names());
        names
    }

    /// Every object, with its place in the order: what the saved index holds of them, with the
    /// seed of each (see [`Index::listed`]).
    pub(super) fn saved_wholes(&self) -> Vec<(u64, Whole)> {
        let entries = &self.entries;
        let listed = self.order.iter().filter_map(|(used, hex)| {
            let entry = entries.get(hex)?;
            let whole = Whole {
                hex: hex.clone(),
                size: entry.size,
                tag: entry.tag.clone(),
                modified: entry.modified,
                origin: entry.origin,
                used: entry.seed,
            };
            Some((*used, whole))
        });
        listed.collect()
    }

    /// The objects whose names `wanted` says yes to, as a scan of their files would list them:
    /// what each entry says of its object, and the seed of its order.
    pub(super) fn listed(&self, wanted: impl Fn(&str) -> bool) -> Vec<Whole> {
        let entries = self.entries.iter().filter(|(hex, _)| wanted(hex));
        entries
            .map(|(hex, entry)| Whole {
                hex: hex.clone(),
                size: entry.size,
                tag: entry.tag.clone(),
                modified: entry.modified,
                origin: entry.origin,
                used: entry.seed,
            })
            .collect()
    }

    /// Takes the right to check the object `hex` against the upstream, if a check is due at
    /// `now`: it was filled or last checked more than `after` milliseconds ago, or never, or at a
    /// time after `now` (the clock was set back). With `after` 0 a check is always due, so that
    /// `revalidate_after = "0s"` checks every hit, also one in the millisecond of the fill or of
    /// the last check. The entry's time is set to `now` at once, so
    /// that the hits that come while the check is out are served and send none of their own: a
    /// cached object costs one check an interval. Gives what the entry says of the object, and
    /// the time it had before, which [`Index::unclaim`] puts back if the check does not end.
    pub(super) fn claim(&mut self, hex: &str, now: u64, after: u64) -> Option<(Meta, Option<u64>)> {
        let entry = self.entries.get_mut(hex)?;
        let due = entry
            .checked
            .is_none_or(|then| after == 0 || then > now || now - then > after);
        if !due {
            return None;
        }
        let before = entry.checked.replace(now);
        Some((entry.meta(), before))
    }

    /// Puts back the time `before` of the entry `hex` that [`Index::claim`] set to `claimed`,
    /// unless the entry is not that claim any more (it was filled again, or checked since).
    pub(super) fn unclaim(&mut self, hex: &str, claimed: u64, before: Option<u64>) {
        if let Some(entry) = self.entries.get_mut(hex)
            && entry.checked == Some(claimed)
        {
            entry.checked = before;
        }
    }

    /// Takes the object out, and its pins; gives it if it was there.
    pub(super) fn remove(&mut self, hex: &str) -> Option<Entry> {
        self.pins.forget(hex);
        self.note_gone(hex);
        self.detach(hex)
    }

    /// Takes the object out of the entries and the order, and leaves its pins.
    fn detach(&mut self, hex: &str) -> Option<Entry> {
        let entry = self.entries.remove(hex)?;
        self.span_checks.forget(hex);
        self.order.remove(&entry.used);
        self.touched.remove(hex);
        self.bytes -= entry.size;
        self.changes += 1;
        Some(entry)
    }

    /// Counts the object as used at `now`, and gives its size, if it is there.
    pub(super) fn used(&mut self, hex: &str, now: u64) -> Option<u64> {
        let entry = self.entries.get_mut(hex)?;
        self.order.remove(&entry.used);
        entry.used = self.next;
        self.next += 1;
        self.order.insert(entry.used, hex.to_owned());
        self.touched.insert(hex.to_owned(), now);
        Some(entry.size)
    }

    /// The least `most` names of the objects that come after `after` in the order of the names
    /// (all of them if `after` is none), in that order. Walks only the names it gives, however
    /// many objects there are.
    pub(super) fn names_after(&self, after: Option<&str>, most: usize) -> Vec<String> {
        let start = match after {
            Some(after) => Bound::Excluded(after),
            None => Bound::Unbounded,
        };
        self.entries
            .range::<str, _>((start, Bound::Unbounded))
            .take(most)
            .map(|(hex, _)| hex.clone())
            .collect()
    }

    /// The names and sizes of the objects, the least recently used first.
    #[cfg(test)]
    pub(super) fn oldest_first(&self) -> Vec<(String, u64)> {
        let size = |hex: &String| self.entries.get(hex).map_or(0, |entry| entry.size);
        self.order
            .values()
            .map(|hex| (hex.clone(), size(hex)))
            .collect()
    }

    /// The place in the order of use, the name and the size of each object used after the place
    /// `from`, the least recently used first.
    pub(super) fn order_after(
        &self,
        from: Bound<u64>,
    ) -> impl Iterator<Item = (u64, &str, u64)> + '_ {
        let entries = &self.entries;
        self.order
            .range((from, Bound::Unbounded))
            .map(move |(used, hex)| {
                let size = entries.get(hex).map_or(0, |entry| entry.size);
                (*used, hex.as_str(), size)
            })
    }

    /// The objects used since the last call, with the time of the last use of each.
    pub(super) fn take_touched(&mut self) -> Vec<(String, u64)> {
        let mut touched: Vec<(String, u64)> = self.touched.drain().collect();
        touched.sort();
        touched
    }
}
