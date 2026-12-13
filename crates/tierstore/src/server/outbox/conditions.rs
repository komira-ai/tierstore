//! The check at the start of a node whose open prefixes have claim segments
//! (`docs/design/write-behind-ownership.md` 5.2): the upstream must do what the claims and the
//! fence of generations rest on, or the node does not start.
//!
//! [`probe_conditions`] writes one probe object, `<state_prefix>probe/<node>` (`<node>` the node's
//! id, or a fresh nonce at a first start, before the outbox has made the id), and asks the store in
//! turn for:
//! - the claim objects' own calls: a create-only put, and a put on a tag (`If-Match`) that is
//!   refused when the object has another tag ([`MissingCondition::IfMatchOnPut`]; the two-tier
//!   proxy refuses it, whatever the policy's writes are);
//! - a put with `If-None-Match: *` that writes a generation, refused when the key holds an object
//!   ([`MissingCondition::IfNoneMatchOnPut`]);
//! - a put on a tag that writes a generation, and a `HEAD` that gives the generation back
//!   ([`MissingCondition::GenerationMetadata`]); a put of a generation on another tag is refused
//!   ([`MissingCondition::IfMatchOnPut`]);
//! - a delete on a tag, which a store that sends no `If-Match` with its deletes does not do, and
//!   one that ignores it does not judge ([`MissingCondition::IfMatchOnDelete`]).
//!
//! The probe object is deleted when the probe ends, whatever its answer, and a probe object of
//! the same name that a start that did not end left is deleted before it begins.

use bytes::Bytes;
use futures::StreamExt as _;

use crate::server::start_probe::other_tag;
use crate::{Backend, Error, PartBody, PutCondition};

/// The bytes of the probe object.
const PROBE: &[u8] = b"probe";

/// A condition the upstream does not do, with its answer.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum MissingCondition {
    /// A put on a tag (`If-Match`) is not refused for another tag: the claim objects, which are
    /// replaced on the tag read, cannot be told from a write that came first.
    #[error(
        "the upstream does not refuse a PUT whose If-Match names another tag, as the claim objects need: {0}"
    )]
    IfMatchOnPut(String),
    /// A create-only put (`If-None-Match: *`) is not refused where the key holds an object.
    #[error(
        "the upstream does not refuse a PUT with If-None-Match: * of a key that has an object: {0}"
    )]
    IfNoneMatchOnPut(String),
    /// The upstream does not keep the generation of an object, or does not give it back.
    #[error(
        "the upstream does not keep the generation of an object (x-amz-meta-tierstore-generation): {0}"
    )]
    GenerationMetadata(String),
    /// A delete on a tag (`If-Match`) is not sent, or not judged.
    #[error("the upstream does not refuse a DELETE whose If-Match names another tag: {0}")]
    IfMatchOnDelete(String),
}

/// The body of a probe put.
fn body() -> PartBody<'static> {
    futures::stream::once(std::future::ready(Ok(Bytes::from_static(PROBE)))).boxed()
}

/// The generation a HEAD showed, as text.
fn shown(generation: Option<u64>) -> String {
    generation.map_or_else(|| "none".to_owned(), |generation| generation.to_string())
}

/// Checks that `store` does what the claims and the fence of generations need, on the probe object
/// `key`; the probe object is gone when this returns.
///
/// # Errors
/// The first condition the store does not do, with its answer.
pub(crate) async fn probe_conditions(
    store: &dyn Backend,
    key: &str,
) -> Result<(), MissingCondition> {
    // The probe object of a start that did not end; the delete is best effort.
    let _ = store.delete(key).await;
    let probed = steps(store, key).await;
    if probed.is_err() {
        let _ = store.delete(key).await;
    }
    probed
}

/// The steps of [`probe_conditions`].
async fn steps(store: &dyn Backend, key: &str) -> Result<(), MissingCondition> {
    let len = Some(PROBE.len() as u64);
    // The claim objects: created with `put_tagged`, replaced on the tag read.
    let created = store
        .put_tagged(key, Bytes::from_static(PROBE))
        .await
        .map_err(|error| MissingCondition::IfNoneMatchOnPut(error.to_string()))?;
    match store
        .put_if_match(key, Bytes::from_static(PROBE), other_tag(&created))
        .await
    {
        Err(Error::PreconditionFailed(_)) => {}
        Ok(_) => {
            let answer = "it replaced the probe object".to_owned();
            return Err(MissingCondition::IfMatchOnPut(answer));
        }
        Err(error) => return Err(MissingCondition::IfMatchOnPut(error.to_string())),
    }
    // A put that writes a generation: create-only, then on a tag.
    let absent = PutCondition::Absent;
    match store
        .put_stream_generation(key, len, body(), absent, 1)
        .await
    {
        Err(Error::AlreadyExists(_)) => {}
        Err(error @ Error::Unsupported(_)) => {
            return Err(MissingCondition::GenerationMetadata(error.to_string()));
        }
        Ok(_) => {
            let answer = "it replaced the probe object".to_owned();
            return Err(MissingCondition::IfNoneMatchOnPut(answer));
        }
        Err(error) => return Err(MissingCondition::IfNoneMatchOnPut(error.to_string())),
    }
    let tagged = PutCondition::Tag(&created);
    let written = store
        .put_stream_generation(key, len, body(), tagged, 1)
        .await
        .map_err(|error| MissingCondition::GenerationMetadata(error.to_string()))?;
    match store.head(key).await {
        Ok(meta) if meta.generation == Some(1) => {}
        Ok(meta) => {
            let answer = format!(
                "a HEAD of an object written at generation 1 shows {}",
                shown(meta.generation)
            );
            return Err(MissingCondition::GenerationMetadata(answer));
        }
        Err(error) => return Err(MissingCondition::GenerationMetadata(error.to_string())),
    }
    let other = PutCondition::Tag(other_tag(&written));
    match store
        .put_stream_generation(key, len, body(), other, 2)
        .await
    {
        Err(Error::PreconditionFailed(_)) => {}
        Ok(_) => {
            let answer = "it replaced the probe object".to_owned();
            return Err(MissingCondition::IfMatchOnPut(answer));
        }
        Err(error) => return Err(MissingCondition::IfMatchOnPut(error.to_string())),
    }
    // The deletes: refused for another tag, which leaves the object, and made for its own.
    if !store.deletes_conditionally() {
        let answer = "its DELETE does not send If-Match".to_owned();
        return Err(MissingCondition::IfMatchOnDelete(answer));
    }
    match store.delete_if_match(key, other_tag(&written)).await {
        Err(Error::PreconditionFailed(_)) => {}
        Ok(()) => {
            let answer = "it deleted the probe object".to_owned();
            return Err(MissingCondition::IfMatchOnDelete(answer));
        }
        Err(error) => return Err(MissingCondition::IfMatchOnDelete(error.to_string())),
    }
    if let Err(error) = store.head(key).await {
        let answer = format!("the probe object is not there after a refused DELETE: {error}");
        return Err(MissingCondition::IfMatchOnDelete(answer));
    }
    store
        .delete_if_match(key, &written)
        .await
        .map_err(|error| MissingCondition::IfMatchOnDelete(error.to_string()))
}
