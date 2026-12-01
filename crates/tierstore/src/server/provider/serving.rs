//! The provider's side of the trees served from the read path of `[cache]`
//! (`local_cache::served`; `docs/design/fetch-cache-serve.md`, 4.6, 5.3, 5.6, 6 and 7), on Linux
//! and macOS alike.
//!
//! Every tree the provider places is served from the read path: it is placed from its L2 sidecar,
//! and the provider tells the read path which source holds the tree, at the source's path. Unless
//! `trees.prepare_prefetch` is `none`, the preparation then opens the tree's session (every pack
//! held, the tree's bytes reserved from the evictor's admission) and asks the planner's ensures at
//! class `prepare`, before the `Mount` is answered; with `none`, the first `Mount` of the tree
//! opens the session, and nothing is ensured. A session that cannot be opened leaves the source
//! held, so that the next `Mount` tries again (see [`Unserved`]): the evictor's admission refusing
//! the tree's bytes, or the session failing for any other reason, is `UNAVAILABLE` with its words;
//! a tree list the read path cannot map as an image is read again.
//!
//! A `Mount` of a source whose tree was lost is answered `UNAVAILABLE` with a reason that begins
//! with the cause `tree-lost`, counted as `tree_gone`, and the source is prepared again.
//!
//! The tree store's placement is made for every tree, so the node's mount finds the tree's
//! directory at the source's path; the read path serves the reads of its files.

use std::sync::Arc;

use tierstore_list::TreeListL2;

use super::names::SourceId;
use super::prepare::Job;
use super::sources::{Shared, Stage};
use crate::server::local_cache::served::{ServeError, ServedTrees};

/// What a `Mount` of a served source finds.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Mounted {
    /// The source is served from its session.
    Ready,
    /// The source was failed with this cause: its tree is lost.
    Failed(&'static str),
    /// The tree's session could not be opened now: why. The source stays, and the next `Mount`
    /// opens it again.
    Unmade(String),
    /// The tree's list is not an image the read path can map: why. The tree is prepared again,
    /// which reads its sidecar again.
    Unread(String),
}

/// Why the session of a tree could not be opened, as the provider answers it.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Unserved {
    /// Not now (the evictor's admission refuses the tree's bytes, a pack cannot be held, the tree is
    /// unknown to the read path, or the like): `UNAVAILABLE`, and the next `Mount` tries again.
    Unmade(String),
    /// The list is not a tree image: `UNAVAILABLE`, and the sidecar is prepared again.
    Unread(String),
}

/// Whether the failure to open a session is that of a list the read path cannot map as a tree
/// image (the one failure a new sidecar read may mend).
#[cfg(target_os = "linux")]
fn unreadable(why: &ServeError) -> bool {
    matches!(why, ServeError::Image(_))
}

/// Whether the failure to open a session is that of a list the read path cannot map as a tree
/// image: the sessions of this system map none.
#[cfg(not(target_os = "linux"))]
fn unreadable(_why: &ServeError) -> bool {
    false
}

impl Unserved {
    /// What the failure to open a session with `why` is.
    pub(super) fn of(why: &ServeError) -> Self {
        if unreadable(why) {
            Self::Unread(why.to_string())
        } else {
            Self::Unmade(why.to_string())
        }
    }

    /// The stage of a preparation that ends with this failure: the next `Mount` begins it again.
    pub(super) fn stage(self) -> Stage {
        match self {
            Self::Unmade(why) => Stage::Unmade(why),
            Self::Unread(why) => Stage::Failed(why),
        }
    }
}

/// Serves the tree of `job`, placed from its sidecar whose L2 list is `list`, from the read path.
/// With `lazy` (`trees.prepare_prefetch = "none"`) no session is opened and nothing is ensured.
///
/// # Errors
/// The stage of a session that could not be opened ([`Unserved::stage`]); the source is forgotten
/// by the read path, and the next preparation of it begins again.
pub(super) async fn serve(
    job: &Job,
    list: Arc<TreeListL2<Vec<u8>>>,
    lazy: bool,
) -> Result<(), Stage> {
    let served = &job.served;
    let path = job.id.path();
    served.known(job.digest, &path, list);
    if lazy {
        return Ok(());
    }
    match served.open(&job.digest).await {
        Ok(session) => {
            let ensures = served.prepare(&job.digest, &session);
            tracing::info!(
                "tierstore: mount provider: {path} of {}: served from the read path, {ensures} \
                 ensures asked",
                job.key
            );
            Ok(())
        }
        Err(why) => {
            served.release(&path);
            Err(Unserved::of(&why).stage())
        }
    }
}

/// What a `Mount` of the source `id` of the tree `digest` finds of the read path: its failure, or
/// its session opened (the first `Mount` of a tree prepared with `none` opens it).
pub(super) async fn mounted(
    served: &ServedTrees,
    id: &SourceId,
    digest: &crate::TreeDigest,
) -> Mounted {
    let path = id.path();
    if let Some(cause) = served.failed(&path) {
        return Mounted::Failed(cause);
    }
    // A source this process did not place has no session to open: its files are read through no
    // session until a later release gives every placed tree one.
    if !served.holds(&path) {
        return Mounted::Ready;
    }
    match served.open(digest).await {
        Ok(_) => Mounted::Ready,
        Err(why) => match Unserved::of(&why) {
            Unserved::Unmade(why) => Mounted::Unmade(why),
            Unserved::Unread(why) => Mounted::Unread(why),
        },
    }
}

/// Forgets the source `id` in the read path: its failure, and its tree once no other source
/// holds it.
pub(super) fn released(shared: &Shared, id: &SourceId) {
    if let Some(served) = shared.cache.served() {
        served.release(&id.path());
    }
}
