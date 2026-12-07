//! The attachments made again at a start (`fs.reattach_concurrency`): every pair of tree digest
//! and run the attachments file holds is attached in memory, which reads the tree's manifests
//! (through the cache where the cache does not hold them: a fill is a request of its own, so
//! reading them one tree after the other makes the start as long as the sum of the fills).
//!
//! The trees are read by at most `fs.reattach_concurrency` threads at once, each tree once however
//! many runs attach it, with no lock of the core held: a request that names one of them while it is
//! read waits for that read (`core/memory.rs`), and one that names another is answered. The results
//! are then applied under the lifecycle lock in the order of the file, one thread, so the outcome
//! does not depend on which read finished first; a restore that ends after a successor began to
//! take over (`Core::hold`) makes them in memory only and leaves the file as it is, for the
//! successor, and one that numbers its trees after the hold gives no tree a number (the table is
//! the successor's too): a tree with none is kept, not served. The
//! stall each attachment had in the file is given back to it (`attach.rs`).
//!
//! The FUSE frontend restores before it serves (its kernel keeps the requests of a restart and has
//! no timeout). The NFS frontend restores behind the serving ([`Core::restore_behind`]): its
//! clients' kernel marks the mount dead once the server has not answered for the dead timeout, and
//! a restore that reads trees through the cache can take longer than that, the more so in the next
//! image of a process, whose cache takes the write role only once its start is done. A tree
//! whose run attachment is not made yet is served all the same: every inode resolves through the
//! table of tree numbers, read again for this boot, and a lookup that names a tree attaches it
//! implicitly. Until the restore ends, an attach and a detach of a run wait for it
//! ([`Core::wait_restored`]), so that none is undone by the restore's own.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use crate::tree_manifest::TreeDigest;

use super::{Core, locked};

/// A restore behind the serving, while it runs: the trees of the file it attaches again, which the
/// announcement tells the cache as attached (`core/live.rs`), and what an attach and a detach of a
/// run wait on.
#[derive(Debug, Default)]
pub(in crate::server::treefs) struct Restoring {
    /// The trees of the file while a restore runs; none when no restore runs.
    trees: Mutex<Option<Vec<TreeDigest>>>,
    /// Told when the restore ends.
    ended: Condvar,
    /// The threads that wait for the restore now, for the tests that wait for a request to wait.
    #[cfg(test)]
    waiting: std::sync::atomic::AtomicUsize,
}

/// A thread that waits for the restore, counted while it lives.
#[cfg(test)]
struct Waiting<'a>(&'a Restoring);

#[cfg(test)]
impl<'a> Waiting<'a> {
    fn of(restoring: &'a Restoring) -> Self {
        let _ = restoring
            .waiting
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Self(restoring)
    }
}

#[cfg(test)]
impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        let _ = self
            .0
            .waiting
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Restoring {
    /// A restore of `trees` runs from now on.
    fn begin(&self, trees: Vec<TreeDigest>) {
        *self.trees.lock().unwrap_or_else(PoisonError::into_inner) = Some(trees);
    }

    /// The restore has ended: the waiters go on.
    fn end(&self) {
        *self.trees.lock().unwrap_or_else(PoisonError::into_inner) = None;
        self.ended.notify_all();
    }

    /// Returns once no restore runs.
    fn wait(&self) {
        let trees = self.trees.lock().unwrap_or_else(PoisonError::into_inner);
        #[cfg(test)]
        let _waiting = Waiting::of(self);
        let _trees = self
            .ended
            .wait_while(trees, |trees| trees.is_some())
            .unwrap_or_else(PoisonError::into_inner);
    }

    /// Returns once no restore runs, or `at_most` has passed.
    fn wait_for(&self, at_most: std::time::Duration) {
        let trees = self.trees.lock().unwrap_or_else(PoisonError::into_inner);
        #[cfg(test)]
        let _waiting = Waiting::of(self);
        let _trees = self
            .ended
            .wait_timeout_while(trees, at_most, |trees| trees.is_some())
            .unwrap_or_else(PoisonError::into_inner);
    }

    /// The trees of the file while a restore runs, else none.
    pub(super) fn trees(&self) -> Vec<TreeDigest> {
        self.trees
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .unwrap_or_default()
    }

    /// Whether a restore runs.
    fn running(&self) -> bool {
        self.trees
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    }
}

/// Ends the restore of the [`Restoring`] it holds when it is dropped.
struct Ended<'a>(&'a Restoring);

impl Drop for Ended<'_> {
    fn drop(&mut self) {
        self.0.end();
    }
}

impl Core {
    /// Attaches again what the attachments file held before a restart: each pair of tree digest
    /// and run whose tree can be read is attached in memory, and the file is written once at the
    /// end. A pair that cannot be attached now is kept in the file, not served, until its run
    /// attaches again or is detached. At most `concurrency` trees are read at once (at least one).
    /// The trees are read with no lock of the core held; a restore that ends while a successor
    /// takes over writes no file, and one that begins while it does numbers no tree (module docs).
    pub(in crate::server::treefs) fn restore(
        &self,
        saved: Vec<(TreeDigest, String)>,
        concurrency: usize,
    ) {
        let numbered: Vec<(TreeDigest, String, Result<u64, String>)> = {
            let _lifecycle = locked(&self.lifecycle);
            // Under a hold the table is the successor's: a tree with no number yet is not given
            // one here, and is kept, not served, as one that cannot be read is.
            let held = self.is_held();
            saved
                .into_iter()
                .map(|(digest, run)| {
                    let number = if held {
                        self.table.find(&digest).ok_or_else(|| {
                            "a successor is taking over, and only it may number a tree".to_owned()
                        })
                    } else {
                        self.table
                            .number_of(&digest)
                            .map_err(|error| error.to_string())
                    };
                    (digest, run, number)
                })
                .collect()
        };
        let mut seen = HashSet::new();
        let trees: Vec<(u64, TreeDigest)> = numbered
            .iter()
            .filter_map(|(digest, _, number)| number.as_ref().ok().map(|number| (*number, *digest)))
            .filter(|(number, _)| seen.insert(*number))
            .collect();
        let failed = self.load_all(&trees, concurrency);
        // A tree read here may have been freed since by the sweep of idle trees (no lock was held
        // while it was read): it is attached all the same, and read again into memory by the
        // first request that names it (`core/memory.rs`).
        let _lifecycle = locked(&self.lifecycle);
        // The stalls the file gave, which nothing but a restore reads.
        let stalls = self.state().attachments.saved_stalls();
        for (digest, run, number) in numbered {
            let outcome = number.and_then(|number| match failed.get(&number) {
                Some(why) => Err(why.clone()),
                None => Ok(number),
            });
            let mut state = self.state();
            match outcome {
                Ok(number) => {
                    // Past the bound of the attachments, the pair is kept in the file, not served.
                    if state.attachments.add(&run, number, digest).is_err() {
                        tracing::warn!(
                            "tierstore fs: not attaching {digest} for {run} again: the mount \
                             holds the most attachments it keeps"
                        );
                        state.attachments.keep(&run, digest);
                    }
                }
                Err(why) => {
                    tracing::warn!("tierstore fs: not attaching {digest} for {run} again: {why}");
                    state.attachments.keep(&run, digest);
                }
            }
            if let Some(ms) = stalls.get(&(digest.to_string(), run.clone())) {
                state.attachments.carry(&run, digest, *ms);
            }
        }
        // While a successor takes over (`Core::hold`) the file is its to read: the attachments
        // are made in memory, for a hand-over that does not complete, and the file is left.
        if self.is_held() {
            tracing::warn!(
                "tierstore fs: the attachments of the file were made again while a successor \
                 takes over: the file is left as it is, for it"
            );
            return;
        }
        let snapshot = self.state().attachments.snapshot();
        if let Err(why) = self.write_attachments(&snapshot) {
            tracing::warn!("tierstore fs: cannot write the attachments file: {why}");
        }
    }

    /// [`Core::restore`] on a thread of its own, behind the serving (module docs). From the call
    /// on, an attach and a detach of a run wait for it ([`Core::wait_restored`]), and the
    /// announcement tells the cache the trees of the file as attached until it ends, so that the
    /// pins of a tree it is still to attach are not taken away.
    ///
    /// # Errors
    /// What the system said when the thread could not be started: the start fails then.
    pub(in crate::server::treefs) fn restore_behind(
        self: &Arc<Self>,
        saved: Vec<(TreeDigest, String)>,
        concurrency: usize,
    ) -> std::io::Result<()> {
        self.restoring
            .begin(saved.iter().map(|(digest, _)| *digest).collect());
        let core = Arc::clone(self);
        let started = std::thread::Builder::new()
            .name("fs-restore".to_owned())
            .spawn(move || {
                let restored = saved.len();
                let start = core.now();
                {
                    // Ended however the restore ends, a panic included: nothing waits for ever.
                    let _ended = Ended(&core.restoring);
                    core.restore(saved, concurrency);
                }
                tracing::info!(
                    "tierstore fs: making the {restored} attachments of the file again behind \
                     the serving took {} ms",
                    core.now().saturating_sub(start)
                );
            });
        // A thread that cannot be started fails the start, which drops the core.
        started.map(drop)
    }

    /// Returns once no restore runs behind the serving: what an attach and a detach of a run do
    /// first.
    pub(super) fn wait_restored(&self) {
        self.restoring.wait();
    }

    /// Whether a restore runs behind the serving.
    pub(in crate::server::treefs) fn is_restoring(&self) -> bool {
        self.restoring.running()
    }

    /// Returns once no restore runs behind the serving, or `at_most` has passed: for a request
    /// that must look at something else between its waits (the control socket's gate,
    /// `control.rs`).
    pub(in crate::server::treefs) fn wait_restored_for(&self, at_most: std::time::Duration) {
        self.restoring.wait_for(at_most);
    }

    /// How many threads wait for the restore behind the serving now.
    #[cfg(test)]
    pub(in crate::server::treefs) fn restore_waiters(&self) -> usize {
        self.restoring
            .waiting
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Writes the attachments file when a successor is to take over (`on`) and an attachment has a
    /// stall, so that the successor reads the time the runs' opens waited here (`Core::hold`). The
    /// caller holds the lifecycle lock.
    pub(super) fn hand_stall_over(&self, on: bool) {
        let snapshot = {
            let state = self.state();
            (on && state.attachments.has_stall()).then(|| state.attachments.snapshot())
        };
        if let Some(Err(why)) = snapshot.map(|snapshot| self.write_attachments(&snapshot)) {
            tracing::warn!("tierstore fs: cannot write the attachments file: {why}");
        }
    }

    /// Reads `trees` into memory, `concurrency` at a time; the reason for each that could not be
    /// read, by number.
    fn load_all(&self, trees: &[(u64, TreeDigest)], concurrency: usize) -> HashMap<u64, String> {
        let next = AtomicUsize::new(0);
        let failed = std::sync::Mutex::new(HashMap::new());
        let worker = || {
            while let Some(&(number, digest)) = trees.get(next.fetch_add(1, Ordering::Relaxed)) {
                if let Err(error) = self.load_unless_loaded(number, digest) {
                    let _ = locked(&failed).insert(number, error.to_string());
                }
            }
        };
        std::thread::scope(|scope| {
            for _ in 1..concurrency.clamp(1, trees.len().max(1)) {
                let _ = scope.spawn(worker);
            }
            worker();
        });
        failed
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(test)]
#[path = "restore_tests.rs"]
mod tests;
