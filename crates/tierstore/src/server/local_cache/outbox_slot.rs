//! The outbox a cache's S3 front writes behind into (`docs/design/ack-levels.md`, section 3): it
//! sits beside the cache, under the cache's lock, and is opened and attached once the cache holds
//! the lock (`server::outbox::node`).

use std::sync::Arc;

use super::{LocalCache, Mode};
use crate::server::outbox::LaneError;
use crate::server::outbox::files::{DirLaneFiles, LaneFiles};
use crate::server::outbox::node::Outbox;
use crate::{Backend, SystemClock, TokioSleeper, blocking};

impl LocalCache {
    /// Opens the outbox of [`CacheConfig::outbox`](super::CacheConfig::outbox), if the settings
    /// have one and this cache holds its lock, and attaches it: the replay of its directory, if
    /// one is there, is copied to the upstream through this cache. A cache that waits read-only
    /// has none, and writes through. No prefix is open to it while `writers = "node"` is refused at
    /// load, so it takes no write.
    ///
    /// # Errors
    /// The directory cannot be listed or replayed, or its floor file does not read.
    pub(in crate::server) async fn open_outbox(&self) -> Result<(), LaneError> {
        let Some(settings) = self.config().outbox.clone() else {
            return Ok(());
        };
        if self.mode() != Mode::ReadWrite {
            tracing::info!("tierstore: outbox: not opened: the cache does not hold its lock");
            return Ok(());
        }
        let files: Arc<dyn LaneFiles> = Arc::new(DirLaneFiles::new(settings.path.clone()));
        let upstream: Arc<dyn Backend> = Arc::new(self.clone());
        let opened = blocking::work(move || {
            let (clock, sleeper) = (Arc::new(SystemClock), Arc::new(TokioSleeper));
            Outbox::open(files, &settings, Vec::new(), upstream, clock, sleeper)
        })
        .await;
        let outbox = opened.map_err(|error| LaneError::Dir {
            source: std::io::Error::other(error.to_string()),
        })??;
        self.attach_outbox(Arc::new(outbox));
        Ok(())
    }

    /// Makes `outbox` the one the S3 front writes behind into. Once only: whether this call
    /// attached it (`false` if one was attached already).
    pub(in crate::server) fn attach_outbox(&self, outbox: Arc<Outbox>) -> bool {
        self.inner.outbox.set(outbox).is_ok()
    }

    /// The outbox, if one is attached.
    pub(in crate::server) fn outbox(&self) -> Option<&Arc<Outbox>> {
        self.inner.outbox.get()
    }
}
