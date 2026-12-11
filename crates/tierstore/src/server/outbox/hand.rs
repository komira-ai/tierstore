//! The outbox at a hand-over of the cache lock (`docs/design/ack-levels.md` 6.5; slice 6 of
//! section 16): only the process that holds the lock orders the outbox, so the one that hands it
//! over stops writing behind and copying, and leaves its lane files durable and its passing
//! written for the process that takes the lock and replays them.
//!
//! - [`Outbox::stop`]: from now on every write is [`super::Reserve::NotOwner`] (the S3 front
//!   answers it `503 SlowDown`), and the copier starts no copy; the writes on their way and the
//!   copies in flight go on. Called at the `ready` of a hand-over (`LocalCache::hand_writes`).
//! - [`Outbox::lose`]: the cache lost its lock (its file was replaced). As [`Outbox::stop`], and
//!   from then on the outbox makes no lane file ahead, writes no floor, removes no lane file and
//!   syncs nothing: the process that takes the lock may be replaying the directory already. A
//!   settling that was writing into the directory when the lock was lost ends its writes before
//!   [`Outbox::lose`] returns; one that had not begun them makes none. A write that was on its
//!   way still appends its record, which a replay reads as any other. What passed is found again
//!   by the next process (a create-only copy that landed is found the same).
//! - [`Outbox::hand_over`]: stops the outbox if it was not, waits until no write holds a slot
//!   (each has written its record or given it up), syncs every lane file written (a `page` record
//!   is durable from here, as a `disk` one is), waits until the copier's copies in flight have
//!   answered or were cut (the loop's future dropped, at the end of the drain), and settles what
//!   passed, so that the floor on the disk is the newest. Called before the lock is passed
//!   (`LocalCache::writes_ended`); a second call does nothing more.
//!
//! One residual remains, as with any client that retries after a timeout: a copy the upstream
//! took whose answer never came (cut by its request's timeout or by the drain) may still apply
//! after the next process has sent a later record of the key.

use std::sync::Arc;

use super::{Outbox, joined, lock};
use crate::blocking;

impl Outbox {
    /// From now on every write is [`super::Reserve::NotOwner`] and the copier starts no copy: the
    /// writes on their way and the copies in flight go on.
    pub(crate) fn stop(&self) {
        self.shared.state().stopped = true;
        self.copier.stop();
    }

    /// [`Outbox::stop`], and from now on no lane file is made ahead, no floor written, no lane
    /// file removed and nothing synced: the cache lost its lock. Returns once a settling that was
    /// writing into the directory has ended its writes; it waits for them on a thread of its own,
    /// as a call made once in the life of the process (`blocking::own_thread`).
    pub(crate) async fn lose(&self) {
        self.shared.state().lost = true;
        let shared = Arc::clone(&self.shared);
        // A thread that could not start or run leaves a settling in progress, if any, to end its
        // writes; one not yet at them sees `lost` and makes none.
        let _ = blocking::own_thread("ts-outbox-lose", move || drop(lock(&shared.disk))).await;
        self.stop();
    }

    /// Hands the outbox over to the process that takes the cache lock next (see the module):
    /// returns once no write is on its way, every lane file written is synced, no copy is in
    /// flight, and what passed is settled.
    pub(crate) async fn hand_over(&self) {
        self.stop();
        self.slots_freed().await;
        let lost = self.shared.state().lost;
        if !lost && let Some(lanes) = self.shared.lanes_now() {
            let synced = joined(blocking::work(move || lanes.sync_written()).await);
            if let Err(error) = synced {
                tracing::error!(
                    "tierstore: outbox: the hand-over could not sync the lane files ({error}): \
                     a power loss before the next sync may lose the page records written since \
                     the last good one"
                );
            }
        }
        self.copier.stopped().await;
        self.settle().await;
        let (first, left) = {
            let mut state = self.shared.state();
            let first = !std::mem::replace(&mut state.handed, true);
            (first, state.held.len())
        };
        if first {
            tracing::info!(
                "tierstore: outbox: handed over: the lane files are synced and no copy is in \
                 flight; {left} records not yet passed are left for the process that takes the \
                 cache lock"
            );
        }
    }

    /// Returns once no write holds a slot.
    async fn slots_freed(&self) {
        loop {
            let freed = self.shared.freed.notified();
            tokio::pin!(freed);
            freed.as_mut().enable();
            if self.shared.state().reserved == 0 {
                return;
            }
            freed.await;
        }
    }

    /// Whether this outbox takes writes: it was not stopped.
    #[cfg(test)]
    pub(crate) fn takes_writes(&self) -> bool {
        !self.shared.state().stopped
    }
}
