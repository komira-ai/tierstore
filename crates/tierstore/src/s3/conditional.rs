//! The conditional calls of the S3 backend that carry metadata or judge a tag: the streamed puts
//! that write the generation or the write token as the object's metadata, and the delete on a tag.
//!
//! [`Backend::put_stream_generation`] writes the generation as `x-amz-meta-tierstore-generation`
//! (the PUT's, or the CreateMultipartUpload's), create-only or on the tag, so that a HEAD gives it
//! back in [`Meta::generation`](crate::Meta::generation). Its answers are those of any conditional
//! write (`If-Match` refused is [`Error::PreconditionFailed`], no object [`Error::NotFound`], a key
//! that exists under `If-None-Match: *` [`Error::AlreadyExists`]), except for a 409: whichever
//! writer of the key won, the caller reads the key and writes again, which is what
//! [`Error::Conflict`] says.
//!
//! [`Backend::put_stream_with_token`] is one PUT (or a multipart upload, for a body longer than
//! `server.s3_single_put_max`) that carries the token as the object's metadata
//! `x-amz-meta-write-token`, create-only or on the tag. A body of unknown length is collected first
//! by both, as [`Backend::put_stream_digested`]'s is.

use objstore_s3::{ObjectStore as _, ObjectStoreError};

use super::{S3Backend, map_error, object_key, quoted, streamed, unquoted};
use crate::{Error, PartBody, PutCondition};

/// The put of [`Backend::put_stream_generation`] (module docs).
pub(super) async fn put_generation(
    backend: &S3Backend,
    key: &str,
    len: Option<u64>,
    body: PartBody<'_>,
    condition: PutCondition<'_>,
    generation: u64,
) -> Result<String, Error> {
    let object = object_key(key)?;
    let etag = match condition {
        PutCondition::Absent => None,
        PutCondition::Tag(tag) => Some(quoted(tag)),
    };
    let (store, object, etag) = (&backend.store, &object, etag.as_deref());
    let sending = |len, source| store.put_stream_generation(object, len, source, etag, generation);
    let sent = streamed(body, len, backend.chunks_waiting, sending).await?;
    let tag = sent.map_err(|e| answered(e, key))?;
    Ok(unquoted(&tag))
}

/// What a failed put of a generation means: a 409 is [`Error::Conflict`], anything else is what it
/// is for any call on `key`.
fn answered(error: ObjectStoreError, key: &str) -> Error {
    match error {
        ObjectStoreError::Service { status: 409, .. } => Error::Conflict(key.to_owned()),
        other => map_error(other, key),
    }
}

/// The put of [`Backend::put_stream_with_token`] (module docs).
pub(super) async fn put_token(
    backend: &S3Backend,
    key: &str,
    len: Option<u64>,
    body: PartBody<'_>,
    if_match: Option<&str>,
    token: [u8; 16],
) -> Result<String, Error> {
    let object = object_key(key)?;
    let etag = if_match.map(quoted);
    let (store, object, etag) = (&backend.store, &object, etag.as_deref());
    let sending = |len, source| store.put_stream_with_token(object, len, source, etag, token);
    let sent = streamed(body, len, backend.chunks_waiting, sending).await?;
    let tag = sent.map_err(|e| map_error(e, key))?;
    Ok(unquoted(&tag))
}

/// The delete of [`Backend::delete_if_match`]: a DELETE with `If-Match` where the tier's
/// `conditional_delete` setting is on, and otherwise a HEAD, a comparison of the tags and a plain
/// DELETE.
pub(super) async fn delete_if_match(
    backend: &S3Backend,
    key: &str,
    etag: &str,
) -> Result<(), Error> {
    let object = object_key(key)?;
    if backend.conditional_delete {
        let etag = quoted(etag);
        let delete = backend.store.delete_if_match(&object, &etag);
        return delete.await.map_err(|e| map_error(e, key));
    }
    let head = backend.store.head(&object).await;
    let head = head.map_err(|e| map_error(e, key))?;
    if unquoted(&head.etag) != unquoted(etag) {
        return Err(Error::PreconditionFailed(key.to_owned()));
    }
    let delete = backend.store.delete(&object);
    delete.await.map_err(|e| map_error(e, key))
}
