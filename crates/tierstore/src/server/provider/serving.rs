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

use std::sync::Arc;

use tierstore_list::TreeListL2;

use super::names::SourceId;
use super::prepare::Job;
use super::sources::{LOST, Shared, Stage};
use crate::server::local_cache::Unavailable;
use crate::server::local_cache::served::ServeError;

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
/// # Errors
/// `Failed` when the tree's list is not an image of the tree; `Unmade` when the session could not
/// be opened otherwise (module docs). The read path then forgets the source.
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
        Err(why) => {
            served.release(&path);
            Err(unopened(&why))
        }
    }
}

/// What a `Mount` of the source `id` of the tree `digest` finds of the read path: its failure, or
/// its session opened (the first `Mount` of a tree prepared with `none` opens it).
pub(super) async fn mounted(shared: &Shared, id: &SourceId, digest: &crate::TreeDigest) -> Mounted {
    let Some(served) = shared.cache.served() else {
        return Mounted::Ready;
    };
    let path = id.path();
    if let Some(cause) = served.failed(&path) {
        return Mounted::Again(Unavailable::TreeGone, format!("{cause}: {LOST}"));
    }
    if !served.holds(&path) {
        return Mounted::Ready;
    }
    match served.open(digest).await {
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

#[cfg(test)]
#[path = "serving_tests.rs"]
mod tests;
