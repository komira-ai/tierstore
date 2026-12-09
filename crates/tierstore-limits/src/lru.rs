//! The one list of the items that can be let go, ordered by how recently each was used.
//!
//! The list is one ordered map from `(indexed stamp, id)` to the item's slot, so the first key is
//! the least recently used item as last indexed. A touch does not move an item: it raises the
//! stamp in the item's [`Cell`] with one `fetch_max`, and the scan re-indexes an item it meets
//! whose stamp is newer than its key (a second chance). An item the scan finds in use keeps its
//! key: the scan moves an item only to the stamp of a later touch. Each resource has a cursor, the key of the
//! last item its sweep examined, so the next pass starts after the items found in use and wraps
//! to the front once it reaches the end. A lease's drop only marks its cell dead; the scan and
//! [`Lru::reap_if_many`] take the dead slots out, under the manager's lock.

use std::any::Any;
use std::collections::BTreeMap;
use std::ops::Bound;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use crate::MANAGER_ITEM_BYTES;
use crate::charge::{Charge, MAX_PARTS};
use crate::kind::{ItemId, ItemRef, KindId};
use crate::resource::Resource;

/// The item is on the list.
const LISTED: u8 = 0;
/// The item is in a batch of a sweep that has not settled yet.
const LEAVING: u8 = 1;
/// The item's lease is dropped: the slot waits to be taken out.
const DEAD: u8 = 2;

/// The bits of a published part that hold its amount; the bits above hold its resource's index
/// plus one (0 for no part).
const AMOUNT_BITS: u32 = 56;
/// The largest amount a published part holds; more reads as this much.
const AMOUNT_MAX: u64 = (1 << AMOUNT_BITS) - 1;

/// What the list and an item's lease share: the item's stamp, its state, and its charge as the
/// lease last published it. Atomics alone, so a touch, a resize and a drop take no lock.
pub(crate) struct Cell {
    stamp: AtomicU64,
    state: AtomicU8,
    parts: [AtomicU64; MAX_PARTS],
}

/// The tag of `resource` in a published part.
fn tag(resource: Resource) -> u64 {
    resource.index() as u64 + 1
}

impl Cell {
    pub(crate) fn new(stamp: u64, charge: &Charge) -> Cell {
        let cell = Cell {
            stamp: AtomicU64::new(stamp),
            state: AtomicU8::new(LISTED),
            parts: std::array::from_fn(|_| AtomicU64::new(0)),
        };
        cell.publish(charge);
        cell
    }

    /// Raises the stamp to `now` if it is lower.
    pub(crate) fn touch(&self, now: u64) {
        self.stamp.fetch_max(now, Ordering::AcqRel);
    }

    /// Publishes the item's charge for the scan. Each part is one atomic word, so a reader sees
    /// each part whole, though maybe a mix of the charges before and after.
    pub(crate) fn publish(&self, charge: &Charge) {
        let mut parts = charge.parts();
        for word in &self.parts {
            let part = parts.next().map_or(0, |(resource, n)| {
                (tag(resource) << AMOUNT_BITS) | n.min(AMOUNT_MAX)
            });
            word.store(part, Ordering::Release);
        }
    }

    /// What letting the item go would free of `resource`, as last published: its part of it,
    /// and for memory also the manager's own bytes for the item.
    fn amount(&self, resource: Resource) -> u64 {
        let own = self
            .parts
            .iter()
            .map(|word| word.load(Ordering::Acquire))
            .find(|part| part >> AMOUNT_BITS == tag(resource))
            .map_or(0, |part| part & AMOUNT_MAX);
        if resource == Resource::Memory {
            own.saturating_add(MANAGER_ITEM_BYTES)
        } else {
            own
        }
    }

    /// Marks the item's lease dropped.
    pub(crate) fn kill(&self) {
        self.state.store(DEAD, Ordering::Release);
    }
}

/// The key of an item on the list: its stamp when it was last indexed, and its id.
type Key = (u64, ItemId);

/// An item on the list.
struct Slot {
    kind: KindId,
    handle: Weak<dyn Any + Send + Sync>,
    cell: Arc<Cell>,
}

/// An item a sweep took into a batch: marked leaving until the batch settles.
pub(crate) struct Taken {
    key: Key,
    pub(crate) kind: KindId,
    pub(crate) item: ItemRef,
    cell: Arc<Cell>,
}

/// An item the scan met.
struct Met {
    key: Key,
    kind: KindId,
    handle: Weak<dyn Any + Send + Sync>,
    cell: Arc<Cell>,
}

/// Where one pass of a resource's sweep is: the cursor it started from, whether it wrapped, how
/// many items it examined, and whether it is over (it went round, or reached the cap).
pub(crate) struct Scan {
    resource: Resource,
    start: Option<Key>,
    wrapped: bool,
    cap: usize,
    pub(crate) examined: u64,
    done: bool,
}

/// The list.
pub(crate) struct Lru {
    index: BTreeMap<Key, Slot>,
    next: u64,
    cursors: [Option<Key>; Resource::COUNT],
}

impl Lru {
    pub(crate) fn new() -> Lru {
        Lru {
            index: BTreeMap::new(),
            next: 0,
            cursors: [None; Resource::COUNT],
        }
    }

    /// Puts an item on the list at `stamp`.
    pub(crate) fn insert(
        &mut self,
        kind: KindId,
        handle: Weak<dyn Any + Send + Sync>,
        cell: Arc<Cell>,
        stamp: u64,
    ) -> ItemId {
        let id = ItemId::new(self.next);
        self.next += 1;
        self.index.insert((stamp, id), Slot { kind, handle, cell });
        id
    }

    /// Takes every dead slot out when they are at least half of the list, so that the list of a
    /// process whose resources are never pressed does not grow with the items it once held.
    /// `dead` counts the leases dropped and not yet taken out.
    pub(crate) fn reap_if_many(&mut self, dead: &AtomicU64) {
        if dead.load(Ordering::Acquire).saturating_mul(2) > self.index.len() as u64 {
            let before = self.index.len();
            self.index
                .retain(|_, slot| slot.cell.state.load(Ordering::Acquire) != DEAD);
            dead.fetch_sub((before - self.index.len()) as u64, Ordering::AcqRel);
        }
    }

    /// Takes the slot at `key` out, if it is still there.
    fn remove(&mut self, key: Key, dead: &AtomicU64) {
        let gone = self.index.remove(&key).is_some();
        dead.fetch_sub(u64::from(gone), Ordering::AcqRel);
    }

    /// A pass of the sweep of `resource`, from its cursor, examining at most `cap` items.
    pub(crate) fn scan(&self, resource: Resource, cap: usize) -> Scan {
        Scan {
            resource,
            start: self.cursors[resource.index()],
            wrapped: false,
            cap,
            examined: 0,
            done: false,
        }
    }

    /// The next item of the pass, its cursor moved onto it: the one after the cursor, wrapping
    /// once to the front; `None` once the pass has gone round to where it started or examined
    /// its cap.
    fn advance(&mut self, scan: &mut Scan) -> Option<Met> {
        if scan.done || scan.examined >= scan.cap as u64 {
            scan.done = true;
            return None;
        }
        let at = scan.resource.index();
        let next = match self.cursors[at] {
            Some(after) => self
                .index
                .range((Bound::Excluded(after), Bound::Unbounded))
                .next(),
            None => self.index.first_key_value(),
        }
        .map(|(key, slot)| Met {
            key: *key,
            kind: slot.kind,
            handle: Weak::clone(&slot.handle),
            cell: Arc::clone(&slot.cell),
        });
        match next {
            Some(met) if scan.wrapped && scan.start.is_some_and(|start| met.key > start) => {
                scan.done = true;
                None
            }
            Some(met) => {
                scan.examined += 1;
                self.cursors[at] = Some(met.key);
                Some(met)
            }
            None if scan.wrapped || scan.start.is_none() => {
                scan.done = true;
                None
            }
            None => {
                scan.wrapped = true;
                self.cursors[at] = None;
                self.advance(scan)
            }
        }
    }

    /// Takes the next batch of the pass: unused-looking items, least recently used first, whose
    /// charge names the pass's resource, until what they hold of it reaches `need` or one kind
    /// has `limit(kind)` items in the batch. Each is marked leaving. On the way, a dead slot is
    /// taken out, an item touched since it was indexed is indexed again at its new stamp, and an
    /// item already leaving (in another pass's batch) or that does not hold the resource is left
    /// where it is.
    pub(crate) fn take_batch(
        &mut self,
        scan: &mut Scan,
        need: u64,
        limit: impl Fn(KindId) -> usize,
        dead: &AtomicU64,
    ) -> Vec<Taken> {
        let mut batch = Vec::new();
        let mut sum = 0u64;
        let mut counts: BTreeMap<KindId, usize> = BTreeMap::new();
        while let Some(met) = self.advance(scan) {
            // Looked at before the item is claimed, so that an item passed over keeps whatever
            // state its lease or another pass gave it (a dead one is taken out later).
            let stamp = met.cell.stamp.load(Ordering::Acquire);
            let amount = met.cell.amount(scan.resource);
            let touched = stamp > met.key.0;
            if touched || amount == 0 {
                if touched {
                    self.reindex(met.key, stamp);
                }
                continue;
            }
            match met.cell.state.compare_exchange(
                LISTED,
                LEAVING,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {}
                Err(DEAD) => {
                    self.remove(met.key, dead);
                    continue;
                }
                Err(_) => continue,
            }
            sum = sum.saturating_add(amount);
            let count = counts.entry(met.kind).or_insert(0);
            *count += 1;
            let full = *count >= limit(met.kind);
            batch.push(Taken {
                key: met.key,
                kind: met.kind,
                item: ItemRef::new(met.key.1, met.handle),
                cell: met.cell,
            });
            if sum >= need || full {
                break;
            }
        }
        batch
    }

    /// Moves the item at `key` to `stamp` (where it is when the stamp is its key's).
    /// An item in another pass's batch may move too: if it dies, that pass's settle finds it gone
    /// from its old key and leaves it to a later scan or reap.
    fn reindex(&mut self, key: Key, stamp: u64) {
        let moved = self.index.remove(&key);
        let _kept = moved.map(|slot| self.index.insert((stamp, key.1), slot));
    }

    /// Settles a batch the kinds have answered: an item whose lease was dropped is taken out;
    /// every other item stays at its key, on the list again.
    pub(crate) fn settle(&mut self, batch: Vec<Taken>, dead: &AtomicU64) {
        for taken in batch {
            let back = taken.cell.state.compare_exchange(
                LEAVING,
                LISTED,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
            if back.is_err() {
                self.remove(taken.key, dead);
            }
        }
    }

    /// The keys of the list, in order.
    #[cfg(test)]
    pub(crate) fn keys(&self) -> Vec<Key> {
        self.index.keys().copied().collect()
    }
}
