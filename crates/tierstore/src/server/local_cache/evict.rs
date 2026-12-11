//! The eviction pass, the record of use, and the loop that runs them.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, TryLockError};
use std::time::Duration;

use tokio::sync::Notify;
use tokio::task::JoinError;

use super::layout::data_path;
use super::metrics::{Evicted, bump};
use super::{Inner, LocalCache, locked, percent_of};

/// Room asked of what holds bytes on the file system of a cache: called with the free bytes
/// the caller needs, it evicts until the file system has them free, or it has nothing left that
/// it may take. What it made is read from the file system after it.
pub(in crate::server) type Room = Arc<dyn Fn(u64) + Send + Sync>;

/// What a pass of the eviction did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pass {
    /// The objects removed.
    pub evicted: usize,
    /// The bytes of those objects.
    pub freed: u64,
    /// The objects skipped because another name holds them (a link count over one).
    pub pinned: usize,
    /// The objects skipped because a tree pins them.
    pub pin_skips: usize,
}

/// A start of a mount that has not yet pinned again what the cache holds of its trees: while one
/// lives, no pass of the eviction evicts ([`LocalCache::defer_eviction`]). Dropping it ends it.
#[must_use = "the eviction is deferred only while it lives"]
pub(in crate::server) struct Repinning(Arc<Inner>);

impl Drop for Repinning {
    fn drop(&mut self) {
        self.0.repinning.fetch_sub(1, Ordering::SeqCst);
    }
}

impl std::fmt::Debug for Repinning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Repinning")
    }
}

/// Clears the flag of a running pass when the pass ends, however it ends.
struct Running<'a>(&'a AtomicBool);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl Inner {
    /// Writes the time of the last use of each object used since the last call to its file, so
    /// that the order of use outlives the process. One call to the system for each object, however
    /// often it was used.
    pub(super) fn flush_touches(&self) {
        // A read-only cache does not stamp the files of the one that holds the directory.
        if !self.read_write() {
            return;
        }
        let touched = locked(&self.index).take_touched();
        for (hex, at) in touched {
            // Asked for each file: a pass that straddles the loss of the lock stamps no more.
            if !self.read_write() {
                break;
            }
            // An object that was evicted since it was used has no file to stamp.
            if locked(&self.index).partials.get(&hex).is_some() {
                self.touch_extent(&hex, at);
            } else {
                let _ = self.disk.touch(&data_path(&self.config.path, &hex), at);
            }
        }
    }

    /// One pass: removes the least recently used objects until the cache is down to its low water
    /// mark, if it is above its high water mark, and until the free space is back at the floor, if
    /// it is below it, with room past it for the largest fill refused for the floor since the last
    /// pass (`reserve`), and until the objects are down to the low water mark of their bound
    /// (`index_bounds`), if they are above its high water mark. It works out what is due first and
    /// takes no name when nothing is; otherwise it takes the oldest in batches of `EVICT_BATCH`.
    /// Does nothing if a pass is running, if the cache is read-only, or while a start of a mount
    /// defers the eviction ([`LocalCache::defer_eviction`]).
    pub(super) fn evict_pass(&self) -> Pass {
        let _one = match self.passes.try_lock() {
            Ok(one) => one,
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(TryLockError::WouldBlock) => return Pass::default(),
        };
        self.pass_for(0)
    }

    /// A pass for room: the pass of [`evict_pass`](Self::evict_pass) that also evicts until the
    /// file system has `free` bytes free, when that is more than its floor. A pass that is running
    /// is waited for, not skipped: it began from a free space read before the caller's.
    pub(super) fn room_pass(&self, free: u64) -> Pass {
        let _one = locked(&self.passes);
        self.pass_for(free)
    }

    /// The pass, with `free` the bytes the file system is to have free (0: the floor alone). The
    /// caller holds `passes`.
    fn pass_for(&self, free: u64) -> Pass {
        if !self.read_write() {
            return Pass::default();
        }
        // The pins of a mount's trees end with the process: until its start has pinned again
        // what the cache holds of them, a blob a running job reads may be pinned by nothing, and
        // a pass would take it. The pass is not made; the next one after the start is.
        if self.repinning.load(Ordering::SeqCst) > 0 {
            return Pass::default();
        }
        if self.evicting.swap(true, Ordering::SeqCst) {
            return Pass::default();
        }
        let _running = Running(&self.evicting);
        self.flush_touches();
        let (held, objects) = {
            let index = locked(&self.index);
            (index.bytes(), index.len() + index.partials.len())
        };
        let config = &self.config;
        let bounds = &self.index_bounds;
        let budget_need = if held > percent_of(config.budget, config.high_water) {
            held.saturating_sub(percent_of(config.budget, config.low_water))
        } else {
            0
        };
        let objects_need = bounds.objects_need(objects, config.high_water, config.low_water);
        // The room of the largest fill refused for the floor since the last pass, which this pass
        // frees past the floor: a pass that freed only back to the floor would leave every fill
        // refused while another writer of the file system keeps it there.
        let wanted = self.floor_wanted.swap(0, Ordering::SeqCst);
        // A file system that does not say its free space asks for nothing: neither its floor nor
        // the room past it is known to be short.
        let floor_need = self.disk.space(&config.path).map_or(0, |space| {
            let floor = percent_of(space.total, config.free_floor).max(free);
            floor.saturating_add(wanted).saturating_sub(space.free)
        });
        let need = budget_need.max(floor_need);
        let mut pass = Pass::default();
        // The names are taken only when something is due, a batch at a time, the oldest first.
        let (mut after, mut gone) = (None, 0);
        while pass.freed < need || gone < objects_need {
            let batch = locked(&self.index).oldest_after(after, bounds.evict_batch());
            let Some(last) = batch.last() else {
                break;
            };
            after = Some(last.0);
            bounds.note_evict_names(batch.len());
            for (_, hex, size, partial) in batch {
                if pass.freed >= need && gone >= objects_need {
                    break;
                }
                // A start that defers the eviction while this pass runs stops it before its next
                // object (`defer_eviction`); the room a fill asked for is left to the pass after.
                if self.repinning.load(Ordering::SeqCst) > 0 {
                    self.floor_wanted.fetch_max(wanted, Ordering::SeqCst);
                    return pass;
                }
                let needs = (budget_need, need);
                gone +=
                    usize::from(self.evict_victim(&mut pass, (hex.as_str(), size, partial), needs));
            }
        }
        pass
    }

    /// Removes the object (or entry by extents) `hex` of `size` bytes if it may go, and counts it
    /// in `pass`. `needs` are the bytes due for the budget, and in all. Says whether the object is
    /// out of the index.
    fn evict_victim(&self, pass: &mut Pass, victim: (&str, u64, bool), needs: (u64, u64)) -> bool {
        let (hex, size, partial) = victim;
        let (budget_need, need) = needs;
        let config = &self.config;
        if partial {
            // An entry by extents: no other tree links its file, so only a pin or a fill
            // that writes to it keeps it.
            if !self.evict_partial(hex) {
                bump(&self.counters.pin_skips);
                pass.pin_skips += 1;
                return false;
            }
            pass.evicted += 1;
            pass.freed += size;
            return true;
        }
        if locked(&self.index).pins.is_pinned(hex) {
            bump(&self.counters.pin_skips);
            pass.pin_skips += 1;
            return false;
        }
        match self.disk.links(&data_path(&config.path, hex)) {
            Ok(links) if links > 1 => {
                bump(&self.counters.pinned_skips);
                pass.pinned += 1;
                return false;
            }
            Ok(_) => {}
            Err(_) => {
                // The file is gone already: forget it, which frees nothing.
                drop(locked(&self.index).remove(hex));
                return true;
            }
        }
        // The first bytes freed are for the budget, then for the floor (or the room asked past
        // it), and what goes after the bytes are due is for the count of objects.
        let why = if pass.freed < budget_need {
            Evicted::Budget
        } else if pass.freed < need {
            Evicted::Floor
        } else {
            Evicted::Count
        };
        // Pinned since the look above: it stays.
        if !self.evict_entry(hex) {
            bump(&self.counters.pin_skips);
            pass.pin_skips += 1;
            return false;
        }
        self.counters.evicted(why);
        pass.evicted += 1;
        pass.freed += size;
        true
    }
}

/// What a blocking task of the cache made, or `None` after saying on stderr why it made
/// nothing: it panicked, or the runtime cancelled it at shutdown.
pub(super) fn joined<T>(done: Result<T, JoinError>, what: &str) -> Option<T> {
    done.map_err(|error| tracing::warn!("tierstore: {what} did not finish: {error}"))
        .ok()
}

impl LocalCache {
    /// Defers every pass of the eviction, of the loop, of a fill and for room, until the
    /// [`Repinning`] given is dropped: a start of a mount takes it before it makes its
    /// attachments again, and drops it once it has pinned again what the cache holds of them, or
    /// given that up (`treefs/core/live.rs`). A pass that runs when it is taken removes no object
    /// after it, and stops before the next one it would take.
    pub(in crate::server) fn defer_eviction(&self) -> Repinning {
        // Under the lock of the index, at which a pass's removal looks again: none removes an
        // object once this has returned.
        let index = locked(&self.inner.index);
        self.inner.repinning.fetch_add(1, Ordering::SeqCst);
        drop(index);
        Repinning(Arc::clone(&self.inner))
    }

    /// One pass of the eviction now (see the module docs).
    #[must_use]
    pub fn evict(&self) -> Pass {
        self.inner.evict_pass()
    }

    /// Makes room on the file system of the cache for a writer beside it that needs `free` bytes
    /// free there (the put directory's `min_free_bytes`): a pass that evicts until they are free
    /// as well as the floor ([`Inner::room_pass`]), and then, while the file system still has
    /// less free (as it says now), the room of the read path ([`LocalCache::share_room`]). A
    /// file system that does not say its free space is not asked again. What the pass of this
    /// cache did.
    pub(in crate::server) fn make_room(&self, free: u64) -> Pass {
        let inner = &self.inner;
        let pass = inner.room_pass(free);
        let Some(beside) = inner.room.get() else {
            return pass;
        };
        let space = inner.disk.space(&inner.config.path);
        if space.is_ok_and(|space| space.free < free) {
            beside(free);
        }
        pass
    }

    /// [`make_room`](Self::make_room) as a [`Room`], for a writer that holds no cache.
    pub(in crate::server) fn room(&self) -> Room {
        let cache = self.clone();
        Arc::new(move |free| {
            let _ = cache.make_room(free);
        })
    }

    /// The room of this cache's own eviction alone ([`Inner::room_pass`]), as a [`Room`] for the
    /// admission of the read path beside it on the same file system. It does not ask the read
    /// path's room back, as [`make_room`](Self::make_room) does: that admission counts the read
    /// path's bytes as room already. And it does not keep the cache alive (the cache holds the read
    /// path's trees, which hold their admission): once the cache is gone it does nothing.
    pub(in crate::server) fn own_room(&self) -> Room {
        let inner = Arc::downgrade(&self.inner);
        Arc::new(move |free| {
            if let Some(inner) = inner.upgrade() {
                let _ = inner.room_pass(free);
            }
        })
    }

    /// Asks `room` for what the eviction of this cache cannot free, in each [`make_room`]
    /// (the read path's evictor, on the same file system). Once only: whether this call attached
    /// it.
    ///
    /// [`make_room`]: Self::make_room
    pub(in crate::server) fn share_room(&self, room: Room) -> bool {
        self.inner.room.set(room).is_ok()
    }

    /// Asks `leftovers` for the free space a fill refused for it lacks, before it is refused
    /// ([`Inner::reserve_between`]): the entries of the read path on the same file system that no
    /// process has open. Once only: whether this call attached it.
    pub(in crate::server) fn share_leftovers(&self, leftovers: Room) -> bool {
        self.inner.leftovers.set(leftovers).is_ok()
    }

    /// Runs a pass every `interval` until `halt` is notified, then writes the record of use.
    /// This, and the fills the misses start, are all the cache does on its own.
    pub async fn maintain(&self, interval: Duration, halt: Arc<Notify>) {
        loop {
            tokio::select! {
                biased;
                () = halt.notified() => break,
                () = tokio::time::sleep(interval) => {}
            }
            let inner = Arc::clone(&self.inner);
            let pass = crate::blocking::work(move || inner.evict_pass());
            // A pass that panicked or was cancelled is said on stderr; the loop goes on to the next.
            let _ = joined(pass.await, "an eviction pass");
        }
        self.inner.flush_touches();
    }
}

impl Inner {
    /// Removes the object from the index and, if this cache may write to its directory, from the
    /// disk. A read-only cache forgets the object and leaves its files: they are the holder's.
    /// It notes the name, and removes the files when it takes the lock (see `hold`), so that the
    /// object is not served from them then: it was deleted or replaced at the upstream.
    pub(super) fn drop_entry(&self, hex: &str) {
        let _ = self.remove_entry(hex, false);
    }

    /// [`drop_entry`](Self::drop_entry) for the eviction: an object that is pinned stays. Says
    /// whether the object was removed.
    pub(super) fn evict_entry(&self, hex: &str) -> bool {
        self.remove_entry(hex, true)
    }

    /// The work of both; `keep_pinned` leaves a pinned object where it is, looking at the pins
    /// under the lock of the index, so that a pin made since the eviction chose the object holds.
    fn remove_entry(&self, hex: &str, keep_pinned: bool) -> bool {
        // Asked first: a take that is running holds the answer until it has looked at the notes,
        // and an entry removed before that would be put back by the index it makes.
        let may_delete = self.may_delete(hex);
        #[cfg(test)]
        self.trace_between_delete_steps();
        {
            let mut index = locked(&self.index);
            // A start that deferred the eviction since the pass chose the object keeps it too:
            // the deferral is taken under this lock (`defer_eviction`).
            if keep_pinned
                && (index.pins.is_pinned(hex) || self.repinning.load(Ordering::SeqCst) > 0)
            {
                return false;
            }
            drop(index.remove(hex));
        }
        if may_delete {
            let root = &self.config.path;
            let _ = std::fs::remove_file(data_path(root, hex));
            let _ = std::fs::remove_file(super::layout::meta_path(root, hex));
        }
        true
    }
}
