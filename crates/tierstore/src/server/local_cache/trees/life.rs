//! What keeps a placement, and what ends one: leases, attachments, reads, release, and the loop
//! that sweeps what has ended.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use tokio::sync::Notify;

use super::super::evict::joined;
use super::super::{PinAnswer, locked};
use super::TreeStore;
use super::create::millis;
use super::files::{READY, placement_file, tree_dir};
use super::location::{Location, PlacementId};
use super::state::{Placement, Shared, State};
use crate::TreeDigest;

/// Why a call on a placement was refused.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum LifeError {
    /// The store has no such placement: it was never made, it was released, or it ended.
    #[error("no such placement")]
    UnknownPlacement,
    /// The cache does not hold the lock of its directory, or has not read it since it took it.
    #[error("this node does not hold the lock of its cache directory")]
    ReadOnly,
    /// The tree is not on this node.
    #[error("no such tree")]
    UnknownTree,
}

/// What a sweep took away.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SweepReport {
    /// The placements that ended.
    pub placements: usize,
    /// The trees nothing reached any longer.
    pub trees: usize,
}

/// What the store knows of one placement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlacementInfo {
    /// The tree it places.
    pub tree: TreeDigest,
    /// Where the tree appears.
    pub locations: Vec<Location>,
    /// When it was first made, in milliseconds since the Unix epoch.
    pub created_ms: u64,
    /// When its lease ends.
    pub expires_ms: u64,
    /// Whether it was released: it appears nowhere and lasts for its holders.
    pub released: bool,
    /// The runs of the mount that hold it.
    pub attachments: usize,
    /// The reads open on it.
    pub reads: usize,
    /// Whether every range of its tree was in the cache and pinned.
    pub ready: bool,
}

/// A read open on a placement: while it is held the placement is not taken away, even if its
/// lease ended or it was released. Dropping it ends the hold.
pub struct ReadHold {
    shared: Arc<Shared>,
    id: PlacementId,
}

impl std::fmt::Debug for ReadHold {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ReadHold({})", self.id)
    }
}

impl Drop for ReadHold {
    fn drop(&mut self) {
        let mut guard = self.shared.lock();
        let state = &mut *guard;
        if let Some(placement) = state.placements.get_mut(&self.id) {
            placement.reads = placement.reads.saturating_sub(1);
        }
        let now = self.shared.now();
        self.shared.hold_placement(state, &self.id);
        self.shared.purge(state, now);
        drop(guard);
        self.shared.end_sources();
    }
}

impl Shared {
    /// Takes out of `state` the placements that nothing holds any longer, and then the trees that
    /// nothing reaches; gives how many of each. A store that may not change the directory takes
    /// nothing away. The holds of the placements taken away on their packs end (`named.rs`), and
    /// the sources at the paths of those whose lease ended are kept for the read path to end once
    /// the caller has dropped the lock ([`Shared::end_sources`]).
    pub(super) fn purge(&self, state: &mut State, now: u64) -> SweepReport {
        if !self.writable(state) {
            return SweepReport::default();
        }
        let ended: Vec<PlacementId> = state
            .placements
            .values()
            .filter(|placement| !placement.retained(now))
            .map(|placement| placement.id.clone())
            .collect();
        let removed: Vec<Placement> = ended
            .iter()
            .filter_map(|id| state.placements.remove(id))
            .collect();
        for placement in &removed {
            self.forget_placement(state, placement);
            self.hold_placement(state, &placement.id);
        }
        let before = state.trees.len();
        self.drop_unreached(state);
        SweepReport {
            placements: ended.len(),
            trees: before - state.trees.len(),
        }
    }

    /// Takes the locations and the file of `placement` away, if it was not released already: its
    /// lease ended. Its paths under the mount are kept for the read path ([`Shared::end_sources`]).
    fn forget_placement(&self, state: &mut State, placement: &Placement) {
        if placement.released {
            return;
        }
        for location in &placement.locations {
            state.table.remove(&location.key());
            if let Location::Fs { path } = location {
                locked(&self.ended).push(path.clone());
            }
        }
        let _ = std::fs::remove_file(placement_file(&self.root, &placement.id));
    }
}

impl TreeStore {
    /// Takes away the placements whose lease ended and that nothing holds, and the trees nothing
    /// reaches then. A store that may not change the directory takes nothing away.
    pub fn sweep(&self) -> SweepReport {
        let mut guard = self.shared.lock();
        let now = self.shared.now();
        let swept = self.shared.purge(&mut guard, now);
        drop(guard);
        self.shared.end_sources();
        swept
    }

    /// Removes the locations of the placement: its keys and paths stop appearing at once. It lasts
    /// for the attachments and reads that hold it, and ends with the last of them.
    ///
    /// # Errors
    /// [`LifeError::UnknownPlacement`] for a placement that is not alive, or is released;
    /// [`LifeError::ReadOnly`] if the cache holds no lock.
    pub fn release(&self, id: &PlacementId) -> Result<(), LifeError> {
        self.release_holding(id, true)
    }

    /// Releases the placement as [`release`](Self::release) does, and ends its attachments too:
    /// it goes at once, or when the last read open on it ends (a [`ReadHold`], which the S3 front
    /// takes and the file system's mount does not). The mount provider's release of a
    /// source, whose job has ended: the hold the file system's mount takes at a lookup of the
    /// source's path would otherwise keep the placement, counted toward `trees.max_placements`,
    /// until the mount found the tree idle (`fs.tree_idle_secs`). Another placement of the same
    /// tree keeps the tree.
    ///
    /// # Errors
    /// As [`release`](Self::release).
    pub(in crate::server) fn release_now(&self, id: &PlacementId) -> Result<(), LifeError> {
        self.release_holding(id, false)
    }

    /// Releases the placement, keeping its attachments if `keep` says so.
    fn release_holding(&self, id: &PlacementId, keep: bool) -> Result<(), LifeError> {
        let shared = &self.shared;
        let mut guard = shared.lock();
        let state = &mut *guard;
        if !shared.writable(state) {
            return Err(LifeError::ReadOnly);
        }
        let now = shared.now();
        let alive = state.placements.get_mut(id).filter(|p| p.locatable(now));
        let Some(placement) = alive else {
            return Err(LifeError::UnknownPlacement);
        };
        placement.released = true;
        if !keep {
            placement.attachments.clear();
        }
        for location in &placement.locations {
            state.table.remove(&location.key());
        }
        let _ = std::fs::remove_file(placement_file(&shared.root, id));
        shared.hold_placement(state, id);
        shared.purge(state, now);
        drop(guard);
        shared.end_sources();
        Ok(())
    }

    /// Renews the lease of the placement: it ends `ttl` from now (at most `trees.ttl_max`), or
    /// later if it ended later already. The placement's file says so, so that a restart keeps it;
    /// a file that cannot be written leaves the renewal in memory, and the log says so. The mount
    /// provider's `Mount` of a placed source renews it. Answers when the lease ends.
    ///
    /// # Errors
    /// [`LifeError::UnknownPlacement`] for a placement that is not alive, or is released;
    /// [`LifeError::ReadOnly`] if the cache holds no lock.
    pub(in crate::server) fn renew(
        &self,
        id: &PlacementId,
        ttl: Duration,
    ) -> Result<u64, LifeError> {
        let shared = &self.shared;
        let mut state = shared.lock();
        if !shared.writable(&state) {
            return Err(LifeError::ReadOnly);
        }
        let now = shared.now();
        let alive = state.placements.get_mut(id).filter(|p| p.locatable(now));
        let placement = alive.ok_or(LifeError::UnknownPlacement)?;
        let end = now.saturating_add(millis(ttl.min(shared.config.ttl_max)));
        placement.expires_ms = placement.expires_ms.max(end);
        if let Err(why) = shared.write_placement(placement) {
            tracing::warn!("tierstore: trees: the renewed lease of {id} was not written: {why}");
        }
        let expires_ms = placement.expires_ms;
        shared.hold_placement(&state, id);
        Ok(expires_ms)
    }

    /// The placement `id`, held by the run `run` of the mount until [`detach`](Self::detach). A run
    /// that attaches twice holds it once.
    ///
    /// # Errors
    /// [`LifeError::UnknownPlacement`].
    pub fn attach(&self, id: &PlacementId, run: &str) -> Result<(), LifeError> {
        let mut state = self.shared.lock();
        let now = self.shared.now();
        let found = state.placements.get_mut(id).filter(|p| p.locatable(now));
        let placement = found.ok_or(LifeError::UnknownPlacement)?;
        placement.attachments.insert(run.to_owned());
        self.shared.hold_placement(&state, id);
        Ok(())
    }

    /// Ends the hold of the run `run`; false if it held none.
    pub fn detach(&self, id: &PlacementId, run: &str) -> bool {
        let mut guard = self.shared.lock();
        let state = &mut *guard;
        let was = state
            .placements
            .get_mut(id)
            .is_some_and(|placement| placement.attachments.remove(run));
        let now = self.shared.now();
        self.shared.hold_placement(state, id);
        self.shared.purge(state, now);
        drop(guard);
        self.shared.end_sources();
        was
    }

    /// Opens a read on the placement: it is held until the guard is dropped.
    ///
    /// # Errors
    /// [`LifeError::UnknownPlacement`].
    pub fn open_read(&self, id: &PlacementId) -> Result<ReadHold, LifeError> {
        let mut state = self.shared.lock();
        let now = self.shared.now();
        let found = state.placements.get_mut(id).filter(|p| p.locatable(now));
        let placement = found.ok_or(LifeError::UnknownPlacement)?;
        placement.reads += 1;
        self.shared.hold_placement(&state, id);
        Ok(ReadHold {
            shared: Arc::clone(&self.shared),
            id: id.clone(),
        })
    }

    /// What the store knows of the placement, if it is alive.
    #[must_use]
    pub fn placement(&self, id: &PlacementId) -> Option<PlacementInfo> {
        let state = self.shared.lock();
        let now = self.shared.now();
        let placement = state.placements.get(id).filter(|p| p.retained(now))?;
        let ready = state
            .trees
            .get(&placement.tree)
            .is_some_and(|info| info.ready.load(Ordering::SeqCst));
        Some(PlacementInfo {
            tree: placement.tree,
            locations: placement.locations.clone(),
            created_ms: placement.created_ms,
            expires_ms: placement.expires_ms,
            released: placement.released,
            attachments: placement.attachments.len(),
            reads: placement.reads,
            ready,
        })
    }

    /// The placements and the trees the store holds.
    #[must_use]
    pub fn sizes(&self) -> (usize, usize) {
        let state = self.shared.lock();
        (state.placements.len(), state.trees.len())
    }

    /// Pins the packs of the tree for it, as far as the cache holds them and the limit allows: a
    /// tree whose files were fetched after it was made asks again.
    ///
    /// # Errors
    /// [`LifeError::UnknownTree`].
    pub fn pin(&self, tree: &TreeDigest) -> Result<PinAnswer, LifeError> {
        let state = self.shared.lock();
        let info = state.trees.get(tree).ok_or(LifeError::UnknownTree)?;
        Ok(self.shared.pin(info))
    }

    /// Says that every range of the tree is in the cache: a start then drops the tree if the
    /// cache loses one. Pins what the cache holds, as [`pin`](Self::pin) does.
    ///
    /// # Errors
    /// [`LifeError::UnknownTree`], [`LifeError::ReadOnly`] if the cache holds no lock.
    pub fn mark_ready(&self, tree: &TreeDigest) -> Result<PinAnswer, LifeError> {
        let state = self.shared.lock();
        if !self.shared.writable(&state) {
            return Err(LifeError::ReadOnly);
        }
        let info = state.trees.get(tree).ok_or(LifeError::UnknownTree)?;
        if !info.ready.swap(true, Ordering::SeqCst) {
            let marker = tree_dir(&self.shared.root, tree).join(READY);
            if let Err(why) = std::fs::write(marker, b"") {
                tracing::warn!("tierstore: trees: {tree} was not marked ready: {why}");
            }
        }
        Ok(self.shared.pin(info))
    }

    /// One step of the loop: reads the directory again if the cache took the lock since the store
    /// read it (as the take itself has the store do, [`refresh`](Self::refresh), unless that read
    /// failed), and otherwise sweeps.
    pub(super) fn step(&self) {
        if !self.shared.config.enabled {
            return;
        }
        if !self.refresh() {
            let _ = self.sweep();
        }
    }

    /// Reads the directory again if the cache took the lock since the store read it: whether it
    /// did. One read at a time: a call that waited for another finds the directory read. The cache
    /// has its take of the write role call this before it says read-write (`TreeStore::open`),
    /// so a request that waits for the write role finds every tree and placement the holder
    /// before it made, also those made after this store was opened.
    pub(super) fn refresh(&self) -> bool {
        let _one = locked(&self.shared.reading);
        let (owned, generation) = {
            let state = self.shared.lock();
            (state.owned, state.generation)
        };
        let cache = &self.shared.cache;
        if !cache.inner.read_write() || (owned && generation == cache.inner.generation()) {
            return false;
        }
        if let Err(why) = self.load() {
            tracing::warn!("tierstore: trees: the directory was not read: {why}");
        }
        true
    }

    /// Runs a [`step`](Self::step) every `interval` until `halt` is notified. A store that is off
    /// does nothing.
    pub async fn maintain(&self, interval: Duration, halt: Arc<Notify>) {
        loop {
            tokio::select! {
                biased;
                () = halt.notified() => break,
                () = tokio::time::sleep(interval) => {}
            }
            let store = self.clone();
            let stepping = crate::blocking::work(move || store.step());
            let _ = joined(stepping.await, "a step of the tree store");
        }
    }
}
