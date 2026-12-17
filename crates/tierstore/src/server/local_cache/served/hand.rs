//! The hand-over of the served trees to the instance an update starts (`docs/design/one-service.md`
//! section 3.2): the packs this instance no longer uses become the successor's to open.
//!
//! Each instance has its own entry store over the node's one `packs-v2/`, and a store holds the
//! `flock` of every entry it opened for as long as it has the entry: until the evictor removes
//! it, or the resource manager's sweep lets go of it among the least recently used entries nothing
//! uses once the budget of descriptors passes its high mark (`large/limits.rs`). The instance
//! taken over
//! from lives on while it drains (up to its drain deadline), so the successor's open of a pack it
//! once opened (the `open-pack` of a tree's session) would fail on the lock, and be refused, until
//! then.
//!
//! So, at `ready` (`LocalCache::hand_writes`), once the successor has the node's mount and the
//! mount provider's socket, and this instance serves no tree any more:
//!
//! 1. no session is opened again ([`ServeError::Handed`]), and the sessions are forgotten;
//! 2. every holder of the mount protocol server is ended (`MountServer::end_all`): the sessions'
//!    clients, and with them the open packs and the holds they had on the entries, whoever still
//!    keeps a session (a file the node's mount had open before the hand-over);
//! 3. the cells published so far are committed, and the store drops every entry nothing uses any
//!    more ([`InProcStore::drop_unused`]), which unlocks its data file. It folds no journal: a
//!    fold is a snapshot written and synced and the journal reset and synced, and a node has
//!    thousands of entries, so folding them all took minutes, all of which the successor spent
//!    read-only and without the provider's socket. The successor's open of a pack replays its
//!    journal, as after a crash, and folds it then.
//!
//! `written`, which the successor waits for before it takes the cache's write role, waits for
//! these ([`ServedTrees::letting_go`] is one of the writes `LocalCache::writes_ended` waits
//! for); the log says how many entries were dropped and how long the commit and the drop took.
//! An entry still in use then is let go by a later let-go once it is not, dropped the same way,
//! with no fold ([`ServedTrees::let_go`]): the evictor's loop lets go at the start of each pass
//! (`large/stack.rs`). Such a use is the read of a GET of the S3 front that drains, or a fill of
//! the engine under way, which the hand-over does not cancel (the engine has no way to): a
//! Prepare's fill keeps its pack until the fill ends. Until then the successor's `open-pack` of
//! that pack is refused, and the provider's next `Mount` of the tree opens it again; an open or a
//! READ of one of its files in the node's mount (a READ the kernel sent again after the hand-over,
//! whose fill this instance's engine still runs) tries the open again until `fs.fetch_timeout`
//! would pass (`treefs/in_process.rs`), by when this instance has ended and its locks with it. A let-go that
//! folded each entry, one after the other (a snapshot written and synced each), kept every entry
//! it had not reached yet locked, so the successor's opens of a tree's packs were refused one pack
//! further on at each try until its last fold.
//!
//! **The take.** The successor counts as room for its admission what this instance let go of: when
//! it takes the cache's write role (`LocalCache::take_handed`), after `written`, its
//! [`ServedTrees::took_over`] counts the entries on the volume whose data file no process holds
//! locked ([`InProcStore::count_left`]). Until then its store counted only what it opened or closed
//! itself, and the entries this instance left were counted at its exit alone, when the successor
//! takes the evictor lock: through the overlap, its admission refused jobs as more than the device
//! could give while the cache held what would make the room.
//!
//! **After `ready`.** This instance holds the evictor lock until it exits, but from `ready` on it
//! removes no closed entry and evicts no cell: the hand-over ends every hold of its own (the
//! sessions' and those by name, `rebuild.rs`), and the holds the successor rebuilt from the same
//! placements are not its store's to see, so what it would let go of could be what a running job
//! reads next. Its store's holds are said unknown at `ready` and never known again, and its
//! evictor's shedder lets nothing go ([`ServedTrees::holds_rebuilt`], `large/pass.rs`); its passes
//! go on letting go of the entries nothing uses ([`ServedTrees::let_go`]), which keeps them on the
//! volume for the successor to open.
//!
//! [`InProcStore::drop_unused`]: tierstore_entry::inproc::InProcStore::drop_unused
//! [`InProcStore::count_left`]: tierstore_entry::inproc::InProcStore::count_left

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tierstore_entry::inproc::InProcStore;
use tierstore_fetch_api::ids::HolderId;

use super::{FIRST_HOLDER, Reads, ServeError, ServedTrees, lock};
use crate::server::local_cache::large::stack::say_round;

/// A flag cleared when this is dropped.
struct Cleared(Arc<AtomicBool>);

impl Drop for Cleared {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl ServedTrees {
    /// Hands the trees over (see the module): no session is opened from now on, the sessions are
    /// forgotten with the holds by name, the store's holds are said unknown for good, and every
    /// holder of the mount protocol server is ended; then the store drops the entries nothing uses
    /// ([`Self::drop_handed`]), in the work lane of the blocking calls. It does not wait:
    /// [`Self::letting_go`] is true until that is done. A second call does nothing.
    pub(in crate::server) fn hand_over(self: &Arc<Self>) {
        let ended = {
            let mut state = lock(&self.state);
            // Under the lock of the rebuild too, so that no end of a pass of `resume` says the
            // holds known between the flag and the wait (`rebuild.rs`).
            let _rebuild = lock(&self.rebuild);
            if self.handed.swap(true, Ordering::SeqCst) {
                return;
            }
            self.letting_go.store(true, Ordering::SeqCst);
            // From `ready` until this instance exits, nothing is removed or evicted: the
            // successor holds the trees now, and its holds are not this store's to see.
            self.store.await_holds();
            let sessions: Vec<_> = (state.trees.values_mut())
                .filter_map(|known| known.session.take())
                .collect();
            let by_name: Vec<_> = (state.trees.values_mut())
                .filter_map(|known| known.by_name.take())
                .collect();
            (sessions, by_name)
        };
        let trees = self.clone();
        let letting_go = Cleared(self.letting_go.clone());
        drop(self.runtime.spawn(async move {
            // Cleared when the task ends, however it ends: `written` is never held for good.
            let _letting_go = letting_go;
            drop(ended);
            match &trees.reads {
                #[cfg(target_os = "linux")]
                Reads::Mount(server) => {
                    let ended = server.end_all().await;
                    tracing::info!("tierstore: hand-off: {ended} mount holders of the trees ended");
                }
                // The reads in this process hold their packs through the sessions alone.
                #[cfg(any(target_os = "macos", test))]
                Reads::InProcess { .. } => {}
            }
            let letting = trees.clone();
            // Only a drop that panicked is an error here: what it left is let go by the next.
            let _ = crate::blocking::work(move || letting.drop_handed()).await;
        }));
    }

    /// The read path's store, in which the tree store's placements hold their packs
    /// (`trees/named.rs`).
    pub(in crate::server) fn store(&self) -> &Arc<InProcStore> {
        &self.store
    }

    /// A holder of packs that no session of the trees is: a placement of the tree store
    /// (`trees/named.rs`). Counted up with the sessions' holders, so it is none of theirs.
    pub(in crate::server) fn new_holder(&self) -> HolderId {
        HolderId(FIRST_HOLDER + self.next.fetch_add(1, Ordering::Relaxed))
    }

    /// Whether the trees are handed over ([`Self::hand_over`]).
    pub(in crate::server) fn is_handed(&self) -> bool {
        self.handed.load(Ordering::SeqCst)
    }

    /// Whether the hand-over has not yet let go of the entries nothing uses: a write of the cache
    /// that `written` waits for.
    pub(in crate::server) fn letting_go(&self) -> bool {
        self.letting_go.load(Ordering::SeqCst)
    }

    /// The let-go of the passes after the hand-over: commits the cells published so far, then drops
    /// every entry nothing uses without folding its journal, a batch at a time, as the hand-over's
    /// own let-go does
    /// ([`tierstore_entry::inproc::InProcStore::drop_unused`]; see the module): how many. Blocks
    /// for the commit's file work and the close of each entry's descriptors.
    pub(in crate::server) fn let_go(&self) -> usize {
        say_round(Some(self.committer.commit_now()));
        let count = self.store.drop_unused();
        if count > 0 {
            tracing::info!(
                "tierstore: hand-off: the new cache let go of {count} entries for the instance \
                 that took over, their journals not folded (the next open replays them)"
            );
        }
        count
    }

    /// The hand-over's let-go: commits the cells published so far, then drops every entry
    /// nothing uses without folding its journal
    /// ([`tierstore_entry::inproc::InProcStore::drop_unused`]; see the module), and says how
    /// many and how long the two took. How many were dropped.
    pub(in crate::server) fn drop_handed(&self) -> usize {
        let started = self.clock.now_ms();
        say_round(Some(self.committer.commit_now()));
        let committed = self.clock.now_ms();
        let count = self.store.drop_unused();
        let dropped = self.clock.now_ms();
        tracing::info!(
            "tierstore: hand-off: this cache dropped {count} entries for the instance that took \
             over, their journals not folded (the next open replays them), in {} ms: the \
             commit {} ms, the drop {} ms",
            dropped.saturating_sub(started),
            committed.saturating_sub(started),
            dropped.saturating_sub(committed),
        );
        count
    }

    /// The successor's step of the take of the write role (`LocalCache::take_handed`; see the
    /// module): counts, in the work lane of the blocking calls, the entries on the volume no
    /// process holds locked, those the instance taken over from let go of included
    /// ([`InProcStore::count_left`](tierstore_entry::inproc::InProcStore::count_left)), and says
    /// how many it counted. It does not wait: the take is not made longer by a walk of the
    /// volume's entries.
    pub(in crate::server) fn took_over(self: &Arc<Self>) {
        let (store, counts) = (self.store.clone(), self.counts.clone());
        drop(self.runtime.spawn(async move {
            // Only a count that panicked is an error here: it counted nothing.
            let counted = crate::blocking::work(move || store.count_left())
                .await
                .unwrap_or_default();
            tracing::info!(
                "tierstore: hand-off: this cache counted {} entries the instance it took over \
                 from let go of ({} bytes), as room its admission can give",
                counted.entries,
                counted.bytes
            );
            counts.send_modify(|count| *count += 1);
        }));
    }

    /// Returns once `count` counts of [`Self::took_over`] have ended.
    #[cfg(test)]
    pub(in crate::server) async fn counted(&self, count: u64) {
        let mut counts = self.counts.subscribe();
        // The sender is this value's own: it is not dropped while this waits.
        let _ = counts.wait_for(|ended| *ended >= count).await;
    }

    /// [`ServeError::Handed`] once the trees are handed over.
    pub(super) fn refuse_handed(&self) -> Result<(), ServeError> {
        if self.is_handed() {
            return Err(ServeError::Handed);
        }
        Ok(())
    }
}
