//! The S3 front's writes behind and its reads of the outbox (`docs/design/ack-levels.md`, 6.1,
//! 7.5 and 8.1; slice 5 of section 16).
//!
//! A `PUT` that streams its body (plain or create-only, not a copy, a part or an `If-Match` swap)
//! and a `DELETE` of an object go behind when [`ack::behind_of`] says so and the outbox takes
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
//! landing first, it would be overwritten by the older record's copy. A put, delete, copy (of the
//! key or from it) or completion of a multipart upload of such a key is `503 SlowDown`, as is a
//! write behind the outbox cannot take while the key has a record. (The barriers of slice 9 make
//! such a write wait instead.)
//!
//! A `GET` or `HEAD` asks the outbox first: a live record is served from its lane, whole or by
//! range, with its SHA-256 as the `ETag`, its conditions judged against it, and its level in
//! `x-tierstore-ack`; a delete not yet passed is `404`, whatever the upstream holds.

use std::sync::Arc;

use bytes::Bytes;
use hyper::body::Body;
use hyper::http::request::Parts;
use hyper::{Method, StatusCode};

use super::ack::{HEADER, WriteBehind, level_name};
use super::copy::copy_source;
use super::{
    MULTIPART, Writes, asked, conditional, object_headers, overridden, overrides, read_answer,
    refuse_reserved, refuse_unstorable,
};
use crate::server::Server;
use crate::server::outbox::node::{Found, Outbox, Reserve, Slot};
use crate::server::reply::{Answer, S3Error, answer};
use crate::server::request::{BoxError, Check, Query, Reader, Refused, Target, header, pieces};
use crate::{Error, Window};

/// A write the outbox took: where it goes, and its place.
pub(super) struct Taken {
    write: WriteBehind,
    slot: Slot,
}

/// The refusal of a write through of `key`, which has a record not yet passed.
fn held(key: &str) -> S3Error {
    let why = format!("{key} has a write behind that has not reached the upstream yet");
    S3Error::from(Error::SlowDown(why))
}

/// The refusal of a write of `key`, under the open prefix `prefix`, by a process that does not
/// own the outbox.
pub(in crate::server) fn not_owner(key: &str, prefix: &str) -> Error {
    Error::SlowDown(format!(
        "{key} is under {prefix}, which only the process that holds the cache lock writes; this one does not hold it"
    ))
}

impl Server {
    /// The outbox of the node's cache, if it has one.
    pub(in crate::server) fn outbox(&self) -> Option<&Arc<Outbox>> {
        self.config.cache.as_ref()?.outbox()
    }

    /// Whether the request `parts` of `target` goes behind (`behind` says where, if it may), and
    /// if it does, its place in the outbox: only a put that streams its body as a plain or
    /// create-only put (`writes`, as `conditional::streamed` made it), or a delete of an object.
    ///
    /// # Errors
    /// `503 SlowDown` for a write of a key with a record not yet passed that does not go behind,
    /// a copy from such a key, and a write of a key under an open prefix in a process that does
    /// not own the outbox.
    pub(super) fn taken_behind(
        &self,
        parts: &Parts,
        target: &Target,
        query: &Query,
        writes: Option<Writes<'_>>,
        behind: Option<WriteBehind>,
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
            return match write.outbox.reserve(key) {
                Reserve::Behind(slot) => Ok(Some(Taken { write, slot })),
                Reserve::Held => Err(held(key)),
                Reserve::Through => Ok(None),
                Reserve::NotOwner => Err(S3Error::from(not_owner(key, &write.behind.open.prefix))),
            };
        }
        if writes_key && outbox.has_record(key) {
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
        let refused = Refused::default();
        let body = pieces(reader, check, refused.clone());
        let behind = &write.behind;
        let put = write
            .outbox
            .put(slot, behind, key, create_only, len, body)
            .await;
        if let Some(error) = refused.take() {
            return Err(error);
        }
        let written = put.map_err(S3Error::from)?;
        let headers = [
            ("etag", format!("\"{}\"", written.sha256)),
            (HEADER, level_name(behind.level).to_owned()),
        ];
        Ok(answer(StatusCode::OK, &headers, Bytes::new()))
    }

    /// Writes the delete of `key` into the outbox: `204`, as a delete through is.
    pub(super) async fn delete_behind(&self, key: &str, taken: Taken) -> Result<Answer, S3Error> {
        refuse_reserved(key)?;
        let Taken { write, slot } = taken;
        let behind = &write.behind;
        write
            .outbox
            .delete(slot, behind, key)
            .await
            .map_err(S3Error::from)?;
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
