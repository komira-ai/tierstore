//! What the core keeps of a tree in memory, and how a request reaches it with no shared lock.
//!
//! The trees in memory are a map by tree number that is replaced whole ([`Trees`]): a request
//! reads the map as it is, and a change copies it, changes the copy and swaps it in, under a
//! lock that only the changes take. No request that names a tree in memory waits for a change or
//! for another request.
//!
//! The count of the lookups of a tree's inodes ([`Lookups`]) is one word that every change of
//! is a compare-and-swap of: the count, whether a forget has outrun it (the tree is *uncounted*,
//! `core/memory.rs`), and a mark that the tree is being taken out of memory. A forget that takes
//! a tree out first sets the mark, only if the count is zero and the tree is not uncounted, and
//! then removes the tree from the map; the sweep for idle trees sets it whatever the count
//! (`core/memory.rs`). A lookup that finds the mark does not count: it puts the tree back under
//! the lock of the changes (`Trees::put_back`), so that a lookup is never lost.
//!
//! The blobs a tree has asked the cache to pin are a set split by the blob's digest
//! ([`Pinned`]), so that the opens of one tree do not queue on one lock.
//!
//! What the trees in memory may hold is bounded three ways. The trees that nothing holds
//! (no run or lookup has them attached, no request is in flight on them) keep at most
//! [`MOST_IDLE_TREE_BYTES`] of heap between them: when a tree is read, or at the sweep for idle
//! trees, the one named longest ago leaves first until they fit (`core/idle_cap.rs`); a tree that
//! only a lookup attached counts in them, and leaves with the end of that attachment. A tree that
//! a run has attached or a request is on is never taken out for the cap, so a read is always
//! admitted and the trees of runs are bounded by the attachments themselves
//! (`MOST_ATTACHMENTS`). A tree's map of spans
//! ([`Loaded::keep_span`]) holds at most [`MOST_SPANS`] entries, and its set of pinned blobs
//! [`MOST_PINNED`]; an entry past the bound is not kept and is counted ([`Counts`]).

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};

use arc_swap::ArcSwap;
use tierstore_limits::Resource;

use crate::tree_manifest::TreeDigest;

use super::super::locked;
use super::super::tree::Tree;
use super::limits::Noted;
use super::read::FileBytes;

/// The mark of a tree that is being taken out of memory, in a [`Lookups`].
const REMOVED: u64 = 1 << 63;

/// The mark of a tree that the kernel forgot more lookups of than were counted, in a [`Lookups`].
const UNCOUNTED: u64 = 1 << 62;

/// The bits of a [`Lookups`] that hold the count.
#[cfg(any(target_os = "linux", test))]
const COUNT: u64 = UNCOUNTED - 1;

/// How many sets the blobs of a tree that are pinned are split in.
const PIN_SHARDS: usize = 16;

/// The most heap bytes (`Tree::heap_bytes`, with the spans and pins of the trees) the trees that no
/// run holds (those that only a lookup attached included) keep in memory between them. A tree of
/// 10,000 entries is about 1.5 MiB, so 4 GiB keeps some 2,700 of them: the farm's
/// trees of a placement are lists, which hold tens of KiB each on the heap, and a node starts
/// about 300 jobs a minute, so a flattened tree of every start of the last nine minutes fits
/// before the first is taken out.
pub(super) const MOST_IDLE_TREE_BYTES: u64 = 4 << 30;

/// The most entries of the map of spans of one tree. An entry is about 80 bytes (the 32-byte
/// digest, the base, the weak handle and the table's own overhead), so 65,536 entries are about
/// 5 MiB; a job opens a few thousand distinct files, 50,000 at the most.
pub(super) const MOST_SPANS: usize = 65_536;

/// The most blobs in the set of pinned blobs of one tree. An entry is about 48 bytes, so 262,144
/// entries are about 12 MiB; a tree of manifests holds some 100,000 blobs at the most.
pub(super) const MOST_PINNED: usize = 262_144;

/// What an entry of a tree's map of spans is counted as in the bytes the bound of the idle trees
/// sums (see [`MOST_SPANS`]).
const SPAN_BYTES: u64 = 80;

/// What an entry of a tree's set of pinned blobs is counted as in those bytes (see [`MOST_PINNED`]).
const PIN_BYTES: u64 = 48;

/// What the bounds of this module counted, since the process started: shared by every tree of a
/// [`Trees`], so that a tree that leaves memory takes none of it away.
#[derive(Debug, Default)]
pub(super) struct Counts {
    /// The trees taken out of memory for [`MOST_IDLE_TREE_BYTES`].
    pub(super) evicted: AtomicU64,
    /// Those of them whose only attachment was a lookup's, which the bound ended.
    pub(super) implicit_evicted: AtomicU64,
    /// The spans not kept because a tree's map was full.
    pub(super) spans_skipped: AtomicU64,
    /// The pins not recorded because a tree's set was full.
    pub(super) pins_skipped: AtomicU64,
    /// The heap bytes of the trees nothing holds, as the core last summed them
    /// (`Core::tree_memory`).
    pub(super) idle_held: AtomicU64,
    /// The process's resource manager, once the core is given it, told of each span and pin not
    /// kept (`core/limits.rs`).
    pub(super) limits: Noted,
}

/// The lookups of a tree's inodes that the kernel has not forgotten, as far as this process
/// counted them, with the marks of the module docs.
#[derive(Debug, Default)]
pub(super) struct Lookups(AtomicU64);

impl Lookups {
    /// The lookups counted.
    #[cfg(test)]
    pub(super) fn count(&self) -> u64 {
        self.0.load(Ordering::Acquire) & COUNT
    }

    /// Whether the kernel forgot more lookups than were counted.
    #[cfg(test)]
    pub(super) fn uncounted(&self) -> bool {
        self.0.load(Ordering::Acquire) & UNCOUNTED != 0
    }

    /// Whether the tree is marked as taken out of memory.
    pub(super) fn removed(&self) -> bool {
        self.0.load(Ordering::Acquire) & REMOVED != 0
    }

    /// Counts one more lookup, unless the tree is marked as removed; whether it was counted.
    pub(super) fn raise(&self) -> bool {
        self.0
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |now| {
                (now & REMOVED == 0).then_some(now + 1)
            })
            .is_ok()
    }

    /// Counts one more lookup and clears the mark of removal: for the tree that is put back.
    pub(super) fn raise_and_keep(&self) {
        let _ = self
            .0
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |now| {
                Some((now & !REMOVED) + 1)
            });
    }

    /// Takes away `nlookup` lookups. With `counting`, a forget of more than were counted marks the
    /// tree uncounted. Nothing is done to a tree marked as removed, which a forget that follows
    /// its removal does not find either; whether anything was.
    #[cfg(any(target_os = "linux", test))]
    pub(super) fn forget(&self, nlookup: u64, counting: bool) -> bool {
        self.0
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |now| {
                if now & REMOVED != 0 {
                    return None;
                }
                let counted = now & COUNT;
                let outrun = if counting && nlookup > counted {
                    UNCOUNTED
                } else {
                    0
                };
                Some((now & UNCOUNTED) | outrun | counted.saturating_sub(nlookup))
            })
            .is_ok()
    }

    /// Whether no lookup is counted and the tree is not uncounted or marked as removed: the state
    /// a forget takes a tree out of memory from.
    pub(super) fn is_forgotten(&self) -> bool {
        self.0.load(Ordering::Acquire) == 0
    }

    /// Marks the tree as removed if it has no lookup counted and is not uncounted; whether it did.
    pub(super) fn remove_if_forgotten(&self) -> bool {
        self.0
            .compare_exchange(0, REMOVED, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    /// Marks the tree as removed whatever it has counted, counted or uncounted, unless it is
    /// marked already; whether it did. The count is kept: a lookup that puts the tree back adds
    /// to it.
    pub(super) fn remove(&self) -> bool {
        self.0
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |now| {
                (now & REMOVED == 0).then_some(now | REMOVED)
            })
            .is_ok()
    }
}

/// The blobs of a tree that it has asked the cache to pin, in sets split by the digest of the
/// blob, at most `most` of them in all: a blob past that is not recorded and is counted, and the
/// pin is asked again at the next open of it, which the cache answers as before (a pin is
/// idempotent).
#[derive(Debug)]
pub(super) struct Pinned {
    shards: [Mutex<HashSet<TreeDigest>>; PIN_SHARDS],
    /// The blobs in all the sets: a slot is taken here before a blob is inserted.
    size: AtomicUsize,
    most: usize,
    counts: Arc<Counts>,
}

impl Default for Pinned {
    fn default() -> Self {
        Self::bounded(MOST_PINNED, Arc::default())
    }
}

impl Pinned {
    /// An empty set of at most `most` blobs that counts what it does not record in `counts`.
    fn bounded(most: usize, counts: Arc<Counts>) -> Self {
        Self {
            shards: std::array::from_fn(|_| Mutex::new(HashSet::new())),
            size: AtomicUsize::new(0),
            most,
            counts,
        }
    }

    /// The set that holds `digest`.
    fn shard(&self, digest: &TreeDigest) -> &Mutex<HashSet<TreeDigest>> {
        &self.shards[usize::from(digest.as_bytes()[0]) % PIN_SHARDS]
    }

    /// Whether the blob `digest` is pinned for the tree.
    pub(super) fn contains(&self, digest: &TreeDigest) -> bool {
        locked(self.shard(digest)).contains(digest)
    }

    /// Records that the blob `digest` is pinned, unless the set is full: then it is counted as
    /// not recorded.
    pub(super) fn insert(&self, digest: TreeDigest) {
        let mut shard = locked(self.shard(&digest));
        if shard.contains(&digest) {
            return;
        }
        let taken = self
            .size
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |size| {
                (size < self.most).then_some(size + 1)
            });
        if taken.is_ok() {
            let _ = shard.insert(digest);
        } else {
            let _ = self.counts.pins_skipped.fetch_add(1, Ordering::AcqRel);
            self.counts.limits.refused(Resource::TreePins);
        }
    }

    /// Forgets every pin, one set at a time.
    pub(super) fn clear(&self) {
        self.shards.iter().for_each(|shard| {
            let mut shard = locked(shard);
            let _ = self.size.fetch_sub(shard.len(), Ordering::AcqRel);
            shard.clear();
        });
    }

    /// The blobs pinned.
    pub(super) fn len(&self) -> usize {
        self.size.load(Ordering::Acquire)
    }
}

/// A tree that is in memory.
#[derive(Debug)]
pub(super) struct Loaded {
    pub(super) digest: TreeDigest,
    pub(super) tree: Tree,
    /// The lookups of its inodes the kernel has not forgotten yet, as far as this process
    /// counted them, and whether the kernel forgot more: then no forget takes the tree out of
    /// memory (`core/memory.rs`).
    pub(super) lookups: Lookups,
    /// When a request last named the tree or one of its inodes, on the core's clock.
    pub(super) used: AtomicU64,
    /// The blobs this tree has asked the cache to pin.
    pub(super) pinned: Pinned,
    /// Whether a lookup in a directory of the tree, or a listing of one, was served while it is in
    /// memory (`Core::looked_into`).
    pub(super) looked_into: AtomicBool,
    /// For a placed tree, the span of the pack each file it opened was given, by the file's blob:
    /// where it begins, and the pack's file it was read from while that is open
    /// ([`Loaded::held_span`]).
    spans: Mutex<HashMap<TreeDigest, (u64, Weak<File>)>>,
    /// The most entries `spans` holds.
    most_spans: usize,
    /// What the bounds counted, shared with the other trees of the map.
    counts: Arc<Counts>,
}

impl Loaded {
    /// The tree `digest`, which was last named at `used`, with no lookup counted and no blob
    /// pinned.
    pub(super) fn new(digest: TreeDigest, tree: Tree, used: u64) -> Self {
        Self {
            digest,
            tree,
            lookups: Lookups::default(),
            used: AtomicU64::new(used),
            pinned: Pinned::default(),
            looked_into: AtomicBool::new(false),
            spans: Mutex::new(HashMap::new()),
            most_spans: MOST_SPANS,
            counts: Arc::default(),
        }
    }

    /// The tree with its bounds on the spans and the pins at `spans` and `pins` entries.
    #[cfg(test)]
    pub(super) fn with_bounds(mut self, spans: usize, pins: usize) -> Self {
        self.most_spans = spans;
        self.pinned = Pinned::bounded(pins, Arc::clone(&self.counts));
        self
    }

    /// Makes the tree count what its bounds refuse in `counts`.
    fn share(&mut self, counts: &Arc<Counts>) {
        self.counts = Arc::clone(counts);
        self.pinned.counts = Arc::clone(counts);
    }

    /// Keeps the span `bytes` the file of the blob `digest` was given, for [`Loaded::held_span`].
    /// The map holds [`MOST_SPANS`] entries at the most: when it is full, the entries of files
    /// that are closed are dropped first, and a span that still does not fit is not kept and is
    /// counted; the open that gave it is answered, and the next open of the blob asks the node
    /// again.
    pub(super) fn keep_span(&self, digest: &TreeDigest, bytes: &FileBytes) {
        let mut spans = locked(&self.spans);
        if spans.len() >= self.most_spans && !spans.contains_key(digest) {
            spans.retain(|_, (_, file)| file.strong_count() > 0);
            if spans.len() >= self.most_spans {
                let _ = self.counts.spans_skipped.fetch_add(1, Ordering::AcqRel);
                self.counts.limits.refused(Resource::TreeSpans);
                return;
            }
        }
        let _ = spans.insert(*digest, (bytes.base, Arc::downgrade(&bytes.file)));
    }

    /// The bytes the tree holds on the heap, as the bound of the idle trees counts them: the
    /// tree's own ([`Tree::heap_bytes`]) and its spans and pinned blobs, each at the size its bound
    /// is worked out with, which are at most about 17 MiB together.
    pub(super) fn held_bytes(&self) -> u64 {
        let spans = u64::try_from(self.span_count()).unwrap_or(u64::MAX);
        let pins = u64::try_from(self.pinned.len()).unwrap_or(u64::MAX);
        self.tree
            .heap_bytes()
            .saturating_add(spans.saturating_mul(SPAN_BYTES))
            .saturating_add(pins.saturating_mul(PIN_BYTES))
    }

    /// The entries of the map of spans.
    pub(super) fn span_count(&self) -> usize {
        locked(&self.spans).len()
    }

    /// The entries of the map of spans whose pack's file is open: those the bound does not drop
    /// to make room.
    pub(super) fn open_spans(&self) -> usize {
        let spans = locked(&self.spans);
        spans
            .values()
            .filter(|(_, file)| file.strong_count() > 0)
            .count()
    }

    /// The `size` bytes of the file of the blob `digest`, from the span it was given, while the
    /// pack's file that span was read from is open: the node said that file holds the span, and
    /// the bytes of an open file stay as they are (a pack of the cache is filled in place, never
    /// cut), so the node need not be asked again. None for a span never given or a file closed.
    pub(super) fn held_span(&self, digest: &TreeDigest, size: u64) -> Option<FileBytes> {
        let (base, file) = locked(&self.spans).get(digest).cloned()?;
        Some(FileBytes {
            file: file.upgrade()?,
            base,
            size,
        })
    }
}

/// What [`Trees::take_out_all`] took out: the map the trees were taken out of, freed after every
/// lock is released, and the trees, by number.
pub(super) type TakenOut = (Arc<HashMap<u64, Arc<Loaded>>>, Vec<(u64, Arc<Loaded>)>);

/// The trees in memory, by tree number.
#[derive(Debug)]
pub(super) struct Trees {
    /// Shared with the resource manager, which reads the trees at each export (`core/limits.rs`).
    pub(super) map: Arc<ArcSwap<HashMap<u64, Arc<Loaded>>>>,
    /// Held by a change of the map, for the copy and the swap: no request that reads takes it.
    changes: Mutex<()>,
    /// What the bounds counted, shared by every tree kept in the map.
    pub(super) counts: Arc<Counts>,
    /// The most heap bytes the trees that nothing holds keep between them
    /// ([`MOST_IDLE_TREE_BYTES`]).
    idle_cap: AtomicU64,
    /// The times the map was swapped for a changed copy.
    #[cfg(test)]
    swaps: AtomicUsize,
}

impl Default for Trees {
    fn default() -> Self {
        Self {
            map: Arc::default(),
            changes: Mutex::new(()),
            counts: Arc::default(),
            idle_cap: AtomicU64::new(MOST_IDLE_TREE_BYTES),
            #[cfg(test)]
            swaps: AtomicUsize::new(0),
        }
    }
}

impl Trees {
    /// The most heap bytes the trees that nothing holds keep in memory between them.
    pub(super) fn idle_cap(&self) -> u64 {
        self.idle_cap.load(Ordering::Acquire)
    }

    /// Makes `bytes` the bound of the trees that nothing holds.
    #[cfg(test)]
    pub(super) fn set_idle_cap(&self, bytes: u64) {
        self.idle_cap.store(bytes, Ordering::Release);
    }

    /// The tree `number`, if it is in memory.
    pub(super) fn get(&self, number: u64) -> Option<Arc<Loaded>> {
        self.map.load().get(&number).map(Arc::clone)
    }

    /// How many trees are in memory.
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.map.load().len()
    }

    /// The trees in memory, by number, as they are now.
    pub(super) fn all(&self) -> Vec<(u64, Arc<Loaded>)> {
        let map = self.map.load();
        map.iter()
            .map(|(number, loaded)| (*number, Arc::clone(loaded)))
            .collect()
    }

    /// Swaps in `changed`, a copy of the map that the caller changed under the lock of the changes.
    /// The map that was there is given back, so that the trees that left with it are freed after
    /// the lock is released.
    fn replace(&self, changed: HashMap<u64, Arc<Loaded>>) -> Arc<HashMap<u64, Arc<Loaded>>> {
        #[cfg(test)]
        let _ = self.swaps.fetch_add(1, Ordering::AcqRel);
        self.map.swap(Arc::new(changed))
    }

    /// The times the map was swapped for a changed copy.
    #[cfg(test)]
    pub(super) fn swaps(&self) -> usize {
        self.swaps.load(Ordering::Acquire)
    }

    /// Keeps `fresh` as the tree `number`, unless a tree is in memory under the number already;
    /// the tree that is in memory. A `fresh` that is not kept is dropped with no lock held.
    pub(super) fn keep(&self, number: u64, fresh: Loaded) -> Arc<Loaded> {
        match self.get(number) {
            Some(there) => there,
            None => self.insert(number, fresh),
        }
    }

    /// Keeps `fresh` as the tree `number` under the lock of the changes, unless a tree is there
    /// by then; the tree that is in memory.
    fn insert(&self, number: u64, mut fresh: Loaded) -> Arc<Loaded> {
        fresh.share(&self.counts);
        let (kept, old) = {
            let _changes = locked(&self.changes);
            let current = self.map.load_full();
            if let Some(there) = current.get(&number) {
                return Arc::clone(there);
            }
            let kept = Arc::new(fresh);
            let mut changed = HashMap::clone(&current);
            let _ = changed.insert(number, Arc::clone(&kept));
            (kept, self.replace(changed))
        };
        drop(old);
        kept
    }

    /// Puts `loaded`, the tree `number` that a lookup holds, back if it was taken out of memory
    /// since the lookup took it, and counts the lookup; or counts it on the tree that is in memory
    /// now, which may be `loaded` with its removal not done yet, or another read of the tree.
    pub(super) fn put_back(&self, number: u64, loaded: &Arc<Loaded>) {
        let old = {
            let _changes = locked(&self.changes);
            let current = self.map.load_full();
            if let Some(there) = current.get(&number) {
                there.lookups.raise_and_keep();
                return;
            }
            loaded.lookups.raise_and_keep();
            let mut changed = HashMap::clone(&current);
            let _ = changed.insert(number, Arc::clone(loaded));
            self.replace(changed)
        };
        drop(old);
    }

    /// [`Trees::take_out_all`] of the one tree `loaded`, numbered `number`: the map it was taken
    /// out of.
    #[cfg(test)]
    pub(super) fn take_out(
        &self,
        number: u64,
        loaded: &Arc<Loaded>,
    ) -> Option<Arc<HashMap<u64, Arc<Loaded>>>> {
        self.take_out_all(vec![(number, Arc::clone(loaded))])
            .map(|(map, _)| map)
    }

    /// Takes each tree of `chosen` out of the map if it is the tree there under its number and is
    /// still marked as removed (a lookup that counted on it since cleared the mark), with one copy
    /// of the map for all of them: the map they were taken out of, so that they are freed after
    /// every lock is released, and the trees taken out; none if no tree was. A sweep
    /// takes thousands of trees out under the lifecycle lock, which a lookup that attaches a tree
    /// waits for, and a copy of the map for each would hold it for seconds.
    pub(super) fn take_out_all(&self, chosen: Vec<(u64, Arc<Loaded>)>) -> Option<TakenOut> {
        let _changes = locked(&self.changes);
        let current = self.map.load_full();
        let taken: Vec<(u64, Arc<Loaded>)> = chosen
            .into_iter()
            .filter(|(number, loaded)| {
                current
                    .get(number)
                    .is_some_and(|there| Arc::ptr_eq(there, loaded))
                    && loaded.lookups.removed()
            })
            .collect();
        if taken.is_empty() {
            return None;
        }
        let mut changed = HashMap::clone(&current);
        for (number, _) in &taken {
            let _ = changed.remove(number);
        }
        Some((self.replace(changed), taken))
    }
}

#[cfg(test)]
#[path = "loaded_tests.rs"]
mod tests;
