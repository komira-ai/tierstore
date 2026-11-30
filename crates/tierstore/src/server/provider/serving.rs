//! The provider's side of the trees served from the read path of `[cache]`
//! (`local_cache::served`; `docs/design/fetch-cache-serve.md`, 4.6, 5.3, 6 and 7).
//!
//! A tree placed from its L2 sidecar on a node whose cache has the read path is served from it:
//! the provider tells the read path which source holds the tree, at the source's path. Unless
//! `trees.prepare_prefetch` is `none`, the preparation then opens the tree's session (every pack
//! held, the tree's bytes reserved from the evictor's admission) and asks the planner's ensures at
//! class `prepare`, before the `Mount` is answered; with `none`, the first `Mount` of the tree
//! opens the session, and nothing is ensured. A refusal of the admission is the preparation's
//! (`Unmade`: the next `Mount` begins it again); a session that could not be opened otherwise
//! leaves the tree to the path that serves it with no session (each file filled when first
//! opened), said in the log.
//!
//! A `Mount` of a source whose tree was lost is answered `UNAVAILABLE` with a reason that begins
//! with the cause `tree-lost`, counted as `tree_gone`, and the source is prepared again.
//!
//! The tree store's placement is made as before for every tree, so the node's mount finds the
//! tree's directory at the source's path; the read path serves the reads of its files.

use std::sync::Arc;

use tierstore_list::TreeListL2;

use super::names::SourceId;
use super::prepare::Job;
use super::sources::{Shared, Stage};

/// What a `Mount` of a served source finds.
#[derive(Debug, PartialEq, Eq)]
#[cfg_attr(
    not(target_os = "linux"),
    expect(
        dead_code,
        reason = "only the read path of Linux fails a source or leaves its tree unmade"
    )
)]
pub(super) enum Mounted {
    /// The source is served from its session, or not served from the read path.
    Ready,
    /// The source was failed with this cause: its tree is lost.
    Failed(&'static str),
    /// The tree's session could not be opened now: why.
    Unmade(String),
}

/// Whether the node's cache serves trees from its read path.
#[cfg(target_os = "linux")]
pub(super) fn serves(shared: &Shared) -> bool {
    shared.cache.served().is_some()
}

/// Whether the node's cache serves trees from its read path: never off Linux.
#[cfg(not(target_os = "linux"))]
pub(super) fn serves(_shared: &Shared) -> bool {
    false
}

/// Serves the tree of `job`, placed from its sidecar whose L2 list is `list`, from the read path:
/// the list kept if the tree is served. With `lazy` (`trees.prepare_prefetch = "none"`) no session
/// is opened and nothing is ensured.
///
/// # Errors
/// `Unmade` when the admission refuses the tree's bytes.
#[cfg(target_os = "linux")]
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
                 files are read when first opened: {why}",
                job.key
            );
            Ok(None)
        }
    }
}

/// Off Linux no tree is served from the read path.
#[cfg(not(target_os = "linux"))]
pub(super) async fn serve(
    _shared: &Shared,
    _job: &Job,
    _list: Option<Arc<TreeListL2<Vec<u8>>>>,
    _lazy: bool,
) -> Result<Option<Arc<TreeListL2<Vec<u8>>>>, Stage> {
    Ok(None)
}

/// What a `Mount` of the source `id` of the tree `digest` finds of the read path: its failure, or
/// its session opened (the first `Mount` of a tree prepared with `none` opens it).
#[cfg(target_os = "linux")]
pub(super) async fn mounted(shared: &Shared, id: &SourceId, digest: &crate::TreeDigest) -> Mounted {
    let Some(served) = shared.cache.served() else {
        return Mounted::Ready;
    };
    let path = id.path();
    if let Some(cause) = served.failed(&path) {
        return Mounted::Failed(cause);
    }
    if !served.holds(&path) {
        return Mounted::Ready;
    }
    match served.open(digest).await {
        Ok(_) => Mounted::Ready,
        Err(why @ crate::server::local_cache::served::ServeError::Refused(_)) => {
            Mounted::Unmade(why.to_string())
        }
        // As a preparation does: the tree is left to the path with no session.
        Err(why) => {
            served.release(&path);
            tracing::warn!(
                "tierstore: mount provider: {path}: not served from the read path, its files \
                 are read when first opened: {why}"
            );
            Mounted::Ready
        }
    }
}

/// Off Linux no tree is served from the read path.
#[cfg(not(target_os = "linux"))]
pub(super) async fn mounted(
    _shared: &Shared,
    _id: &SourceId,
    _digest: &crate::TreeDigest,
) -> Mounted {
    Mounted::Ready
}

/// Forgets the source `id` in the read path: its failure, and its tree once no other source
/// holds it.
#[cfg(target_os = "linux")]
pub(super) fn released(shared: &Shared, id: &SourceId) {
    if let Some(served) = shared.cache.served() {
        served.release(&id.path());
    }
}

/// Off Linux no tree is served from the read path.
#[cfg(not(target_os = "linux"))]
pub(super) fn released(_shared: &Shared, _id: &SourceId) {}
