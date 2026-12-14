//! The outbox a cache's S3 front writes behind into (`docs/design/ack-levels.md`, sections 3 and
//! 6.5): it sits beside the cache, under the cache's lock, and only the process that holds the
//! lock orders it. Its bounds are accounts of the process's resource manager.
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
//! - The peer channel of the settings (`peer_listen`, `peer_key_file`; `server::peer`) is opened with
//!   the outbox (its key file read, its socket bound with `SO_REUSEPORT`, so that the process that
//!   takes the lock at a hand-over can bind the address while the one before still holds it) and
//!   served while the outbox runs: it closes when the run ends, at a stop, a hand-over or a lost
//!   lock. A key file that cannot be read, or an address that cannot be bound, fails the open as
//!   any other open failure does.
//! - A process whose cache does not own an outbox that takes writes, while its settings have one,
//!   writes no key under an open prefix ([`LocalCache::unowned_open`]): the S3 front answers
//!   `503 SlowDown`, since the outbox's owner may hold a record of the key that the write would
//!   go around.
//!
//! **The budget check** (7.3): the outbox refuses a `budget` larger than the size of its file
//! system less the cache's `budget` when the two share one file system (the size alone when they
//! do not), so that its bound is reached before the disk is full. It runs each time the outbox is
//! opened, on the file system of the outbox's directory, or of the nearest directory above it that
//! is there (the directory is made by the first write behind).

use std::io;
use std::path::Path;
use std::sync::Arc;

use tierstore_limits::Manager;
use tokio::sync::Notify;

use super::{Disk, LocalCache, Mode, locked as lock};
use crate::server::config::fs::volume_of;
use crate::server::outbox::LaneError;
use crate::server::outbox::claims::{BootClock, HandedClaim, MAX_CLAIMS};
use crate::server::outbox::conditions::probe_conditions;
use crate::server::outbox::files::{DirLaneFiles, LaneFiles};
use crate::server::outbox::node::{OpenPrefix, Outbox};
use crate::server::outbox::node_id::NodeId;
use crate::server::peer;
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
    /// opens none here: [`run_outbox`](Self::run_outbox) opens it when the cache takes the lock.
    ///
    /// A prefix with claim segments makes the start probe the upstream first
    /// ([`probe_conditions`]), when the settings have a `state_prefix` to put the probe object
    /// under.
    ///
    /// # Errors
    /// The outbox's budget is more than its file system holds beside the cache, the directory
    /// cannot be listed or replayed, its floor file does not read, or the upstream lacks a
    /// condition a prefix with claim segments needs (the error names it).
    pub(in crate::server) async fn open_outbox(&self, manager: Manager) -> Result<(), LaneError> {
        let Some(mut settings) = self.config().outbox.clone() else {
            return Ok(());
        };
        if self.mode() != Mode::ReadWrite {
            tracing::info!(
                "tierstore: outbox: not opened yet: the cache does not hold its lock; it is opened when the cache takes it"
            );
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
        // The claim objects are read and written with conditions this cache does not pass on: on
        // its upstream itself.
        let store = Arc::clone(&self.inner.upstream);
        // A prefix with claim segments needs the upstream to do what the claims and the fence of
        // generations rest on: asked once, on the same store, before anything is opened.
        if settings
            .open
            .iter()
            .any(|open| open.claim_segments.is_some())
            && let Some(state) = &settings.state_prefix
        {
            // The probe object is named by the node's id if the outbox directory keeps one, and by
            // a fresh nonce at a first start, so that the probe makes nothing in the directory.
            let kept = Arc::clone(&files);
            let node = blocking::work(move || NodeId::read_in(kept.as_ref()))
                .await
                .map_err(|error| LaneError::Dir {
                    source: std::io::Error::other(error.to_string()),
                })??;
            let name = node.map_or_else(crate::lease::new_nonce, |id| id.to_string());
            let key = format!("{state}probe/{name}");
            probe_conditions(&*store, &key).await?;
        }
        // The peer key is read and the peer socket bound last, so that no socket is held while
        // an earlier step can still fail; a socket bound with no `peer_advertise` names the
        // address it got.
        let channel = peer::open(&mut settings.peer).await?;
        let opened = blocking::work(move || {
            let (clock, sleeper) = (Arc::new(SystemClock), Arc::new(TokioSleeper));
            Outbox::open(files, &settings, upstream, clock, sleeper, manager)
                .map(|outbox| outbox.with_claims(store, Arc::new(BootClock)))
        })
        .await;
        let outbox = opened.map_err(|error| LaneError::Dir {
            source: std::io::Error::other(error.to_string()),
        })??;
        outbox.peers().install(channel);
        outbox.adopt_claims(self.take_handed_claims());
        // Refused, and said on stderr, when the cache handed its lock over or lost it meanwhile.
        let _ = self.attach_outbox(Arc::new(outbox));
        Ok(())
    }

    /// Keeps the claims a hand-over passed on (`handoff::written`) for the outbox this cache opens
    /// when it takes the lock: at most [`MAX_CLAIMS`].
    pub(in crate::server) fn keep_handed_claims(&self, handed: Vec<HandedClaim>) {
        let mut kept = lock(&self.inner.handed_claims);
        let room = MAX_CLAIMS.saturating_sub(kept.len());
        kept.extend(handed.into_iter().take(room));
    }

    /// The claims a hand-over passed on, taken.
    fn take_handed_claims(&self) -> Vec<HandedClaim> {
        std::mem::take(&mut *lock(&self.inner.handed_claims))
    }

    /// The live claims of this cache's outbox, with their deadlines: what a hand-over passes on.
    pub(in crate::server) fn handed_claims(&self) -> Vec<HandedClaim> {
        self.outbox()
            .map(|outbox| outbox.claims().handed())
            .unwrap_or_default()
    }

    /// Runs the outbox of the settings until `halt` is notified: once the cache holds its lock it
    /// opens the outbox on `manager`, if [`open_outbox`](Self::open_outbox) has not, and runs its copier
    /// ([`Outbox::run`]) until the copier is stopped, at a hand-over (`handing.rs`) or when the
    /// cache loses the lock, which stops the outbox here. An outbox that does not open is said on
    /// stderr; the process then writes no key under an open prefix until it is started again.
    pub(in crate::server) async fn run_outbox(&self, halt: &Notify, manager: &Manager) {
        if self.config().outbox.is_none() {
            return;
        }
        let mut modes = self.watch_mode();
        let outbox = loop {
            if let Some(outbox) = self.outbox() {
                break Arc::clone(outbox);
            }
            if *modes.borrow_and_update() == Mode::ReadWrite {
                if let Err(error) = self.open_outbox(manager.clone()).await {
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
                        // It waits for a settling in flight: on a thread of its own, once in
                        // the life of the process, so no full lane of the blocking pool delays
                        // it. `lose` does not fail; a panic of it is said by the panic hook.
                        let outbox = Arc::clone(&outbox);
                        let _ = blocking::own_thread("ts-outbox-lose", move || outbox.lose()).await;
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
            () = peer::serve(self, &outbox) => {}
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
