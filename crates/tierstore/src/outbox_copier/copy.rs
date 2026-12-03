//! One attempt of one record's copy, and what its answer means (`docs/design/ack-levels.md` 7.2
//! and 7.4).

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::StreamExt as _;

use super::{Action, Bodies, Kept, Passed, PutRecord, Record, WriteMode};
use crate::put_sha256::{checked, read_and_compare};
use crate::{Backend, Error, PutClaim};

/// How an attempt ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Attempt {
    /// The record no longer needs copying.
    Passed(Passed),
    /// It failed for a reason that can pass: the record is tried again.
    Retry(Error),
    /// It is kept for the operator.
    Kept(Kept),
}

/// Sends record `record` to `upstream`: a delete as a delete, a put as a put of the body `bodies`
/// reads back, checked against the record's length and SHA-256 as it is sent.
pub(super) async fn attempt(
    upstream: &dyn Backend,
    bodies: &dyn Bodies,
    record: &Record,
) -> Attempt {
    match record.action {
        Action::Delete => match upstream.delete(&record.key).await {
            Ok(()) | Err(Error::NotFound(_)) => Attempt::Passed(Passed::Deleted),
            Err(error) => refused_or_retried(error),
        },
        Action::Put(put) => put_copy(upstream, bodies, record, put).await,
    }
}

async fn put_copy(
    upstream: &dyn Backend,
    bodies: &dyn Bodies,
    record: &Record,
    put: PutRecord,
) -> Attempt {
    let key = record.key.as_str();
    let body = match bodies.open(record).await {
        Ok(body) => body,
        Err(error) => return Attempt::Kept(Kept::ReadBack(error)),
    };
    // The error the body ended with, its own or the check's: then the upstream stored nothing,
    // and what it answered is about the body, not about the key.
    let body_error = Arc::new(Mutex::new(None));
    let seen = Arc::clone(&body_error);
    let body = checked(key, put.len, put.sha256, body)
        .inspect(move |chunk| {
            if let Err(error) = chunk {
                *lock(&seen) = Some(error.clone());
            }
        })
        .boxed();
    let sent = match put.mode {
        WriteMode::Create => upstream.put_stream(key, Some(put.len), body).await,
        WriteMode::Replace => upstream
            .put_stream_replacing(key, Some(put.len), body, &PutClaim::default())
            .await
            .map(drop),
    };
    let body_failed = lock(&body_error).take();
    if let Some(error) = body_failed {
        return Attempt::Kept(Kept::ReadBack(error));
    }
    match sent {
        Ok(()) => Attempt::Passed(Passed::Created),
        Err(Error::AlreadyExists(_)) if put.mode == WriteMode::Create => {
            found(upstream, key, put).await
        }
        Err(error) => refused_or_retried(error),
    }
}

/// The answer to a create-only copy whose key exists upstream (7.4): its own bytes pass it as
/// [`Passed::Same`], other bytes are a conflict, and a `HEAD` or read that fails is retried.
async fn found(upstream: &dyn Backend, key: &str, put: PutRecord) -> Attempt {
    let meta = match upstream.head(key).await {
        Ok(meta) => meta,
        Err(error) => return Attempt::Retry(error),
    };
    if meta.size != put.len {
        return Attempt::Kept(Kept::Conflict);
    }
    match read_and_compare(upstream, key, put.len, put.sha256).await {
        Ok(_) => Attempt::Passed(Passed::Same),
        Err(Error::AlreadyExists(_)) => Attempt::Kept(Kept::Conflict),
        Err(error) => Attempt::Retry(error),
    }
}

/// A failed put or delete: tried again when the failure can pass, kept when the answer will not
/// change (7.2). [`Error::Other`] is what a backend gives for an answer it has no name for (the S3
/// backend: a 400 or another 4xx it does not name, a 501, an answer it cannot read), so it is
/// kept; the answers that can pass (408, 429, a 5xx, a dropped connection) are
/// [`Error::Unavailable`]. A 412 to a plain put is [`Error::AlreadyExists`] or
/// [`Error::PreconditionFailed`]; a create-only put's [`Error::AlreadyExists`] never comes here.
fn refused_or_retried(error: Error) -> Attempt {
    match error {
        Error::Unavailable(_)
        | Error::SlowDown(_)
        | Error::Conflict(_)
        | Error::Full(_)
        | Error::NotFound(_) => Attempt::Retry(error),
        Error::AlreadyExists(_)
        | Error::PreconditionFailed(_)
        | Error::Denied(_)
        | Error::Reserved(_)
        | Error::InvalidKey(_)
        | Error::InvalidSegment(_)
        | Error::BadDigest(_)
        | Error::TooLarge(_)
        | Error::InvalidPart(_)
        | Error::Unsupported(_)
        | Error::Other(_) => Attempt::Kept(Kept::Refused(error)),
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // Nothing panics while holding the lock, so a poisoned one is still whole.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
