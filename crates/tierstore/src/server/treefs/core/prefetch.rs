//! Prefetch (`docs/design/virtual-build-fs.md` section 6.4): an attach that asks for
//! `prefetch = "all"` has every blob of its tree filled in the background, in manifest order, on
//! the permits of the file system's fill pool, and pinned. The attach is answered without waiting for it.
//!
//! One thread fills one tree, one blob at a time: the file system's fill pool decides how many fills run, so
//! a prefetch never takes more than the permits a job's own open would wait for. It stops at the
//! next blob when the tree is no longer attached, and pins what it has filled in batches, so that
//! a tree of many files is not many requests.
//!
//! At most [`MOST_PREFETCHES`] of these threads run at once: a slot is taken before the thread
//! is made, and an attach that finds none is answered as ever and its tree is not prefetched (its
//! opens fill on demand), counted in the refusals of the holder `prefetch_threads`
//! (`local_cache/fs_holders.rs`). A thread remembers the blobs of its last [`BATCH`] only, so
//! that it holds no set that grows with the tree; a blob repeated farther apart than that is asked
//! again, which is idempotent.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::server::local_cache::fs_holders::Holder;
use crate::server::local_cache::opens::Source;
use crate::tree_manifest::{EntryKind, TreeDigest};

use super::{Core, Loaded, locked};

/// The most blobs one pin request names (a request line is limited, and so is the work of one
/// pin).
pub(super) const BATCH: usize = 512;

/// The most prefetch threads that run at once. Each holds a thread of about 80 KB resident and
/// the blobs of its last batch; there is one for each attached tree that asked for `prefetch =
/// "all"`, and a node has about 150 runs at a time, so 256 is one for every run and more, and
/// about 20 MB of threads.
pub(super) const MOST_PREFETCHES: usize = 256;

/// The prefetch threads that run, and the prefetches not started for want of a slot.
#[derive(Debug)]
pub(super) struct Threads {
    running: AtomicUsize,
    limit: AtomicUsize,
    refused: AtomicU64,
}

impl Threads {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            running: AtomicUsize::new(0),
            limit: AtomicUsize::new(limit),
            refused: AtomicU64::new(0),
        }
    }
}

/// A slot of a prefetch thread, given back when it is dropped.
struct Slot(Arc<Core>);

impl Drop for Slot {
    fn drop(&mut self) {
        let _ = self
            .0
            .prefetch_threads
            .running
            .fetch_sub(1, Ordering::AcqRel);
        self.0.report_prefetch();
    }
}

impl Core {
    /// A slot for one more prefetch thread, or none (counted as refused) when the most are running.
    fn take_prefetch_slot(self: &Arc<Self>) -> Option<Slot> {
        let threads = &self.prefetch_threads;
        let limit = threads.limit.load(Ordering::Acquire);
        let taken = threads
            .running
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |running| {
                (running < limit).then_some(running + 1)
            });
        if taken.is_err() {
            let _ = threads.refused.fetch_add(1, Ordering::AcqRel);
            return None;
        }
        Some(Slot(Arc::clone(self)))
    }

    /// Tells the node the prefetch threads that run, their limit and the prefetches refused.
    fn report_prefetch(&self) {
        let threads = &self.prefetch_threads;
        self.report_holder(
            Holder::PrefetchThreads,
            (
                threads.running.load(Ordering::Acquire),
                threads.limit.load(Ordering::Acquire),
            ),
            threads.refused.load(Ordering::Acquire),
        );
    }
}

impl Core {
    /// Starts the prefetch of the tree `number` on a thread of its own, unless one runs for it or
    /// [`MOST_PREFETCHES`] threads run: then the tree is not prefetched, and the refusal counted.
    pub(super) fn start_prefetch(self: &Arc<Self>, number: u64) {
        let token = Arc::new(());
        let slot = {
            let mut marked = locked(&self.prefetching);
            if marked.contains_key(&number) {
                return;
            }
            let slot = self.take_prefetch_slot();
            if slot.is_some() {
                let _ = marked.insert(number, Arc::clone(&token));
            }
            slot
        };
        self.report_prefetch();
        let Some(slot) = slot else {
            return;
        };
        let core = Arc::clone(self);
        let mine = Arc::clone(&token);
        // A thread that cannot be made gives back its slot (dropped with the closure) and its
        // marker, so that the next attach of the tree tries again.
        let _ = std::thread::Builder::new()
            .name("fs-prefetch".to_owned())
            .spawn(move || {
                let _slot = slot;
                core.prefetch(number, &mine);
                core.finish_prefetch(number, &mine);
            })
            .map_err(|_| self.finish_prefetch(number, &token));
    }

    /// Removes the marker of the tree `number` if it is the one of `token`: a thread that a detach
    /// and a new attach replaced leaves the marker of its successor.
    fn finish_prefetch(&self, number: u64, token: &Arc<()>) {
        let mut running: std::sync::MutexGuard<'_, HashMap<u64, Arc<()>>> =
            locked(&self.prefetching);
        if running
            .get(&number)
            .is_some_and(|mine| Arc::ptr_eq(mine, token))
        {
            let _ = running.remove(&number);
        }
    }

    /// Whether the thread of `token` is still the prefetch of the tree `number`, and the tree is
    /// attached.
    fn current(&self, number: u64, token: &Arc<()>) -> bool {
        let mine = locked(&self.prefetching)
            .get(&number)
            .is_some_and(|marked| Arc::ptr_eq(marked, token));
        mine && self.attached(number)
    }

    /// Fills and pins every blob of the tree `number`, in manifest order, until it is done, the
    /// tree is no longer attached, or a detach and a new attach have given the tree another
    /// prefetch (the marker of `token` is gone). A blob that cannot be had is recorded on the attachments, as a
    /// failed open records it, and the others go on.
    fn prefetch(&self, number: u64, token: &Arc<()>) {
        let Ok(loaded) = self.tree(number) else {
            return;
        };
        // The blobs seen since the set was last emptied, at most BATCH: a blob named again within
        // them is filled once. A blob repeated farther apart than that is asked again, which is
        // the cost of holding no set that grows with the tree; the repeat ask is idempotent (a
        // blob already filled or pinned is answered at once).
        let mut seen = HashSet::new();
        let mut batch = Vec::new();
        let entries = (0..loaded.tree.len() as u32).filter_map(|index| loaded.tree.entry(index));
        for entry in entries {
            let EntryKind::File {
                digest,
                size,
                source,
                ..
            } = &entry.kind
            else {
                continue;
            };
            if seen.len() >= BATCH {
                seen.clear();
            }
            if *size == 0 || !seen.insert(*digest) || loaded.pinned.contains(digest) {
                continue;
            }
            if !self.current(number, token) {
                return;
            }
            // Not an open: where the bytes came from is not counted.
            match self.cache_file(
                (digest, *size, source.as_ref()),
                self.open_until(self.now()),
                &mut Source::Cached,
            ) {
                Ok(_) => batch.push(*digest),
                Err(reason) => {
                    let _ = self.failed((&loaded, number), &entry, digest, reason);
                }
            }
            if batch.len() >= BATCH {
                self.pin_batch((number, token), &loaded, &mut batch);
            }
        }
        self.pin_batch((number, token), &loaded, &mut batch);
    }

    /// Whether any run has the tree `number`, or a lookup attached it.
    pub(super) fn attached(&self, number: u64) -> bool {
        self.state().attachments.is_attached(number)
    }

    /// Pins `batch` for the tree, and empties it. Under the lock of the tree's pins and only while
    /// the tree is attached and this thread is its prefetch: a detach that has unpinned the tree
    /// is never followed by a pin (`core/pins.rs`). No attach, detach or lookup waits for it.
    fn pin_batch(
        &self,
        (number, token): (u64, &Arc<()>),
        loaded: &Loaded,
        batch: &mut Vec<TreeDigest>,
    ) {
        let _pinning = self.pins.pin(&loaded.digest);
        if !batch.is_empty() && self.current(number, token) {
            let shas: Vec<String> = batch.iter().map(ToString::to_string).collect();
            let named: Vec<&str> = shas.iter().map(String::as_str).collect();
            self.fills.touch(&named);
            let pinned = self.settled().and_then(|()| {
                self.fills
                    .pin(&self.settings.mount_id, &loaded.digest.to_string(), &named)
            });
            if pinned.is_ok_and(|answer| answer.starts_with("ok")) {
                batch
                    .iter()
                    .for_each(|digest| loaded.pinned.insert(*digest));
            }
        }
        batch.clear();
    }

    /// Runs the prefetch of the tree `number` on this thread, as the one the tree has now.
    #[cfg(test)]
    pub(in crate::server::treefs) fn prefetch_here(&self, number: u64) {
        let token = Arc::new(());
        let _ = locked(&self.prefetching).insert(number, Arc::clone(&token));
        self.prefetch(number, &token);
        self.finish_prefetch(number, &token);
    }

    /// Makes the most prefetch threads that run at once `limit`.
    #[cfg(test)]
    pub(in crate::server::treefs) fn limit_prefetches(&self, limit: usize) {
        self.prefetch_threads.limit.store(limit, Ordering::Release);
    }

    /// The trees a prefetch thread is working on.
    #[cfg(test)]
    pub(in crate::server::treefs) fn prefetching(&self) -> usize {
        locked(&self.prefetching).len()
    }
}

#[cfg(test)]
#[path = "prefetch_tests.rs"]
mod tests;
