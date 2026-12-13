//! One attempt of one record's copy, and what its answer means (`docs/design/ack-levels.md` 7.2
//! and 7.4; for a record that carries a generation, `docs/design/write-behind-ownership.md` 5.1
//! and 5.2).

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::StreamExt as _;

use super::{Action, Bodies, Claimed, Kept, Passed, PutRecord, Record, WriteMode};
use crate::put_sha256::{checked, read_and_compare};
use crate::{Backend, Error, PartBody, PutClaim, PutCondition};

/// How many times an attempt of a record with a generation sends `HEAD` and then its write, when
/// the answer to the write says the key changed since the `HEAD`.
const ROUNDS: usize = 8;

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
///
/// A record with a generation above 0 first lets `claimed` know, and is then sent with the
/// generation kept as the object's metadata. A create-only put is sent with no `HEAD` before it. A plain put or a
/// delete is sent only after a `HEAD` to `heads` that shows no higher generation, and only if the
/// key is as the `HEAD` showed it ([`put_rounds`], [`delete_rounds`]).
pub(super) async fn attempt(
    upstream: &dyn Backend,
    heads: &dyn Backend,
    claimed: Option<&dyn Claimed>,
    bodies: &dyn Bodies,
    record: &Record,
) -> Attempt {
    if crate::GENERATIONS
        && record.generation > 0
        && let Some(claimed) = claimed
    {
        claimed.before_copy(&record.key, record.generation).await;
    }
    match record.action {
        Action::Delete if crate::GENERATIONS && record.generation > 0 => {
            delete_rounds(upstream, heads, record).await
        }
        Action::Delete => match upstream.delete(&record.key).await {
            Ok(()) | Err(Error::NotFound(_)) => Attempt::Passed(Passed::Deleted),
            Err(error) => refused_or_retried(error),
        },
        Action::Put(put)
            if put.mode == WriteMode::Replace && crate::GENERATIONS && record.generation > 0 =>
        {
            put_rounds(upstream, heads, bodies, record, put).await
        }
        Action::Put(put) => put_copy(upstream, bodies, record, put).await,
    }
}

/// The error a body ended with, its own or the check's: then the upstream stored nothing, and
/// what it answered is about the body, not about the key.
type Failed = Arc<Mutex<Option<Error>>>;

/// The attempt that ends the copy because the body ended with an error, if it did.
fn read_back(failed: &Failed) -> Option<Attempt> {
    let error = lock(failed).take()?;
    Some(Attempt::Kept(Kept::ReadBack(error)))
}

/// Opens the body of the put record `record` for one send, checked as it is read, with the place
/// the error it ends with is put; the attempt that ends the copy when it cannot be opened.
async fn open(
    bodies: &dyn Bodies,
    record: &Record,
    put: PutRecord,
) -> Result<(PartBody<'static>, Failed), Attempt> {
    let body = match bodies.open(record).await {
        Ok(body) => body,
        Err(error) => return Err(Attempt::Kept(Kept::ReadBack(error))),
    };
    let failed = Arc::new(Mutex::new(None));
    let seen = Arc::clone(&failed);
    let body = checked(&record.key, put.len, put.sha256, body)
        .inspect(move |chunk| {
            if let Err(error) = chunk {
                *lock(&seen) = Some(error.clone());
            }
        })
        .boxed();
    Ok((body, failed))
}

async fn put_copy(
    upstream: &dyn Backend,
    bodies: &dyn Bodies,
    record: &Record,
    put: PutRecord,
) -> Attempt {
    let key = record.key.as_str();
    let (body, failed) = match open(bodies, record, put).await {
        Ok(opened) => opened,
        Err(attempt) => return attempt,
    };
    let sent = match put.mode {
        WriteMode::Create if crate::GENERATIONS && record.generation > 0 => upstream
            .put_stream_generation(
                key,
                Some(put.len),
                body,
                PutCondition::Absent,
                record.generation,
            )
            .await
            .map(drop),
        WriteMode::Create => upstream.put_stream(key, Some(put.len), body).await,
        WriteMode::Replace => upstream
            .put_stream_replacing(key, Some(put.len), body, &PutClaim::default())
            .await
            .map(drop),
    };
    if let Some(attempt) = read_back(&failed) {
        return attempt;
    }
    match sent {
        Ok(()) => Attempt::Passed(Passed::Created),
        Err(Error::AlreadyExists(_)) if put.mode == WriteMode::Create => {
            found(upstream, key, put).await
        }
        Err(error) => refused_or_retried(error),
    }
}

/// What a `HEAD` of the key showed.
enum Seen {
    /// The key has no object.
    Absent,
    /// The key has an object of this content tag, at a generation that is not higher.
    Tag(String),
    /// The attempt ends here: the `HEAD` failed, or showed a higher generation.
    Ended(Attempt),
}

/// Sends `HEAD` of `key` to `heads`: a generation above `generation` ends the attempt as fenced,
/// with nothing sent; a failure other than a missing key ends it as a retry.
async fn seen(heads: &dyn Backend, key: &str, generation: u64) -> Seen {
    match heads.head(key).await {
        Err(Error::NotFound(_)) => Seen::Absent,
        Err(error) => Seen::Ended(Attempt::Retry(error)),
        Ok(meta) => match meta.generation.unwrap_or(0) {
            higher if higher > generation => Seen::Ended(Attempt::Passed(Passed::Fenced(higher))),
            _ => Seen::Tag(meta.tag),
        },
    }
}

/// Whether the answer to a conditional write or delete says that the key changed since the
/// `HEAD`: another tag (412), no object (404) or a delete under way (409).
fn changed(error: &Error) -> bool {
    matches!(
        error,
        Error::PreconditionFailed(_) | Error::NotFound(_) | Error::Conflict(_)
    )
}

/// The attempt that ends when the rounds of `key` never settle.
fn unsettled(key: &str) -> Attempt {
    let text = format!("{key} changed in each of {ROUNDS} rounds of writing it");
    Attempt::Retry(Error::Conflict(text))
}

/// A plain put at a generation (5.2): up to [`ROUNDS`] rounds of a `HEAD`, which ends the attempt
/// when it shows a higher generation, and a put that replaces the object the `HEAD` showed (or
/// fills the key it showed absent) and nothing else. A put that finds the key changed (a tag that
/// is not the one seen, no object, a delete under way, or, for a key seen absent, an object
/// now) starts another round.
async fn put_rounds(
    upstream: &dyn Backend,
    heads: &dyn Backend,
    bodies: &dyn Bodies,
    record: &Record,
    put: PutRecord,
) -> Attempt {
    let key = record.key.as_str();
    for _ in 0..ROUNDS {
        let tag = match seen(heads, key, record.generation).await {
            Seen::Absent => None,
            Seen::Tag(tag) => Some(tag),
            Seen::Ended(attempt) => return attempt,
        };
        let condition = tag
            .as_deref()
            .map_or(PutCondition::Absent, PutCondition::Tag);
        let (body, failed) = match open(bodies, record, put).await {
            Ok(opened) => opened,
            Err(attempt) => return attempt,
        };
        let sent = upstream
            .put_stream_generation(key, Some(put.len), body, condition, record.generation)
            .await;
        if let Some(attempt) = read_back(&failed) {
            return attempt;
        }
        match sent {
            Ok(_) => return Attempt::Passed(Passed::Created),
            Err(error) if changed(&error) || matches!(error, Error::AlreadyExists(_)) => {}
            Err(error) => return refused_or_retried(error),
        }
    }
    unsettled(key)
}

/// A delete at a generation (5.2): up to [`ROUNDS`] rounds of a `HEAD`, which ends the attempt
/// when it shows a higher generation or no object, and a delete of the object the `HEAD` showed
/// and no other. A delete that finds the key changed starts another round.
async fn delete_rounds(upstream: &dyn Backend, heads: &dyn Backend, record: &Record) -> Attempt {
    let key = record.key.as_str();
    for _ in 0..ROUNDS {
        let tag = match seen(heads, key, record.generation).await {
            Seen::Absent => return Attempt::Passed(Passed::Deleted),
            Seen::Tag(tag) => tag,
            Seen::Ended(attempt) => return attempt,
        };
        match upstream.delete_if_match(key, &tag).await {
            Ok(()) => return Attempt::Passed(Passed::Deleted),
            Err(error) if changed(&error) => {}
            Err(error) => return refused_or_retried(error),
        }
    }
    unsettled(key)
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

pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // Nothing panics while holding the lock, so a poisoned one is still whole.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
