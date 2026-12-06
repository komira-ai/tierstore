//! The check of the conditional delete at the start of a node that runs the two-tier proxy.
//!
//! An `s3:<bucket>` hot tier whose `hot_store.conditional_delete` is `true`
//! (`--hot-conditional-delete`) is trusted by the proxy to judge `If-Match` on a DELETE: an
//! eviction, a client delete and the one-wave plain put rely on a DELETE that names another tag
//! being refused. [`require_conditional_delete`] asks the store once, before the proxy opens and
//! before any socket is bound: it puts a probe object under `_tiering/probe/` of the hot bucket
//! (a prefix no scanner reads), sends a DELETE of it whose `If-Match` names another tag, which
//! must be refused with 412 and leave the object, and then a DELETE that names its tag, which must
//! remove it. A probe left by a failure is deleted, best effort. Any other hot tier, and a hot
//! tier whose setting is not `true`, is not asked.

use bytes::Bytes;

use super::cli::{Cli, Error, probe_run_id};
use super::front::InvalidFlags;
use crate::{Backend, Clock, Error as BackendError, SystemClock};

/// The key of the probe object of the start `run` (see [`probe_run_id`]), in the hot bucket.
pub(super) fn probe_key(run: &str) -> String {
    format!("_tiering/probe/conditional-delete-{run}")
}

/// A content tag that is not `tag`: the one the probe's first DELETE names, to be refused.
pub(super) fn other_tag(tag: &str) -> &'static str {
    const ZEROS: &str = "00000000000000000000000000000000";
    const ONES: &str = "11111111111111111111111111111111";
    if tag == ZEROS { ONES } else { ZEROS }
}

/// Checks that the hot store refuses a DELETE whose `If-Match` names another tag, when `cli` says
/// the hot tier is an `s3:<bucket>` one that deletes with `If-Match`; asks nothing otherwise. A
/// probe object that a failure leaves behind is deleted before this returns.
///
/// # Errors
/// [`InvalidFlags`] (exit status 2) naming the hot store when it took the DELETE that named
/// another tag, or removed the object although it answered 412. Any other answer that is not the
/// one of a store that enforces `If-Match` is a start error (exit status 1) that names the store
/// and the answer.
pub(super) async fn require_conditional_delete(cli: &Cli, hot: &dyn Backend) -> Result<(), Error> {
    if !cli.hot.starts_with("s3:") || cli.hot_conditional_delete != Some(true) {
        return Ok(());
    }
    let run = probe_run_id(&cli.proxy_id, SystemClock.now(), std::process::id());
    let key = probe_key(&run);
    let store = format!("{} ({})", cli.hot, cli.hot_where());
    let probed = probe(&store, hot, &key).await;
    if probed.is_err() {
        // A probe object left behind is small; the delete is best effort.
        let _ = hot.delete(&key).await;
    }
    probed
}

/// The probe of [`require_conditional_delete`] over `hot`, which `store` names in the errors; it
/// leaves the probe object `key` behind when it fails.
async fn probe(store: &str, hot: &dyn Backend, key: &str) -> Result<(), Error> {
    let tag = hot
        .put_tagged(key, Bytes::from_static(b"probe"))
        .await
        .map_err(|error| {
            Error::from(format!(
                "the hot store {store} did not take the probe object {key:?} of the conditional \
                 delete: {error}"
            ))
        })?;
    match hot.delete_if_match(key, other_tag(&tag)).await {
        Err(BackendError::PreconditionFailed(_)) => {}
        Ok(()) => {
            return Err(ignores(
                store,
                format!(
                    "it removed the probe object {key:?} on a DELETE whose If-Match named \
                     another tag"
                ),
            ));
        }
        Err(error) => {
            return Err(Error::from(format!(
                "the hot store {store} answered a DELETE of the probe object {key:?} whose \
                 If-Match named another tag with {error}, where a store that enforces If-Match \
                 on a DELETE answers 412"
            )));
        }
    }
    match hot.head(key).await {
        Ok(_) => {}
        Err(BackendError::NotFound(_)) => {
            return Err(ignores(
                store,
                format!(
                    "it answered 412 to a DELETE of the probe object {key:?} whose If-Match \
                     named another tag, and removed the object all the same"
                ),
            ));
        }
        Err(error) => {
            return Err(Error::from(format!(
                "the hot store {store} did not answer a HEAD of the probe object {key:?} after a \
                 refused DELETE: {error}"
            )));
        }
    }
    hot.delete_if_match(key, &tag).await.map_err(|error| {
        Error::from(format!(
            "the hot store {store} refused a DELETE of the probe object {key:?} whose If-Match \
             named its own tag ({error}), so an eviction or a delete there would never remove an \
             object"
        ))
    })
}

/// The refusal of a hot store that does not judge `If-Match` on a DELETE, with `what` it did.
fn ignores(store: &str, what: String) -> Error {
    Box::new(InvalidFlags(format!(
        "the hot store {store} ignores If-Match on a DELETE: {what}, so --hot-conditional-delete \
         must be false for it (an eviction or a delete then reads the tag before a plain DELETE)"
    )))
}

#[cfg(test)]
#[path = "start_probe_tests.rs"]
mod tests;
