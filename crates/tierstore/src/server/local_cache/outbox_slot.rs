//! The outbox a cache's S3 front writes behind into (`docs/design/ack-levels.md`, section 3): it
//! sits beside the cache, under the cache's lock, and is opened and attached once the cache holds
//! the lock (`server::outbox::node`). Its bounds are accounts of the process's resource manager.
//!
//! **The start's budget check** (7.3): the outbox refuses a `budget` larger than the size of its
//! file system less the cache's `budget` when the two share one file system (the size alone when
//! they do not), so that its bound is reached before the disk is full. It runs once, at start, on
//! the file system of the outbox's directory, or of the nearest directory above it that is there
//! (the directory is made by the first write behind).

use std::io;
use std::path::Path;
use std::sync::Arc;

use tierstore_limits::Manager;

use super::{Disk, LocalCache, Mode};
use crate::server::config::fs::volume_of;
use crate::server::outbox::LaneError;
use crate::server::outbox::files::{DirLaneFiles, LaneFiles};
use crate::server::outbox::node::Outbox;
use crate::{Backend, SystemClock, TokioSleeper, blocking};

/// What is left of a file system of `total` bytes for an outbox beside a cache of `cache_budget`
/// bytes, which counts only when the two share the file system (`shared`).
fn room_of(total: u64, cache_budget: u64, shared: bool) -> (u64, u64) {
    let cache = if shared { cache_budget } else { 0 };
    (total.saturating_sub(cache), cache)
}

/// The size of the file system of `path`, or of the nearest directory above it that is there.
fn size_of(disk: &dyn Disk, path: &Path) -> io::Result<u64> {
    let there = path
        .ancestors()
        .find(|above| above.exists())
        .unwrap_or(path);
    disk.space(there).map(|space| space.total)
}

/// Refuses an outbox `budget` in `outbox` larger than its file system holds beside the cache of
/// `cache_budget` bytes in `cache` (see the module).
fn check_budget(
    disk: &dyn Disk,
    outbox: &Path,
    budget: u64,
    cache: &Path,
    cache_budget: u64,
) -> Result<(), LaneError> {
    let total = size_of(disk, outbox).map_err(|source| LaneError::Dir { source })?;
    let shared = volume_of(outbox).map_err(|source| LaneError::Dir { source })?
        == volume_of(cache).map_err(|source| LaneError::Dir { source })?;
    let (room, cache) = room_of(total, cache_budget, shared);
    if budget > room {
        return Err(LaneError::Budget {
            budget,
            total,
            cache,
            room,
        });
    }
    Ok(())
}

impl LocalCache {
    /// Opens the outbox of [`CacheConfig::outbox`](super::CacheConfig::outbox), if the settings
    /// have one and this cache holds its lock, and attaches it: the replay of its directory, if
    /// one is there, is copied to the upstream through this cache. A cache that waits read-only
    /// has none, and writes through. No prefix is open to it while `writers = "node"` is refused at
    /// load, so it takes no write.
    ///
    /// # Errors
    /// The outbox's budget is more than its file system holds beside the cache, the directory
    /// cannot be listed or replayed, or its floor file does not read.
    pub(in crate::server) async fn open_outbox(&self, manager: Manager) -> Result<(), LaneError> {
        let Some(settings) = self.config().outbox.clone() else {
            return Ok(());
        };
        if self.mode() != Mode::ReadWrite {
            tracing::info!("tierstore: outbox: not opened: the cache does not hold its lock");
            return Ok(());
        }
        let config = self.config();
        let (outbox, budget) = (&settings.path, settings.budget);
        check_budget(
            &*self.inner.disk,
            outbox,
            budget,
            &config.path,
            config.budget,
        )?;
        let files: Arc<dyn LaneFiles> = Arc::new(DirLaneFiles::new(settings.path.clone()));
        let upstream: Arc<dyn Backend> = Arc::new(self.clone());
        let opened = blocking::work(move || {
            let (clock, sleeper) = (Arc::new(SystemClock), Arc::new(TokioSleeper));
            Outbox::open(
                files,
                &settings,
                Vec::new(),
                upstream,
                clock,
                sleeper,
                manager,
            )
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
