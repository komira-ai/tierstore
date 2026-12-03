//! The hand-over of the served trees to the instance an update starts (`docs/design/one-service.md`
//! section 3.2): the packs this instance no longer uses become the successor's to open.
//!
//! Each instance has its own entry store over the node's one `packs-v2/`, and a store holds the
//! `flock` of every entry it opened for as long as it has the entry, which, unless the evictor
//! removes it, is until the process exits. The instance taken over from lives on while it drains
//! (up to its drain deadline), so the successor's open of a pack it once opened (the `open-pack`
//! of a tree's session) would fail on the lock, and be refused, until then.
//!
//! So, at `ready` (`LocalCache::hand_writes`), once the successor has the node's mount and the
//! mount provider's socket, and this instance serves no tree any more:
//!
//! 1. no session is opened again ([`ServeError::Handed`]), and the sessions are forgotten;
//! 2. every holder of the mount protocol server is ended (`MountServer::end_all`): the sessions'
//!    clients, and with them the open packs and the holds they had on the entries, whoever still
//!    keeps a session (a file the node's mount had open before the hand-over). The sessions
//!    dropped in 1 hang their clients up, and a hangup ends its holder at the same time: the call
//!    returns only once that end has dropped the holds too;
//! 3. the cells published so far are committed, and the store lets go of every entry nothing uses
//!    any more ([`InProcStore::let_go_unused`]), which unlocks its data file.
//!
//! `written`, which the successor waits for before it serves the mount provider, waits for
//! these ([`ServedTrees::letting_go`] is one of the writes `LocalCache::writes_ended` waits
//! for). An entry still in use then is let go by a later let-go once it is not: the evictor's
//! loop lets go at the start of each pass (`large/stack.rs`). Such a use is the read of a GET of
//! the S3 front that drains, or a fill of the engine under way, which the hand-over does not
//! cancel (the engine has no way to): a Prepare's fill keeps its pack until the fill ends. Until
//! then the successor's `open-pack` of that pack is refused, and the provider's next `Mount` of
//! the tree opens it again.
//!
//! [`InProcStore::let_go_unused`]: tierstore_entry::inproc::InProcStore::let_go_unused

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::{Reads, ServeError, ServedTrees, lock};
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
    /// forgotten and every holder of the mount protocol server ended, then the store lets go of
    /// the entries nothing uses, in the work lane of the blocking calls. It does not wait:
    /// [`Self::letting_go`] is true until that is done. A second call does nothing.
    pub(in crate::server) fn hand_over(self: &Arc<Self>) {
        let sessions = {
            let mut state = lock(&self.state);
            if self.handed.swap(true, Ordering::SeqCst) {
                return;
            }
            self.letting_go.store(true, Ordering::SeqCst);
            state
                .trees
                .values_mut()
                .filter_map(|known| known.session.take())
                .collect::<Vec<_>>()
        };
        let trees = self.clone();
        let letting_go = Cleared(self.letting_go.clone());
        drop(self.runtime.spawn(async move {
            // Cleared when the task ends, however it ends: `written` is never held for good.
            let _letting_go = letting_go;
            drop(sessions);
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
            // Only a let-go that panicked is an error here: what it left is let go by the next.
            let _ = crate::blocking::work(move || letting.let_go()).await;
        }));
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

    /// Commits the cells published so far, then lets the store go of every entry nothing uses
    /// ([`tierstore_entry::inproc::InProcStore::let_go_unused`]): how many. Blocks for the
    /// commit's and the closes' file work.
    pub(in crate::server) fn let_go(&self) -> usize {
        say_round(Some(self.committer.commit_now()));
        match self.store.let_go_unused() {
            Ok(count) => {
                if count > 0 {
                    tracing::info!(
                        "tierstore: hand-off: the new cache let go of {count} entries for the \
                         instance that took over"
                    );
                }
                count
            }
            Err(why) => {
                tracing::warn!(
                    "tierstore: hand-off: the new cache let go of its unused entries, one of \
                     whose journals was not folded (its next open replays it): {why}"
                );
                0
            }
        }
    }

    /// [`ServeError::Handed`] once the trees are handed over.
    pub(super) fn refuse_handed(&self) -> Result<(), ServeError> {
        if self.is_handed() {
            return Err(ServeError::Handed);
        }
        Ok(())
    }
}
