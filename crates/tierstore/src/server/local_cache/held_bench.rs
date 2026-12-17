//! The store whose holds `tierstore-measure` times (`ts-measure held`): the in-process store of a
//! node's read path ([`InProcStore`]) with as many entries open as a busy node, each held by some of
//! the node's tree sessions, so that the time a read of what each holder holds keeps the store's
//! locks is the time it keeps them on such a node.
//!
//! Two reads are timed: the walk of every open entry that the control socket's `holders` makes
//! ([`InProcStore::held_now`], the store's ledger and its map of entries locked for the whole
//! walk), and the read of the bytes the store keeps for each holder that a scrape of `/metricz`
//! makes ([`InProcStore::held_bytes_by_holder`], the ledger alone). And one more session's hold of
//! its tree and its end, which move those kept bytes.
//!
//! It is a measurement's store, not a way to run one: nothing of the `tierstore` binary or its
//! configuration reaches it. Its entries are opened from many threads at once, so that their
//! files' syncs overlap and a store of tens of thousands of entries is made in minutes; each
//! session holds every group of each of its packs.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use tierstore_entry::StoreError;
use tierstore_entry::inproc::InProcStore;
use tierstore_fetch_api::entry::{EntryError, EntrySpec, EntryStore as _};
use tierstore_fetch_api::ids::{HolderId, PackId, PackKey, PackRoot};

/// The bytes of a group of a pack: 16 cells of 1 MiB.
pub const GROUP_BYTES: u64 = 16 << 20;

/// The holder of the one more session whose hold and end are timed: above every holder of
/// [`Shape::holders`].
const LATE: u64 = u64::MAX;

/// The cache a bench holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shape {
    /// The entries open.
    pub entries: u64,
    /// The tree sessions, each a holder.
    pub sessions: u64,
    /// The sessions that hold each entry (at most [`Shape::sessions`]).
    pub per_entry: u64,
    /// The groups of each pack, every one of them held.
    pub groups: u32,
}

impl Shape {
    /// The sessions that hold the entry `entry`: `per_entry` of them, in turn.
    #[must_use]
    pub fn sessions_of(&self, entry: u64) -> Vec<u64> {
        let first = entry.wrapping_mul(self.per_entry);
        (0..self.per_entry.min(self.sessions))
            .map(|k| first.wrapping_add(k) % self.sessions.max(1))
            .collect()
    }

    /// The descriptors the entries hold: three each on Linux.
    #[must_use]
    pub fn descriptors(&self) -> u64 {
        self.entries
            .saturating_mul(tierstore_entry::inproc::FDS_PER_ENTRY)
    }
}

/// Why a bench could not be made.
#[derive(Debug, thiserror::Error)]
pub enum HeldBenchError {
    /// The store could not be made in the directory.
    #[error("the store: {0}")]
    Store(#[from] StoreError),
    /// An entry could not be opened, or held.
    #[error("{what} of {pack}: {source}")]
    Entry {
        /// `an open` or `a hold`.
        what: &'static str,
        /// The pack.
        pack: String,
        /// What the store said (boxed: an entry's error is large, and every result of the bench
        /// carries this type).
        source: Box<EntryError>,
    },
    /// The process may not hold the entries' descriptors.
    #[error(
        "the entries hold {needed} descriptors and the process may open {limit}: raise its hard \
         limit of open files"
    )]
    OpenFiles {
        /// The descriptors the entries hold, and some.
        needed: u64,
        /// The hard limit of open files.
        limit: u64,
    },
}

/// The error of `what` (`an open` or `a hold`) of `pack` that the store refused.
fn refused(what: &'static str, pack: String) -> impl FnOnce(EntryError) -> HeldBenchError {
    move |source| HeldBenchError::Entry {
        what,
        pack,
        source: Box::new(source),
    }
}

/// The pack of the entry `entry`.
fn pack(entry: u64) -> PackId {
    PackId {
        key: PackKey(format!("bench/{entry:08}")),
        root: PackRoot::Digest([7; 32]),
    }
}

/// The spec of the entry `entry` of `shape`.
fn spec(shape: &Shape, entry: u64) -> EntrySpec {
    EntrySpec {
        pack: pack(entry),
        size: u64::from(shape.groups) * GROUP_BYTES,
    }
}

/// Raises the soft limit of open files of the process to its hard limit, and says whether it
/// holds `needed` ([`within_open_files`]).
fn open_files_for(needed: u64) -> Result<(), HeldBenchError> {
    use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
    let limit = getrlimit(Resource::Nofile);
    // A raise that is refused leaves the soft limit; the opens then say so.
    let _ = setrlimit(
        Resource::Nofile,
        Rlimit {
            current: limit.maximum,
            maximum: limit.maximum,
        },
    );
    within_open_files(needed, limit.maximum.unwrap_or(u64::MAX))
}

/// Whether `needed` descriptors fit under the hard limit `hard`.
fn within_open_files(needed: u64, hard: u64) -> Result<(), HeldBenchError> {
    if hard < needed {
        return Err(HeldBenchError::OpenFiles {
            needed,
            limit: hard,
        });
    }
    Ok(())
}

/// The store, its entries open and held.
pub struct HeldBench {
    store: InProcStore,
    shape: Shape,
}

impl std::fmt::Debug for HeldBench {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HeldBench")
            .field("shape", &self.shape)
            .finish_non_exhaustive()
    }
}

impl HeldBench {
    /// The store of the cache directory `cache` with the entries of `shape` open, opened by
    /// `threads` threads at once, each held by its sessions ([`Shape::sessions_of`]), each session
    /// holding all of its packs in one hold, as a mount's admission does.
    ///
    /// # Errors
    /// [`HeldBenchError::OpenFiles`] when the process may not open the entries' descriptors (and
    /// 1,024 more), and the store's errors.
    pub fn build(cache: &Path, shape: Shape, threads: usize) -> Result<Self, HeldBenchError> {
        open_files_for(shape.descriptors().saturating_add(1_024))?;
        let store = InProcStore::new(cache, None)?;
        let next = AtomicU64::new(0);
        // A worker that panicked panics the scope as it ends; a refusal is kept for the caller.
        let failed = Mutex::new(None);
        std::thread::scope(|scope| {
            for _ in 0..threads.max(1) {
                scope.spawn(|| {
                    if let Err(e) = open_some(&store, &shape, &next) {
                        *failed.lock().unwrap_or_else(PoisonError::into_inner) = Some(e);
                    }
                });
            }
        });
        if let Some(failed) = failed.into_inner().unwrap_or_else(PoisonError::into_inner) {
            return Err(failed);
        }
        let all_groups: Vec<u32> = (0..shape.groups).collect();
        let mut packs: BTreeMap<u64, Vec<_>> = BTreeMap::new();
        for entry in 0..shape.entries {
            for session in shape.sessions_of(entry) {
                let held = packs.entry(session).or_default();
                held.push((spec(&shape, entry), all_groups.clone()));
            }
        }
        for (session, held) in &packs {
            let paid = store.limits().empty_reservation();
            let pack = format!("the {} packs of session {session}", held.len());
            store
                .hold_tree(HolderId(*session), held, paid)
                .map_err(refused("a hold", pack))?;
        }
        Ok(Self { store, shape })
    }

    /// The shape of the bench.
    #[must_use]
    pub fn shape(&self) -> Shape {
        self.shape
    }

    /// The walk of the control socket's `holders`: what each holder holds, read with the store's
    /// ledger and map of entries locked. How many holders it found.
    #[must_use]
    pub fn walk(&self) -> usize {
        self.store.held_now().by_holder.len()
    }

    /// The read of a scrape of `/metricz`: the bytes the store keeps for each holder, read with its
    /// ledger alone locked. How many holders it found.
    #[must_use]
    pub fn kept(&self) -> usize {
        self.store.held_bytes_by_holder().len()
    }

    /// One more session's hold of every group of the first `packs` entries, which it shares with
    /// their sessions, in one hold, as a mount's admission holds a tree.
    ///
    /// # Errors
    /// [`HeldBenchError::Entry`] when the store refuses the hold.
    pub fn hold_late(&self, packs: u64) -> Result<(), HeldBenchError> {
        let groups: Vec<u32> = (0..self.shape.groups).collect();
        let held: Vec<_> = (0..packs.min(self.shape.entries))
            .map(|entry| (spec(&self.shape, entry), groups.clone()))
            .collect();
        let paid = self.store.limits().empty_reservation();
        let pack = format!("the {} packs of the late session", held.len());
        self.store
            .hold_tree(HolderId(LATE), &held, paid)
            .map(drop)
            .map_err(refused("a hold", pack))
    }

    /// The end of that session on the first `packs` entries, as a mount's end ends its holds. How
    /// many of them it held.
    #[must_use]
    pub fn end_late(&self, packs: u64) -> u32 {
        let named: Vec<PackId> = (0..packs.min(self.shape.entries)).map(pack).collect();
        self.store.drop_holder_on(HolderId(LATE), &named)
    }
}

/// Opens the entries whose numbers `next` hands this thread, until none is left.
fn open_some(store: &InProcStore, shape: &Shape, next: &AtomicU64) -> Result<(), HeldBenchError> {
    loop {
        let entry = next.fetch_add(1, Ordering::Relaxed);
        if entry >= shape.entries {
            return Ok(());
        }
        let spec = spec(shape, entry);
        let pack = spec.pack.key.0.clone();
        drop(store.open(&spec).map_err(refused("an open", pack))?);
    }
}

#[cfg(test)]
#[path = "held_bench_tests.rs"]
mod tests;
