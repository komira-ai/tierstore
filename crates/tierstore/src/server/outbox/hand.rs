//! The outbox at a hand-over of the cache lock (`docs/design/ack-levels.md` 6.5; slice 6 of
//! section 16): only the process that holds the lock orders the outbox, so the one that hands it
//! over stops writing behind and copying, and leaves its lane files durable and its passing
//! written for the process that takes the lock and replays them.
//!
//! - [`Outbox::stop`]: from now on every write is [`super::Reserve::NotOwner`] (the S3 front
//!   answers it `503 SlowDown`), and the copier starts no copy; the writes on their way and the
//!   copies in flight go on. Called at the `ready` of a hand-over (`LocalCache::hand_writes`).
//! - [`Outbox::lose`]: the cache lost its lock (its file was replaced). As [`Outbox::stop`], and
//!   from then on the outbox writes no floor, removes no lane file and syncs nothing: the process
//!   that takes the lock may be replaying the directory already. A settling that began before
//!   ends before the loss is taken (`node/disk.rs`), and the outbox stops only then, so an outbox
//!   that says it is stopped has its last floor on the disk. A write that was on its way still
//!   appends its record, which a replay reads as any other. What passed is found again by the
//!   next process (a create-only copy that landed is found the same).
//! - [`Outbox::hand_over`]: stops the outbox if it was not, waits until no write holds a slot
//!   (each has written its record or given it up), syncs every lane file written (a `page` record
//!   is durable from here, as a `disk` one is), waits until the copier's copies in flight have
//!   answered or were cut (the loop's future dropped, at the end of the drain), and settles what
//!   passed, so that the floor on the disk is the newest, and then writes one last report
//!   (`report.rs`): the loop writes none once the outbox is stopped, and the losses recorded and
//!   the records passed since its last report would be named by no report. The process that
//!   takes the cache lock reads that report and names every loss of this one once. Nothing is
//!   written if the loop has not read the last report, or the outbox lost the lock; a put that
//!   fails is logged and the hand-over goes on. Called before the lock is passed
//!   (`LocalCache::writes_ended`); a second call does nothing more.
//!
//! One residual remains, as with any client that retries after a timeout: a copy the upstream
//! took whose answer never came (cut by its request's timeout or by the drain) may still apply
//! after the next process has sent a later record of the key.

use super::{Outbox, joined};
use crate::blocking;

impl Outbox {
    /// From now on every write is [`super::Reserve::NotOwner`] and the copier starts no copy: the
    /// writes on their way and the copies in flight go on.
    pub(crate) fn stop(&self) {
        self.shared.state().stopped = true;
        self.copier.stop();
    }

    /// [`Outbox::stop`], and from now on no floor is written, no lane file removed and nothing
    /// synced: the cache lost its lock. A settling in flight ends first, so this waits for it:
    /// call it off the runtime's threads.
    pub(crate) fn lose(&self) {
        self.shared.take_loss();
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
        let lost = self.shared.state().lost;
        if !lost {
            crate::server::outbox::report::last_report(self).await;
        }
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

    /// Whether this outbox took the loss of its cache's lock ([`Outbox::lose`]).
    #[cfg(test)]
    pub(crate) fn is_lost(&self) -> bool {
        self.shared.state().lost
    }

    /// Whether this outbox takes writes: it was not stopped. The report is written only while it
    /// does.
    pub(crate) fn takes_writes(&self) -> bool {
        !self.shared.state().stopped
    }
}
