//! The provider's side of the trees served from the read path of a cache node over an S3 cold store
//! (`[cache]`'s or its local cache's; `local_cache::served`; `docs/design/fetch-cache-serve.md`,
//! 4.6, 5.3, 5.6, 6 and 7), on Linux and macOS alike.
//!
//! A tree placed from its L2 sidecar on a node whose cache has the read path is served from it:
//! the provider tells the read path which source holds the tree, at the source's path. Unless
//! `trees.prepare_prefetch` is `none`, the preparation then opens the tree's session (every pack
//! held, the tree's bytes reserved from the evictor's admission) and asks the planner's ensures at
//! class `prepare`, before the `Mount` is answered; with `none`, the first `Mount` of the tree
//! opens the session, and nothing is ensured.
//!
//! A tree the read path serves is read only through its session: one that could not be opened is
//! never left to a path that serves it with no session. A `Mount` of its source is answered
//! `UNAVAILABLE`, and the next `Mount` tries again. A list that is not an image of its tree is
//! `read_failed`, and its sidecar is read again by a new preparation; any other failure (the
//! admission refused the tree's bytes, a pack could not be opened, the image's file could not be
//! made) may pass, and is `store_failed`: the preparation is begun again by the next `Mount`
//! (`Unmade`), or, with `none`, the source stays held and the next `Mount` opens the session again.
//!
//! A `Mount` of a source whose tree was lost is answered `UNAVAILABLE` with a reason that begins
//! with the cause `tree-lost`, counted as `tree_gone`, and the source is prepared again.
//!
//! The tree store's placement is made as before for every tree, so the node's mount finds the
//! tree's directory at the source's path; the read path serves the reads of its files.
//!
//! The read path's record of which source holds which tree lives in this process alone. A process
//! that took the node over from another (a hand-over, `docs/design/one-service.md`) finds the
//! placements its predecessor made in the tree store, and [`resume`] tells the read path of each:
//! when the provider starts, and again each time the cache takes the write role, after the tree
//! store has read its directory again. For each placed source the read path does not know, it
//! reads the tree's L2 sidecar `cas/l2/<id>` through the cache, checks it whole against the
//! placed tree's id, and records the source as holding it. It opens no session and asks no
//! ensure: the read path holds the tree's groups by name (`served/rebuild.rs`), so the evictor
//! lets none of them go, and the first `Mount` of such a source opens the session, which takes the
//! holds over, or the first open of one of its files in the node's mount does
//! (`treefs/core/served.rs`); as for any served tree, a session that cannot be opened is never left
//! to the path with no session. Until a pass has ended (the first pass of the provider, and the
//! pass of each take of the write role), the read path removes and evicts nothing
//! ([`rebuilding`]). A tree with no sidecar (one placed
//! from its list) is not a tree the read path serves: it is read as before, and remembered as one
//! with no sidecar (module `missing`). A sidecar that is refused or could not be read is not
//! recorded either; the next pass, or the next `Mount` of the source, reads it again.

use std::sync::Arc;

use objstore_s3::s3::RequestClass;
use tierstore_list::TreeListL2;

use super::names::SourceId;
use super::prepare::{Job, gone, read_sidecar};
use super::sources::{Shared, Stage};
use crate::server::local_cache::served::{OpenTimes, Rebuilding, ServeError, ServedTrees};
use crate::server::local_cache::{PrepareStep as Step, Unavailable};

/// What a `Mount` of a served source finds.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Mounted {
    /// The source is served from its session, or not served from the read path.
    Ready,
    /// The source is prepared again, and the `Mount` answered `UNAVAILABLE` with this reason and
    /// these words: its tree is lost, or its list is not an image of the tree.
    Again(Unavailable, String),
    /// The tree's session could not be opened now: why. The source stays held, and the next
    /// `Mount` opens the session again.
    Unmade(String),
}

/// Whether the session of a tree that could not be opened for `why` needs its sidecar read again:
/// its list is not an image of the tree. Any other cause may pass.
#[cfg(target_os = "linux")]
fn list_refused(why: &ServeError) -> bool {
    matches!(why, ServeError::List(_))
}

/// Whether the session of a tree that could not be opened needs its sidecar read again: never
/// where the read path maps no image of a list (macOS).
#[cfg(not(target_os = "linux"))]
fn list_refused(_: &ServeError) -> bool {
    false
}

/// The stage of a preparation whose tree's session could not be opened for `why`: `Failed` if its
/// sidecar is read again, `Unmade` otherwise. The next `Mount` begins it again either way.
fn unopened(why: &ServeError) -> Stage {
    if list_refused(why) {
        Stage::Failed(why.to_string())
    } else {
        Stage::Unmade(why.to_string())
    }
}

/// What a `Mount` finds of a source whose tree's session could not be opened for `why`: prepared
/// again (`read_failed`) if its sidecar is read again, `Unmade` otherwise.
fn mounted_unopened(why: &ServeError) -> Mounted {
    if list_refused(why) {
        Mounted::Again(Unavailable::ReadFailed, why.to_string())
    } else {
        Mounted::Unmade(why.to_string())
    }
}

/// Serves the tree of `job`, placed from its sidecar whose L2 list is `list`, from the read path:
/// the list kept if the tree is served. With `lazy` (`trees.prepare_prefetch = "none"`) no session
/// is opened and nothing is ensured.
///
/// A release of the source ends the opening of the session at once. The release forgot the
/// source in the read path, and with it, once no other source holds the tree, the tree's list,
/// which the mount protocol server reads at each pack's open: an open that went on would have
/// its packs refused as packs the server does not know (`UnknownPack`). Dropping the open lets go
/// of what it holds (its admission, its holds, its client, whose lifeline then hangs up) and of
/// the tree's opening, which another source of the tree may wait for.
///
/// # Errors
/// `Released` when the source is released while the session opens; `Failed` when the tree's list
/// is not an image of the tree; `Unmade` when the session could not be opened otherwise (module
/// docs). The caller forgets the source in the read path if it is still the preparation's.
pub(super) async fn serve(
    shared: &Shared,
    job: &Job,
    list: Option<Arc<TreeListL2<Vec<u8>>>>,
    lazy: bool,
) -> Result<Option<Arc<TreeListL2<Vec<u8>>>>, Stage> {
    let (Some(served), Some(list)) = (shared.cache.served(), list) else {
        return Ok(None);
    };
    let path = job.id.path();
    served.known(job.digest, &path, list.clone());
    if lazy {
        return Ok(Some(list));
    }
    let mut stage = job.stage.subscribe();
    let opened = tokio::select! {
        biased;
        () = gone(&mut stage) => return Err(Stage::Released),
        opened = served.open_for(&job.digest, Some(&path)) => opened,
    };
    match opened {
        Ok(session) => {
            if let Some(times) = session.take_times() {
                sample_open(shared, times);
            }
            let ensures = served.prepare(&job.digest, &session);
            tracing::info!(
                "tierstore: mount provider: {path} of {}: served from the read path, {ensures} \
                 ensures asked",
                job.key
            );
            Ok(Some(list))
        }
        Err(why) => Err(unopened(&why)),
    }
}

/// Samples the parts of the open of a session ([`OpenTimes`]) as the spans of a preparation that
/// split its `open`: those the read path timed (the FUSE front's handshake and turns only there).
fn sample_open(shared: &Shared, times: OpenTimes) {
    let parts = [
        (Step::OpenAdmit, Some(times.admit_ms)),
        (Step::OpenHolders, times.holders_ms),
        (Step::OpenTurn, times.turn_ms),
        (Step::OpenPacks, Some(times.packs_ms)),
    ];
    for (step, ms) in parts {
        if let Some(ms) = ms {
            shared.cache.prepare_step(step, ms);
        }
    }
}

/// What a `Mount` of the source `id` finds of the read path: its failure (that its tree is lost
/// said with `lost` after the cause), or its session opened (the first `Mount` of a tree prepared
/// with `none`, or of a tree a process before this one placed, opens it).
pub(super) async fn mounted(shared: &Shared, id: &SourceId, lost: &str) -> Mounted {
    let Some(served) = shared.cache.served() else {
        return Mounted::Ready;
    };
    let path = id.path();
    if let Some(cause) = served.failed(&path) {
        return Mounted::Again(Unavailable::TreeGone, format!("{cause}: {lost}"));
    }
    let Some(digest) = served.tree_at(&path) else {
        return Mounted::Ready;
    };
    match served.open_for(&digest, Some(&path)).await {
        Ok(_) => Mounted::Ready,
        Err(why) => mounted_unopened(&why),
    }
}

/// Forgets the source `id` in the read path: its failure, and its tree once no other source
/// holds it.
pub(super) fn released(shared: &Shared, id: &SourceId) {
    if let Some(served) = shared.cache.served() {
        served.release(&id.path());
    }
}

/// A pass of [`resume`] begun in the read path, if the cache has one: until it is dropped, once
/// the pass has ended, the read path removes and evicts nothing (`served/rebuild.rs`).
pub(super) fn rebuilding(shared: &Shared) -> Option<Rebuilding> {
    let served = shared.cache.served()?;
    Some(served.rebuilding(shared.store.holds_clock()))
}

/// Tells the read path of every source placed in the tree store that it does not know: the
/// sources a process before this one prepared (module docs). One pass at a time; a pass that
/// waited for another finds what it recorded.
pub(super) async fn resume(shared: &Shared) {
    let Some(served) = shared.cache.served() else {
        return;
    };
    let _one = shared.resuming.lock().await;
    let mut resumed = 0_usize;
    for path in &shared.store.mount_paths() {
        resumed += usize::from(resume_path(shared, served, path).await);
    }
    if resumed > 0 {
        tracing::info!(
            "tierstore: mount provider: {resumed} trees placed before this process are served \
             from the read path"
        );
    }
}

/// [`resume`] of the source `id` alone: a `Mount` of a source this process did not prepare, which
/// may come before the pass that would have found it.
pub(super) async fn resume_one(shared: &Shared, id: &SourceId) {
    if let Some(served) = shared.cache.served() {
        let _ = resume_path(shared, served, &id.path()).await;
    }
}

/// Records the tree placed at `path` in `served`, from its L2 sidecar, unless `served` knows the
/// source, nothing is placed there, the tree has no sidecar, or the sidecar is refused or could
/// not be read; whether it recorded it.
pub(super) async fn resume_path(shared: &Shared, served: &ServedTrees, path: &str) -> bool {
    let Some(digest) = placed_tree(shared, path) else {
        return false;
    };
    if served.holds(path) || shared.missing.knows(&digest) {
        return false;
    }
    // The sidecar is what the tree is: its read is of the class `metadata`, ahead of every read
    // of a pack waiting for a connection to the store (`prepare.rs`).
    let read = RequestClass::Metadata.scope(read_sidecar(shared, &digest));
    let bytes = match read.await {
        Ok(Some(bytes)) => bytes,
        Ok(None) => {
            shared.missing.remember(&digest);
            return false;
        }
        Err(stage) => {
            tracing::warn!(
                "tierstore: mount provider: {path}: not served from the read path for now, the \
                 L2 sidecar of {digest}: {stage:?}"
            );
            return false;
        }
    };
    match TreeListL2::open_sidecar(Some(bytes), digest.as_bytes()) {
        Ok(list) => record(shared, served, path, (digest, Arc::new(list))),
        Err(why) => {
            tracing::warn!(
                "tierstore: mount provider: {path}: not served from the read path, the L2 \
                 sidecar of {digest} is refused: {why}"
            );
            false
        }
    }
}

/// Records that the source at `path` holds the tree `digest` of L2 list `list`, if that tree is
/// still the one placed there (the source may have been released, or prepared again with another
/// tree, while the sidecar was read) and the read path does not know the source; whether it did.
pub(super) fn record(
    shared: &Shared,
    served: &ServedTrees,
    path: &str,
    (digest, list): (crate::TreeDigest, Arc<TreeListL2<Vec<u8>>>),
) -> bool {
    served.inherited((digest, path), list, || {
        placed_tree(shared, path) == Some(digest)
    })
}

/// The tree of the placement at exactly `path` in the tree store, if one is alive there.
fn placed_tree(shared: &Shared, path: &str) -> Option<crate::TreeDigest> {
    let located = shared.store.locate_fs(path).filter(|l| l.path.is_empty())?;
    shared
        .store
        .placement(&located.placement)
        .map(|placement| placement.tree)
}

#[cfg(test)]
#[path = "serving_tests.rs"]
mod tests;
