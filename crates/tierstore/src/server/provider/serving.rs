//! The provider's side of the trees served from the read path of `[cache]`
//! (`local_cache::served`; `docs/design/fetch-cache-serve.md`, 4.6, 5.3, 5.6, 6 and 7), on Linux
//! and macOS alike.
//!
//! A tree placed from its L2 sidecar on a node whose cache has the read path is served from it:
//! the provider tells the read path which source holds the tree, at the source's path. Unless
//! `trees.prepare_prefetch` is `none`, the preparation then opens the tree's session (every pack
//! held, the tree's bytes reserved from the evictor's admission) and asks the planner's ensures at
//! class `prepare`, before the `Mount` is answered; with `none`, the first `Mount` of the tree
//! opens the session, and nothing is ensured. A refusal of the admission is the preparation's
//! (`Unmade`: the next `Mount` begins it again); a session that could not be opened otherwise
//! leaves the tree to the path that serves it with no session (Prepare's reads of its files, or
//! each file filled when first opened with `none`), said in the log.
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
//! ensure: the first `Mount` of such a source opens the session, or the first open of one of its
//! files in the node's mount does (`treefs/core/served.rs`). A tree with no sidecar (one placed
//! from its list) is left to the path that serves it with no session, and remembered as one
//! (module `missing`).

use std::sync::Arc;

use tierstore_list::TreeListL2;

use super::names::SourceId;
use super::prepare::{Job, read_sidecar};
use super::sources::{Shared, Stage};
use crate::server::local_cache::served::ServedTrees;

/// What a `Mount` of a served source finds.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Mounted {
    /// The source is served from its session, or not served from the read path.
    Ready,
    /// The source was failed with this cause: its tree is lost.
    Failed(&'static str),
    /// The tree's session could not be opened now: why.
    Unmade(String),
}

/// Serves the tree of `job`, placed from its sidecar whose L2 list is `list`, from the read path:
/// the list kept if the tree is served. With `lazy` (`trees.prepare_prefetch = "none"`) no session
/// is opened and nothing is ensured.
///
/// # Errors
/// `Unmade` when the admission refuses the tree's bytes.
pub(super) async fn serve(
    shared: &Shared,
    job: &Job,
    list: Option<Arc<TreeListL2<Vec<u8>>>>,
    lazy: bool,
) -> Result<Option<Arc<TreeListL2<Vec<u8>>>>, Stage> {
    use crate::server::local_cache::served::ServeError;

    let (Some(served), Some(list)) = (shared.cache.served(), list) else {
        return Ok(None);
    };
    let path = job.id.path();
    served.known(job.digest, &path, list.clone());
    if lazy {
        return Ok(Some(list));
    }
    match served.open(&job.digest).await {
        Ok(session) => {
            let ensures = served.prepare(&job.digest, &session);
            tracing::info!(
                "tierstore: mount provider: {path} of {}: served from the read path, {ensures} \
                 ensures asked",
                job.key
            );
            Ok(Some(list))
        }
        Err(why @ ServeError::Refused(_)) => {
            served.release(&path);
            Err(Stage::Unmade(why.to_string()))
        }
        Err(why) => {
            served.release(&path);
            tracing::warn!(
                "tierstore: mount provider: {path} of {}: not served from the read path, its \
                 files are read as a tree's with no L2 sidecar: {why}",
                job.key
            );
            Ok(None)
        }
    }
}

/// What a `Mount` of the source `id` finds of the read path: its failure, or its session opened
/// (the first `Mount` of a tree prepared with `none`, or of a tree a process before this one
/// placed, opens it).
pub(super) async fn mounted(shared: &Shared, id: &SourceId) -> Mounted {
    let Some(served) = shared.cache.served() else {
        return Mounted::Ready;
    };
    let path = id.path();
    if let Some(cause) = served.failed(&path) {
        return Mounted::Failed(cause);
    }
    let Some(digest) = served.tree_at(&path) else {
        return Mounted::Ready;
    };
    match served.open(&digest).await {
        Ok(_) => Mounted::Ready,
        Err(why @ crate::server::local_cache::served::ServeError::Refused(_)) => {
            Mounted::Unmade(why.to_string())
        }
        // As a preparation does: the tree is left to the path with no session.
        Err(why) => {
            served.release(&path);
            tracing::warn!(
                "tierstore: mount provider: {path}: not served from the read path, its files \
                 are read as a tree's with no L2 sidecar: {why}"
            );
            Mounted::Ready
        }
    }
}

/// Forgets the source `id` in the read path: its failure, and its tree once no other source
/// holds it.
pub(super) fn released(shared: &Shared, id: &SourceId) {
    if let Some(served) = shared.cache.served() {
        served.release(&id.path());
    }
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
    let bytes = match read_sidecar(shared, &digest).await {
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
