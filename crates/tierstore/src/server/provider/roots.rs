//! The roots a mount writes, so that a mounted tree with a time to live is kept while it is
//! mounted (`docs/design/trees-for-users.md`, section 5.2).
//!
//! A tree's roots are the empty objects `<folder>roots/<id>/<expiry>` (`docs/stored-formats.md`):
//! `<expiry>` is `never` or a time in milliseconds in 20 digits, and the largest is the tree's
//! expiry. A tree with no root, or with a root `never`, is kept anyway, and a mount writes it no
//! root: a root of a time would give it a time to live. A tree whose roots are all times is kept
//! by the mount: its preparation writes the root `<lease end>` of its placement before the source
//! is answered placed, and each renewal of the placement's lease by a `Mount` writes the root of the
//! new lease end. Every root is written create-only through the cache, with the node's own key; a
//! root that is there already is written.
//!
//! A node writes a root only while the tree's expiry is not yet past on the cache's clock: a tree
//! whose every root is past is refused at its preparation (`tree <id> has expired`) and is not
//! placed, and a renewal of a tree that expired meanwhile (a `tree delete` while it was mounted)
//! writes none. A collection may already be deleting such a tree; a node never brings it back.
//!
//! The preparation fails, and places nothing, when it cannot list the roots or write its root (the
//! next `Mount` prepares the source again), so a tree with a time to live is never mounted without a
//! root that covers its lease. A renewal that cannot list the roots or write its root is tried
//! again, after a wait of [`FIRST_WAIT`] that doubles up to [`LONGEST_WAIT`], while the placement
//! is alive; the `Mount` that renewed it has answered meanwhile, and the root of the lease before
//! still covers the rest of that lease.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;

use super::sources::{Shared, Stage};
use crate::server::local_cache::trees::PlacementId;
use crate::server::verbs::{Expiry, root_expiry};
use crate::{Backend as _, Error, TreeDigest};

/// The wait before a renewal's root is tried again the first time; each wait after it is twice the
/// one before.
pub(super) const FIRST_WAIT: Duration = Duration::from_secs(1);

/// The longest wait between two tries of a renewal's root.
pub(super) const LONGEST_WAIT: Duration = Duration::from_secs(60);

/// What the roots of a tree say a mount of it writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Lifetime {
    /// No root, or a root `never`: the tree is kept anyway, and gets no root from a mount.
    Untimed,
    /// Every root a time, the largest this one, in milliseconds: a mount writes the root of its
    /// lease end while this is not past.
    Until(u64),
}

/// The folder of the roots of tree `digest`.
fn folder(shared: &Shared, digest: &TreeDigest) -> String {
    let content = &shared.cache.config().content_addressed;
    format!("{}roots/{digest}/", content.prefix())
}

/// The refusal of a tree whose every root is past.
pub(super) fn expired(digest: &TreeDigest) -> String {
    format!("tree {digest} has expired")
}

/// What the roots of tree `digest` say, listed through the cache within the list's bound. A name
/// that is neither `never` nor 20 digits is not a root.
///
/// # Errors
/// Why the roots were not listed.
pub(super) async fn look(shared: &Shared, digest: &TreeDigest) -> Result<Lifetime, String> {
    let folder = folder(shared, digest);
    let bound = shared.settings.list_timeout;
    let listed = match tokio::time::timeout(bound, shared.cache.list(&folder)).await {
        Err(_) => {
            return Err(format!(
                "the roots {folder} were not listed within {bound:?}"
            ));
        }
        Ok(Err(why)) => return Err(format!("the roots {folder} were not listed: {why}")),
        Ok(Ok(listed)) => listed,
    };
    let largest = listed
        .iter()
        .filter_map(|object| root_expiry(object.key.strip_prefix(&folder)?))
        .max();
    Ok(match largest {
        Some(at) if at != u64::MAX => Lifetime::Until(at),
        _ => Lifetime::Untimed,
    })
}

/// Writes the root `end` of tree `digest`, create-only through the cache within the list's
/// bound: written, or there already.
///
/// # Errors
/// Why the root was not written.
async fn write(shared: &Shared, digest: &TreeDigest, end: u64) -> Result<(), String> {
    let key = format!("{}{}", folder(shared, digest), Expiry::At(end).name());
    let bound = shared.settings.list_timeout;
    match tokio::time::timeout(bound, shared.cache.put(&key, Bytes::new())).await {
        Err(_) => Err(format!("the root {key} was not written within {bound:?}")),
        Ok(Ok(()) | Err(Error::AlreadyExists(_))) => Ok(()),
        Ok(Err(why)) => Err(format!("the root {key} was not written: {why}")),
    }
}

/// The root of a preparation: the tree `digest`, whose roots' largest is `at`, is placed with a
/// lease that ends at `end`, and gets the root `end` unless `at` is past now.
///
/// # Errors
/// [`Stage::Refused`] ([`expired`]) for a tree past its expiry; [`Stage::Failed`] for a root not
/// written, which the next `Mount` prepares again.
pub(super) async fn prepared(
    shared: &Shared,
    digest: &TreeDigest,
    at: u64,
    end: u64,
) -> Result<(), Stage> {
    if at < shared.cache.now_ms() {
        return Err(Stage::Refused(expired(digest)));
    }
    write(shared, digest, end).await.map_err(Stage::Failed)
}

/// The root of a renewal: the lease of `placement` now ends at `end`, and its tree gets the root
/// `end` if its roots are all times and not past, tried again (module docs) while the placement is
/// alive. Whether it was written.
pub(super) async fn renewed(shared: &Arc<Shared>, placement: &PlacementId, end: u64) -> bool {
    let mut wait = FIRST_WAIT;
    loop {
        let Some(info) = shared.store.placement(placement) else {
            return false;
        };
        let digest = info.tree;
        let why = match look(shared, &digest).await {
            Ok(Lifetime::Untimed) => return false,
            Ok(Lifetime::Until(at)) if at < shared.cache.now_ms() => {
                tracing::warn!(
                    "tierstore: mount provider: {}: no root written for the lease of {placement}",
                    expired(&digest)
                );
                return false;
            }
            Ok(Lifetime::Until(_)) => match write(shared, &digest, end).await {
                Ok(()) => return true,
                Err(why) => why,
            },
            Err(why) => why,
        };
        tracing::warn!(
            "tierstore: mount provider: the lease of {placement}: {why}; tried again in {wait:?}"
        );
        shared.sleeper.sleep(wait).await;
        wait = (wait * 2).min(LONGEST_WAIT);
    }
}
