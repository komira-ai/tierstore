//! The S3 front's writes behind and its reads of the outbox (`docs/design/ack-levels.md`, 6.1,
//! 7.5 and 8.1; slice 5 of section 16).
//!
//! A `PUT` that streams its body (plain or create-only, not a copy, a part or an `If-Match` swap)
//! and a `DELETE` of an object go behind when [`ack::route_of`] says so and the outbox takes
//! them ([`Outbox::reserve`]): the put is answered `200` with the `ETag` of its SHA-256, the delete
//! `204`, each naming in `x-tierstore-ack` the level asked for. A create-only put of a key with a
//! live record is `412`, answered from the index. A write the outbox does not take goes through,
//! as without one.
//!
//! Only the process whose cache holds its lock orders the outbox (6.5): in a process that waits
//! read-only, that handed the lock over or lost it, every write of a key under an open prefix
//! (a put, a delete, a copy to it, or the completion of a multipart upload of it) is
//! `503 SlowDown` and stores nothing, as a write behind is: the owner may hold a record of the key
//! that a write through would go around.
//!
//! A write through the upstream may not go around a record of its key that has not passed:
//! landing first, it would be overwritten by the older record's copy. A `PUT` of an object that
//! is not a part or a copy, and a `DELETE` of an object, at `hot`, `cold` or no level, is a
//! barrier (`docs/design/ack-levels.md` 5.2): it waits until the records of its order group, and
//! of its key, committed before it arrived have passed, and then goes through; past
//! `barrier_wait`, or at once while one of those records is kept for the operator, it is
//! `503 SlowDown`, naming how many have not passed and the keys of the kept ones, and nothing of it
//! is stored. A copy (of the key or from it) or a completion of a multipart upload of a key with a
//! record not yet passed is `503 SlowDown`, as is a write behind the outbox cannot take while the
//! key has a record, and a write at `page` or `disk` that goes through.
//!
//! Past a bound of the outbox (7.3) a write behind goes through, answered at the upstream's
//! level, which `x-tierstore-ack` names; a write of a key with a record not yet passed is written
//! behind past the bound while the outbox's budget has room. At the budget, such a write, and
//! while the upstream refuses the copies any write behind, is `503 SlowDown` with `Retry-After`,
//! naming the limit; nothing of it is stored.
//!
//! Under an open prefix with claim segments (`docs/design/write-behind-ownership.md` 4.2; slice
//! C1) a write goes behind only while the node holds a live claim on its key's claimable prefix.
//! Without one, or for a key with none, it goes through as a write at `hot` does, after its
//! barrier, answered at the node's level. A write whose trailer finds the claim gone is void: a
//! put's body is read back once from its lane and written through after its barrier, and a delete
//! is sent through after it, each answered at the node's level.
//! A write at `hot`, `cold` or no level of a key whose claimable prefix the node holds a live claim
//! on goes through with the claim's generation ([`generation`](super::generation)); a void record's
//! write-through, and a write without a live claim, carry none.
//!
//! A `GET` or `HEAD` asks the outbox first: a live record is served from its lane, whole or by
//! range, with its SHA-256 as the `ETag`, its conditions judged against it, and its level in
//! `x-tierstore-ack`; a delete not yet passed is `404`, whatever the upstream holds.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use hyper::body::Body;
use hyper::http::request::Parts;
use hyper::{Method, StatusCode};

use super::ack::{Barrier, HEADER, WriteBehind, level_name};
use super::copy::copy_source;
use super::{
    MULTIPART, Writes, asked, conditional, object_headers, overridden, overrides, read_answer,
    refuse_reserved, refuse_unstorable,
};
use crate::outbox_copier::Scope;
use crate::server::Server;
use crate::server::outbox::node::barrier::GaveUp;
use crate::server::outbox::node::{Found, Outbox, Reserve, Slot, VoidRecord, Wrote, held_back};
use crate::server::reply::{Answer, S3Error, answer};
use crate::server::request::{BoxError, Check, Query, Reader, Refused, Target, header, pieces};
use crate::{BodyDigests, Error, PutClaim, PutKind, Window};

/// A write the outbox took: where it goes, and its place.
pub(super) struct Taken {
    write: WriteBehind,
    slot: Slot,
}

/// The refusal of a write for the reason `why`: `503 SlowDown` with `Retry-After`, `why` its text.
fn refused(why: String) -> S3Error {
    S3Error::slow_down(why)
}

/// The refusal of the write of `key`, a barrier that gave up after waiting at most `wait`.
pub(in crate::server) fn gave_up(key: &str, gave: &GaveUp, wait: Duration) -> S3Error {
    let text = gave.text(&format!("the write of {key}"), wait);
    S3Error::new(StatusCode::SERVICE_UNAVAILABLE, "SlowDown", text).with("retry-after", "1")
}

/// The refusal of a write through of `key`, which has a record not yet passed.
fn held(key: &str) -> S3Error {
    refused(held_back(key))
}

/// The refusal of a write of `key`, under the open prefix `prefix`, by a process that does not
/// own the outbox.
pub(in crate::server) fn not_owner(key: &str, prefix: &str) -> Error {
    Error::SlowDown(format!(
        "{key} is under {prefix}, which only the process that holds the cache lock writes; this one does not hold it"
    ))
}

/// Waits at the barrier of `key` in `outbox`: until the records of its order group, and of the
/// key, committed before now have passed.
///
/// # Errors
/// `503 SlowDown` when the barrier gives up.
pub(in crate::server) async fn through_after_barrier(
    outbox: &Outbox,
    key: &str,
) -> Result<(), S3Error> {
    let wait = outbox.barrier_wait();
    let scope = Scope::Group(outbox.group_of(key));
    let waited = outbox
        .barrier(&scope, Some(key), outbox.arrived(), wait)
        .await;
    waited.map(drop).map_err(|gave| gave_up(key, &gave, wait))
}

impl Server {
    /// The outbox of the node's cache, if it has one.
    pub(in crate::server) fn outbox(&self) -> Option<&Arc<Outbox>> {
        self.config.cache.as_ref()?.outbox()
    }

    /// Waits, if the request `parts` of `target` is a barrier (`barrier` says of which group, if
    /// it may be one: a `PUT` of an object that is not a part or a copy, or a `DELETE` of an
    /// object), until the records of its group and of its key committed before it have passed.
    /// Whether it waited: such a write then goes around no record of its key.
    ///
    /// # Errors
    /// `503 SlowDown` when the barrier gives up: past `barrier_wait`, or at once while a record
    /// it waits for is kept for the operator.
    pub(super) async fn ordered(
        &self,
        parts: &Parts,
        target: &Target,
        query: &Query,
        barrier: Option<Barrier>,
    ) -> Result<bool, S3Error> {
        let (Some(barrier), Target::Object(key)) = (barrier, target) else {
            return Ok(false);
        };
        let copies = parts.headers.contains_key("x-amz-copy-source");
        let orders = parts.method == Method::DELETE || !copies;
        if !orders || query.has_any(&MULTIPART) {
            return Ok(false);
        }
        let outbox = &barrier.outbox;
        let wait = outbox.barrier_wait();
        let scope = Scope::Group(barrier.group);
        let upto = outbox.arrived();
        let waited = outbox.barrier(&scope, Some(key), upto, wait).await;
        waited.map_err(|gave| gave_up(key, &gave, wait))?;
        Ok(true)
    }

    /// Whether the request `parts` of `target` goes behind (`behind` says where, if it may), and
    /// if it does, its place in the outbox: only a put that streams its body as a plain or
    /// create-only put (`writes`, as `conditional::streamed` made it), or a delete of an object.
    /// A write that waited at its barrier (`ordered`) goes through.
    ///
    /// # Errors
    /// `503 SlowDown` for a write of a key with a record not yet passed that does not go behind
    /// and did not wait at a barrier, a copy from such a key, a write of a key under an open
    /// prefix in a process that does not own the outbox, and a write behind the outbox refuses at
    /// its budget.
    pub(super) fn taken_behind(
        &self,
        parts: &Parts,
        target: &Target,
        query: &Query,
        writes: Option<Writes<'_>>,
        behind: Option<WriteBehind>,
        ordered: bool,
    ) -> Result<Option<Taken>, S3Error> {
        let Target::Object(key) = target else {
            return Ok(None);
        };
        let multipart = query.has_any(&MULTIPART);
        let writes_key = match parts.method {
            Method::PUT | Method::DELETE => !multipart,
            Method::POST => query.has("uploadId"),
            _ => false,
        };
        let cache = self.config.cache.as_ref();
        if writes_key && let Some(open) = cache.and_then(|cache| cache.unowned_open(key)) {
            return Err(S3Error::from(not_owner(key, &open.prefix)));
        }
        let Some(outbox) = self.outbox() else {
            return Ok(None);
        };
        let source = header(&parts.headers, "x-amz-copy-source");
        let method = &parts.method;
        let goes = matches!(
            (method, multipart, source, writes),
            (
                &Method::PUT,
                false,
                None,
                Some(Writes::Full | Writes::Creates)
            ) | (&Method::DELETE, false, _, _)
        );
        if goes && let Some(write) = behind {
            return match write.outbox.reserve(&write.behind, key) {
                Reserve::Behind(slot) => Ok(Some(Taken { write, slot })),
                Reserve::Refused(why) => Err(refused(why)),
                Reserve::Through => Ok(None),
                Reserve::NotOwner => Err(S3Error::from(not_owner(key, &write.behind.open.prefix))),
            };
        }
        if writes_key && !ordered && outbox.has_record(key) {
            return Err(held(key));
        }
        if let Some(source) = source
            && let Ok((_, from)) = copy_source(source)
            && outbox.has_record(&from)
        {
            return Err(held(&from));
        }
        Ok(None)
    }

    /// Writes the put of `key`, of `len` bytes if the request declared it, from `reader` checked by
    /// `check`, into the outbox; create-only for `create_only`.
    pub(super) async fn put_behind<B>(
        &self,
        key: &str,
        len: Option<u64>,
        reader: Reader<B>,
        check: Check,
        create_only: bool,
        taken: Taken,
    ) -> Result<Answer, S3Error>
    where
        B: Body + Send,
        B::Data: Send,
        B::Error: Into<BoxError>,
    {
        refuse_reserved(key)?;
        refuse_unstorable(key)?;
        let _permit = self.admit(len, None).await?;
        let Taken { write, slot } = taken;
        let claim = (!create_only).then(|| check.claim());
        let refused = Refused::default();
        let body = pieces(reader, check, refused.clone());
        let behind = &write.behind;
        let put = write
            .outbox
            .put_or_void(slot, behind, key, create_only, len, body)
            .await;
        if let Some(error) = refused.aborted(key) {
            return Err(error);
        }
        let written = match put.map_err(S3Error::from)? {
            Wrote::Behind(written) => written,
            Wrote::Void(void) => {
                return self.put_void(&write.outbox, key, void, claim).await;
            }
        };
        let headers = [
            ("etag", format!("\"{}\"", written.sha256)),
            (HEADER, level_name(behind.level).to_owned()),
        ];
        Ok(answer(StatusCode::OK, &headers, Bytes::new()))
    }

    /// Writes through the put of `key` whose record ended void at its trailer, its claim gone
    /// (`docs/design/write-behind-ownership.md` 4.2): after its barrier, as a write at `hot` is,
    /// with its body read back once from its lane and checked against its SHA-256 as it streams,
    /// never held whole; replacing the key with `claim` (the tags the request named), or
    /// create-only without one. Answered as a write through is, at the level the node's writes
    /// reach.
    async fn put_void(
        &self,
        outbox: &Outbox,
        key: &str,
        void: VoidRecord,
        claim: Option<PutClaim>,
    ) -> Result<Answer, S3Error> {
        through_after_barrier(outbox, key).await?;
        let len = Some(void.len());
        let digests = BodyDigests {
            md5: None,
            sha256: Some(void.sha256()),
            write_token: None,
        };
        let kind = claim.as_ref().map_or(PutKind::Creates, PutKind::Replaces);
        let backend = self.backend.as_ref();
        let put = backend.put_stream_digested(key, len, void.body(), kind, digests);
        let answered = put.await.map_err(S3Error::from)?;
        Ok(super::landed::answer_put(backend, key, answered).await)
    }

    /// Deletes through `key`, whose delete record ended void at its trailer, its claim gone: after
    /// its barrier, as a write at `hot` is.
    async fn delete_void(&self, outbox: &Outbox, key: &str) -> Result<Answer, S3Error> {
        through_after_barrier(outbox, key).await?;
        self.backend.delete(key).await.map_err(S3Error::from)?;
        Ok(answer(StatusCode::NO_CONTENT, &[], Bytes::new()))
    }

    /// Writes the delete of `key` into the outbox: `204`, as a delete through is.
    pub(super) async fn delete_behind(&self, key: &str, taken: Taken) -> Result<Answer, S3Error> {
        refuse_reserved(key)?;
        let Taken { write, slot } = taken;
        let behind = &write.behind;
        let deleted = write.outbox.delete_or_void(slot, behind, key).await;
        if let Wrote::Void(_) = deleted.map_err(S3Error::from)? {
            return self.delete_void(&write.outbox, key).await;
        }
        let headers = [(HEADER, level_name(behind.level).to_owned())];
        Ok(answer(StatusCode::NO_CONTENT, &headers, Bytes::new()))
    }

    /// The answer to a `GET` (with `body`) or `HEAD` of `key` from the outbox, if it has a record
    /// of the key; `None` sends the read on to the cache and the upstream.
    ///
    /// # Errors
    /// `404` for a key whose delete has not passed; the refusals of the conditions and of a range.
    pub(super) fn read_behind(
        &self,
        parts: &Parts,
        query: &Query,
        key: &str,
        body: bool,
    ) -> Result<Option<Answer>, S3Error> {
        let Some(outbox) = self.outbox() else {
            return Ok(None);
        };
        let record = match outbox.lookup(key) {
            None => return Ok(None),
            Some(Found::Deleted) => return Err(S3Error::from(Error::NotFound(key.to_owned()))),
            Some(Found::Live(record)) => record,
        };
        let set = overrides(query)?;
        if let Some(early) = conditional(parts, key, &record.meta)? {
            return Ok(Some(early));
        }
        let size = record.meta.size;
        let mut headers = object_headers(&record.meta);
        headers.push((HEADER, level_name(record.level).to_owned()));
        if !body {
            headers.push(("content-length", size.to_string()));
            let head = answer(StatusCode::OK, &headers, Bytes::new());
            return Ok(Some(overridden(head, set)));
        }
        let read = match Window::of(asked(header(&parts.headers, "range")), size) {
            Window::Whole => {
                let body = outbox.body(record, None);
                read_answer(StatusCode::OK, &headers, size, body)
            }
            Window::Part(range) => {
                let (start, len) = (range.offset(), range.size());
                let last = start + len - 1;
                headers.push(("content-range", format!("bytes {start}-{last}/{size}")));
                let body = outbox.body(record, Some((start, len)));
                read_answer(StatusCode::PARTIAL_CONTENT, &headers, len, body)
            }
            Window::Unsatisfiable => return Err(S3Error::invalid_range(size)),
        };
        Ok(Some(overridden(read, set)))
    }
}
