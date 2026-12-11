//! The outbox a cache's S3 front writes behind into (`docs/design/ack-levels.md`, sections 3 and
//! 6.5): it sits beside the cache, under the cache's lock, and only the process that holds the
//! lock orders it.
//!
//! - A cache that holds the lock at start opens and attaches the outbox then
//!   ([`LocalCache::open_outbox`]); one that waits read-only opens it when it takes the lock, at a
//!   tick or at its predecessor's `written` ([`LocalCache::run_outbox`]), and replays what its
//!   predecessor left.
//! - Its copier runs while the cache holds the lock. At a hand-over the cache stops the outbox's
//!   writes and copies at `ready` and hands the outbox over before `written` (`handing.rs`); a
//!   cache that loses its lock stops the outbox for the rest of the process, and writes no floor
//!   and removes no lane file from then on (`Outbox::lose`). An outbox whose open ends after the
//!   cache let its lock go is not attached (`LocalCache::attach_outbox`).
//! - A process whose cache does not own an outbox that takes writes, while its settings have one,
//!   writes no key under an open prefix ([`LocalCache::unowned_open`]): the S3 front answers
//!   `503 SlowDown`, since the outbox's owner may hold a record of the key that the write would
//!   go around.

use std::sync::Arc;

use tokio::sync::Notify;

use super::{LocalCache, Mode};
use crate::server::outbox::LaneError;
use crate::server::outbox::files::{DirLaneFiles, LaneFiles};
use crate::server::outbox::node::{OpenPrefix, Outbox};
use crate::{Backend, SystemClock, TokioSleeper, blocking};

impl LocalCache {
    /// Opens the outbox of [`CacheConfig::outbox`](super::CacheConfig::outbox), if the settings
    /// have one and this cache holds its lock, and attaches it: the replay of its directory, if
    /// one is there, is copied to the upstream through this cache. A cache that waits read-only
    /// opens none here: [`run_outbox`](Self::run_outbox) opens it when the cache takes the lock.
    ///
    /// # Errors
    /// The directory cannot be listed or replayed, or its floor file does not read.
    pub(in crate::server) async fn open_outbox(&self) -> Result<(), LaneError> {
        let Some(settings) = self.config().outbox.clone() else {
            return Ok(());
        };
        if self.mode() != Mode::ReadWrite {
            tracing::info!(
                "tierstore: outbox: not opened yet: the cache does not hold its lock; it is opened when the cache takes it"
            );
            return Ok(());
        }
        let files: Arc<dyn LaneFiles> = Arc::new(DirLaneFiles::new(settings.path.clone()));
        let upstream: Arc<dyn Backend> = Arc::new(self.clone());
        let opened = blocking::work(move || {
            let (clock, sleeper) = (Arc::new(SystemClock), Arc::new(TokioSleeper));
            Outbox::open(files, &settings, upstream, clock, sleeper)
        })
        .await;
        let outbox = opened.map_err(|error| LaneError::Dir {
            source: std::io::Error::other(error.to_string()),
        })??;
        // Refused, and said on stderr, when the cache handed its lock over or lost it meanwhile.
        let _ = self.attach_outbox(Arc::new(outbox));
        Ok(())
    }

    /// Runs the outbox of the settings until `halt` is notified: once the cache holds its lock it
    /// opens the outbox, if [`open_outbox`](Self::open_outbox) has not, and runs its copier
    /// ([`Outbox::run`]) until the copier is stopped, at a hand-over (`handing.rs`) or when the
    /// cache loses the lock, which stops the outbox here. An outbox that does not open is said on
    /// stderr; the process then writes no key under an open prefix until it is started again.
    pub(in crate::server) async fn run_outbox(&self, halt: &Notify) {
        if self.config().outbox.is_none() {
            return;
        }
        let mut modes = self.watch_mode();
        let outbox = loop {
            if let Some(outbox) = self.outbox() {
                break Arc::clone(outbox);
            }
            if *modes.borrow_and_update() == Mode::ReadWrite {
                if let Err(error) = self.open_outbox().await {
                    tracing::error!(
                        "tierstore: outbox: not opened at the take of the cache lock: {error}; no key under an open prefix is written until the process starts again"
                    );
                    return;
                }
                continue;
            }
            // The cache holds the mode's sender, so the wait ends only with a change.
            tokio::select! {
                biased;
                () = halt.notified() => return,
                _ = modes.changed() => {}
            }
        };
        let losing = async {
            loop {
                if *modes.borrow_and_update() == Mode::ReadOnly {
                    // A hand-over stopped the outbox at `ready` (`hand_writes`), and hands it
                    // over before `written`: its copies in flight end the run.
                    if !self.is_handed() {
                        tracing::warn!(
                            "tierstore: outbox: the cache lost its lock: the outbox takes no write and starts no copy until the process starts again"
                        );
                        outbox.lose();
                    }
                    break;
                }
                let _ = modes.changed().await;
            }
            // The copier ends the run once its copies in flight have answered.
            std::future::pending::<()>().await;
        };
        tokio::select! {
            () = outbox.run(halt) => {}
            () = losing => {}
        }
    }

    /// The outbox, if one is attached: read from by the S3 front whether or not it takes writes.
    pub(in crate::server) fn outbox(&self) -> Option<&Arc<Outbox>> {
        self.inner.outbox.get()
    }

    /// The outbox this process writes behind into: attached, and the cache holds its lock. (An
    /// outbox stopped at a hand-over's `ready` refuses the write itself, `Reserve::NotOwner`.)
    pub(in crate::server) fn owned_outbox(&self) -> Option<&Arc<Outbox>> {
        let outbox = self.outbox()?;
        (self.mode() == Mode::ReadWrite).then_some(outbox)
    }

    /// The open prefix of the settings `key` is under, when this process may not write it: the
    /// settings have an outbox that this process does not own ([`owned_outbox`](Self::owned_outbox)).
    pub(in crate::server) fn unowned_open(&self, key: &str) -> Option<&OpenPrefix> {
        let open = self.config().outbox.as_ref()?.open_for(key)?;
        self.owned_outbox().is_none().then_some(open)
    }
}
