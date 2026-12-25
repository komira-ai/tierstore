//! The calls of [`S3Store`] that never hold an object whole: a read that gives the answer's body
//! as the pieces it arrives in ([`S3Store::get_stream`]), the same for a range of the object only
//! if it still has a given entity tag ([`S3Store::get_stream_if_match`]), and a conditional
//! replacement that sends
//! the new body as it is given ([`S3Store::put_stream_if_match`], and [`S3Store::put_stream_if_match_unsized`]
//! for a body whose length is not known).
//!
//! A read is one GET, whole or ranged. The answer's headers must arrive within `request_timeout`,
//! and then each piece of the body within `request_timeout` of the one before, so a body of any
//! size may take as long as it needs while it keeps arriving, as a ranged read does. The request
//! is sent again after a failure in transport before the response headers arrived; once valid
//! headers have arrived the read is given, and a failure after that, even before the first body
//! byte, is the end of the body, an error, and the caller starts the read again. The entity tag
//! is that of the answer's own headers, so the bytes and the tag belong to one object.

use std::sync::Arc;

use bytes::Bytes;
use futures::StreamExt;
use futures::stream::{self, BoxStream};
use reqwest::{Response, StatusCode};

use super::multipart::{Rule, base64_of};
use super::tagged::{GENERATION_META, PutAnswer, header, retrying};
use super::{Conn, S3Store, SINGLE_PUT_MAX, cut_put, failure, multipart, times, transport};
use crate::body::Unsized;
use crate::{BodyStream, ByteRange, ObjectKey, ObjectStoreError};

/// The pieces of the body of a read, in order. A piece that is an error ends the body: the
/// bytes before it were not all that was asked for.
pub type ObjectBody = BoxStream<'static, Result<Bytes, ObjectStoreError>>;

/// An object, or a range of it, being read: the tag of the answer and the body as it arrives.
pub struct ObjectRead {
    /// The entity tag of the answer, as the store sends it (quotes included), if it sends one:
    /// the tag of the object the body is read from.
    pub etag: Option<String>,
    /// The size of the whole object, not of the bytes read: the `Content-Length` of an answer to
    /// a read of the whole object, the total of the `Content-Range` of an answer to a ranged one.
    /// `None` if a whole read's answer carries no `Content-Length`.
    pub size: Option<u64>,
    /// When the object was last written, in milliseconds since the Unix epoch, from the answer's
    /// `Last-Modified`; `None` if the answer carries none or one that is not a date.
    pub modified_millis: Option<u64>,
    /// The write token the object was written with, from the answer's `x-amz-meta-write-token`,
    /// as a HEAD gives it ([`ObjectHead::write_token`](super::ObjectHead::write_token)); `None` if
    /// the answer carries none.
    pub write_token: Option<String>,
    /// The bytes, in pieces. It ends without an error only when the whole body came: the HTTP
    /// client fails a body that is shorter than the `Content-Length` of the answer.
    pub body: ObjectBody,
}

/// The pieces of the body of `resp`, until it ends or fails. The HTTP client enforces the
/// `Content-Length` the answer states, so a body cut short is a transport error and not an end.
fn pieces(conn: Arc<Conn>, resp: Response) -> ObjectBody {
    let step = |state: Option<(Arc<Conn>, Response)>| async move {
        let (conn, mut resp) = state?;
        let next = match conn.within(resp.chunk()).await {
            Ok(Ok(next)) => next,
            Ok(Err(error)) => return Some((Err(transport(error)), None)),
            Err(stalled) => return Some((Err(stalled), None)),
        };
        #[cfg(test)]
        super::read_limit_tests::took_body(next.as_ref().map_or(0, Bytes::len));
        next.map(|piece| (Ok(piece), Some((conn, resp))))
    };
    stream::unfold(Some((conn, resp)), step).boxed()
}

impl S3Store {
    /// Reads the object, or `range` of it (cut at the end of the object), as the pieces of the
    /// answer's body.
    ///
    /// # Errors
    /// [`ObjectStoreError::NotFound`] if no object has the key.
    /// [`ObjectStoreError::InvalidRange`] if the store answers 416, as it does to a range that
    /// starts at or past the end. [`ObjectStoreError::Protocol`] if a ranged read is answered with
    /// the whole object or with a `Content-Range` other than the one asked for. Errors of the body
    /// come as the last piece of [`ObjectRead::body`].
    pub async fn get_stream(
        &self,
        key: &ObjectKey,
        range: Option<ByteRange>,
    ) -> Result<ObjectRead, ObjectStoreError> {
        retrying(&self.conn.tuning, move || {
            self.open_read(key, range, None, &|| {})
        })
        .await
    }

    /// Reads `range` of the object (cut at the end of the object) as [`S3Store::get_stream`]
    /// does, with `If-Match: <etag>` on the GET (the tag sent as it is, quotes included as the
    /// store sent it): the store answers with the bytes only if the object still has that entity
    /// tag, so the bytes are never those of an object written to the key since the tag was read.
    ///
    /// # Errors
    /// As [`S3Store::get_stream`]; and [`ObjectStoreError::Service`] with status 412 if the
    /// object has another entity tag.
    pub async fn get_stream_if_match(
        &self,
        key: &ObjectKey,
        range: ByteRange,
        etag: &str,
    ) -> Result<ObjectRead, ObjectStoreError> {
        self.get_stream_if_match_sent(key, range, etag, &|| {})
            .await
    }

    /// [`S3Store::get_stream_if_match`], calling `sent` each time the GET is handed to a
    /// connection: after its wait for a place of the store's pool of connections (`slots.rs`), if
    /// it had to wait, and before it is signed. It is called once for a GET sent once, and again
    /// for each send after a failure (to the next endpoint, or a read started again); a request
    /// refused a place is never handed over, and `sent` is not called for it. So the caller can
    /// tell its own wait for a connection from the store's time.
    ///
    /// # Errors
    /// As [`S3Store::get_stream_if_match`].
    pub async fn get_stream_if_match_sent(
        &self,
        key: &ObjectKey,
        range: ByteRange,
        etag: &str,
        sent: &(dyn Fn() + Sync),
    ) -> Result<ObjectRead, ObjectStoreError> {
        let asked = Some(range);
        retrying(&self.conn.tuning, move || {
            self.open_read(key, asked, Some(etag), sent)
        })
        .await
    }

    async fn open_read(
        &self,
        key: &ObjectKey,
        range: Option<ByteRange>,
        if_match: Option<&str>,
        sent: &(dyn Fn() + Sync),
    ) -> Result<ObjectRead, ObjectStoreError> {
        let ranged = range.map(|asked| {
            (
                "range",
                format!("bytes={}-{}", asked.offset(), asked.last()),
            )
        });
        let condition = if_match.map(|etag| ("if-match", etag.to_owned()));
        let headers: Vec<(&'static str, String)> = ranged.into_iter().chain(condition).collect();
        let resp = self.conn.send_read(key, headers, sent).await?;
        let size = match (resp.status(), range) {
            (StatusCode::OK, None) => resp.content_length(),
            (StatusCode::PARTIAL_CONTENT, Some(asked)) => {
                let length = resp.content_length();
                let length = length.ok_or_else(|| bad(key, "a 206 without Content-Length"))?;
                let said = header(&resp, "content-range");
                let held = usize::try_from(length).unwrap_or(usize::MAX);
                let total = check_partial(said, asked, held).map_err(|why| bad(key, &why))?;
                Some(total)
            }
            (StatusCode::OK, Some(_)) => {
                let why = "answered 200 to a ranged read: the store ignored Range";
                return Err(bad(key, why));
            }
            (StatusCode::NOT_FOUND, _) => return Err(ObjectStoreError::NotFound(key.clone())),
            (StatusCode::RANGE_NOT_SATISFIABLE, Some(asked)) => {
                return Err(ObjectStoreError::InvalidRange {
                    key: key.clone(),
                    range: asked,
                });
            }
            (StatusCode::PARTIAL_CONTENT, None) => {
                return Err(bad(key, "answered 206 to a read of the whole object"));
            }
            _ => return Err(self.conn.within(failure(resp)).await?),
        };
        let etag = header(&resp, "etag").map(str::to_owned);
        let modified_millis = header(&resp, "last-modified").and_then(times::http_date_millis);
        let write_token = header(&resp, cut_put::TOKEN_META).map(str::to_owned);
        let body = pieces(Arc::clone(&self.conn), resp);
        Ok(ObjectRead {
            etag,
            size,
            modified_millis,
            write_token,
            body,
        })
    }

    /// Replaces the object only if its entity tag is `etag` (`If-Match`, the tag sent as it is),
    /// with `len` bytes taken from `body` as they are sent, and gives the tag of the new object as
    /// the store sends it.
    ///
    /// A body of at most [`S3Tuning::single_put_max`](super::S3Tuning::single_put_max) bytes is
    /// streamed as one PUT, as [`put_stream`](crate::ObjectStore::put_stream) does; a longer one is a multipart upload
    /// whose completion carries `If-Match`, so the object is replaced only in the last request,
    /// after the whole body was read, and the upload is aborted on any failure. A body that fails
    /// or has another length than `len` replaces nothing. The write is sent once.
    ///
    /// # Errors
    /// As [`put_if_match`](Self::put_if_match), and the body's error, or
    /// [`ObjectStoreError::Body`] for a body of another length than `len`.
    pub async fn put_stream_if_match(
        &self,
        key: &ObjectKey,
        len: u64,
        body: BodyStream,
        etag: &str,
    ) -> Result<String, ObjectStoreError> {
        let done = if self.sends_whole(len) {
            let condition = Some(("if-match", etag.to_owned()));
            self.put_whole(key, len, body, condition).await?
        } else {
            multipart::put(&self.conn, key, len, body, Rule::Match(etag), (None, None)).await?
        };
        done.ok_or_else(|| bad(key, "the answer carries no ETag"))
    }

    /// Creates the object, unmarked, only if the key has none, with `len` bytes taken from `body`
    /// as they are sent, and gives the tag of the new object as the store sends it (the `ETag` of
    /// the answer to the write that made it, as [`put_new_tagged`](Self::put_new_tagged) does).
    ///
    /// A body of at most [`S3Tuning::single_put_max`](super::S3Tuning::single_put_max) bytes is
    /// streamed as one PUT with `If-None-Match: *`; a longer one is a multipart upload whose completion carries it, so the
    /// object appears only in the last request, after the whole body was read, and the upload is
    /// aborted on any failure. A body that fails or has another length than `len` creates
    /// nothing.
    ///
    /// # Errors
    /// As [`put_new_tagged`](Self::put_new_tagged), and the body's error, or
    /// [`ObjectStoreError::Body`] for a body of another length than `len`.
    pub async fn put_stream_new_tagged(
        &self,
        key: &ObjectKey,
        len: u64,
        body: BodyStream,
    ) -> Result<String, ObjectStoreError> {
        let done = if self.sends_whole(len) {
            self.put_whole(key, len, body, self.create_only()).await?
        } else {
            multipart::put(&self.conn, key, len, body, Rule::Create, (None, None)).await?
        };
        done.ok_or_else(|| bad(key, "the answer carries no ETag"))
    }

    /// [`put_stream_new_tagged`](Self::put_stream_new_tagged) without `if_match`, and
    /// [`put_stream_if_match`](Self::put_stream_if_match) on the tag `if_match` with it, whose
    /// object is written with the write token `token` (`x-amz-meta-write-token`, on the PUT or on
    /// the CreateMultipartUpload), which a HEAD and a GET give back. Gives the tag of the new
    /// object as the store sends it.
    ///
    /// # Errors
    /// As the call it stands for.
    pub async fn put_stream_with_token(
        &self,
        key: &ObjectKey,
        len: u64,
        body: BodyStream,
        if_match: Option<&str>,
        token: [u8; 16],
    ) -> Result<String, ObjectStoreError> {
        let done = if self.sends_whole(len) {
            let named = (cut_put::TOKEN_META, hex::encode(token));
            let (condition, create_only) = match if_match {
                Some(etag) => (Some(("if-match", etag.to_owned())), false),
                None => (self.create_only(), true),
            };
            let headers = std::iter::once(named).chain(condition).collect();
            let answer = self.put_whole_with(key, len, body, headers, create_only);
            answer.await?.etag
        } else {
            let rule = if_match.map_or(Rule::Create, Rule::Match);
            multipart::put(&self.conn, key, len, body, rule, (None, Some(&token))).await?
        };
        done.ok_or_else(|| bad(key, "the answer carries no ETag"))
    }

    /// [`put_stream_new_tagged`](Self::put_stream_new_tagged) without `if_match`, and
    /// [`put_stream_if_match`](Self::put_stream_if_match) on the tag `if_match` with it, whose
    /// object is written with the generation `generation` as its metadata
    /// `x-amz-meta-tierstore-generation` (on the PUT, or on the CreateMultipartUpload, the
    /// completion carrying the condition), which a HEAD gives back in
    /// [`ObjectHead::generation`](super::ObjectHead::generation). Gives the tag of the new object
    /// as the store sends it. The write is sent once.
    ///
    /// # Errors
    /// As the call it stands for, and [`ObjectStoreError::Unsupported`] without `if_match` on a
    /// store that does not claim [`Capabilities::conditional_put`](crate::Capabilities::conditional_put):
    /// without the header the write would replace an object that exists. A 409 is an
    /// [`ObjectStoreError::Service`] with that status, as for any conditional write.
    pub async fn put_stream_generation(
        &self,
        key: &ObjectKey,
        len: u64,
        body: BodyStream,
        if_match: Option<&str>,
        generation: u64,
    ) -> Result<String, ObjectStoreError> {
        if if_match.is_none() && !self.conn.capabilities.conditional_put {
            return Err(ObjectStoreError::Unsupported(
                "a create-only write on a store without conditional puts",
            ));
        }
        let done = if self.sends_whole(len) {
            let named = (GENERATION_META, generation.to_string());
            let condition = match if_match {
                Some(etag) => ("if-match", etag.to_owned()),
                None => ("if-none-match", "*".to_owned()),
            };
            let headers = vec![named, condition];
            let answer = self.put_whole_with(key, len, body, headers, if_match.is_none());
            answer.await?.etag
        } else {
            let rule = if_match.map_or(Rule::Create, Rule::Match);
            let marks = (None, None);
            let stamp = Some(generation);
            let sent = multipart::put_stamped(&self.conn, key, len, body, rule, marks, stamp);
            sent.await?
        };
        done.ok_or_else(|| bad(key, "the answer carries no ETag"))
    }

    /// Whether a body of `len` bytes is sent as one PUT: it is no longer than the store's
    /// `single_put_max`, which is kept to what S3 takes in one.
    pub(super) fn sends_whole(&self, len: u64) -> bool {
        len <= self.single_put_max()
    }

    /// The longest body, in bytes, that is sent as one PUT: the store's `single_put_max`, kept to
    /// what S3 takes in one.
    #[must_use]
    pub fn single_put_max(&self) -> u64 {
        self.conn.tuning.single_put_max.min(SINGLE_PUT_MAX)
    }

    /// The condition of a create-only write: `If-None-Match: *`, if the store claims conditional
    /// writes.
    pub(super) fn create_only(&self) -> Option<(&'static str, String)> {
        let conditional = self.conn.capabilities.conditional_put;
        conditional.then(|| ("if-none-match", "*".to_owned()))
    }

    /// One PUT of `len` bytes taken from `body` as they are sent, never held whole, with
    /// `condition` (`If-Match` or `If-None-Match`) if given. Gives the `ETag` of the answer, quotes
    /// included, if it has one. Sent once. The request is signed `UNSIGNED-PAYLOAD` (see
    /// `parts.rs`, whose watchdog and rules for the body it shares): a body that fails or has
    /// another length than `len` stores nothing on a store that takes a request as whole only
    /// when its body has its `Content-Length` bytes. A store may keep the bytes that came of a
    /// body cut short, as SeaweedFS 4.54 can (see `bound.rs`); there a checksum of the body sent
    /// with it ([`put_whole_with`](Self::put_whole_with)'s headers, as
    /// [`put_stream_new_sha256`](Self::put_stream_new_sha256) and
    /// [`put_stream_new_checked`](Self::put_stream_new_checked) send) refuses it, and the look
    /// after a PUT that got no answer removes an object of the wrong length it made
    /// (`cut_put.rs`).
    pub(super) async fn put_whole(
        &self,
        key: &ObjectKey,
        len: u64,
        body: BodyStream,
        condition: Option<(&'static str, String)>,
    ) -> Result<Option<String>, ObjectStoreError> {
        let answer = self.put_whole_answered(key, len, body, condition).await?;
        Ok(answer.etag)
    }

    /// [`put_whole`](Self::put_whole), giving what the answer says of the object: its `ETag` and
    /// its `Last-Modified`, each if the answer has it.
    pub(super) async fn put_whole_answered(
        &self,
        key: &ObjectKey,
        len: u64,
        body: BodyStream,
        condition: Option<(&'static str, String)>,
    ) -> Result<PutAnswer, ObjectStoreError> {
        let create_only = condition
            .as_ref()
            .is_some_and(|(name, _)| *name == "if-none-match");
        let headers = condition.into_iter().collect();
        self.put_whole_with(key, len, body, headers, create_only)
            .await
    }

    /// [`put_whole_answered`](Self::put_whole_answered) with `headers` as they are, and the PUT's
    /// own token (`x-amz-meta-write-token`): the one `headers` carry if they carry one (the
    /// caller's, [`PutChecksums::write_token`]), else one drawn for this PUT; a 412 is
    /// [`ObjectStoreError::AlreadyExists`] if `create_only` (the headers carry `If-None-Match: *`).
    /// The PUT carries `Content-Type` ([`cut_put::OBJECT_TYPE`]). A PUT that got no answer is
    /// followed by the look at the key of `cut_put.rs`, in a task of its own: its error is given at
    /// once. A PUT that never reached the store is not looked after. A create-only PUT is preceded
    /// by the repair of `cut_put.rs` where the store has a record of a PUT to the key that got no
    /// answer.
    pub(super) async fn put_whole_with(
        &self,
        key: &ObjectKey,
        len: u64,
        body: BodyStream,
        mut headers: Vec<(&'static str, String)>,
        create_only: bool,
    ) -> Result<PutAnswer, ObjectStoreError> {
        let named = headers
            .iter()
            .find(|(name, _)| *name == cut_put::TOKEN_META);
        let token = match named {
            Some((_, token)) => token.clone(),
            None => {
                let token = cut_put::token();
                headers.push((cut_put::TOKEN_META, token.clone()));
                token
            }
        };
        headers.push(("content-type", cut_put::OBJECT_TYPE.to_owned()));
        if create_only {
            self.repair_before_create(key).await;
        }
        let sent = self.conn.send_streamed(key, &[], headers, len, body).await;
        let resp = match sent {
            Ok(resp) => resp,
            // The store never saw it: nothing to look for.
            Err(failed) if failed.unsent => return Err(failed.error),
            Err(failed) => {
                self.look_after_cut(key, len, token);
                return Err(failed.error);
            }
        };
        match resp.status() {
            StatusCode::OK => Ok(PutAnswer {
                etag: header(&resp, "etag").map(str::to_owned),
                modified_millis: header(&resp, "last-modified").and_then(times::http_date_millis),
            }),
            StatusCode::NOT_FOUND => Err(ObjectStoreError::NotFound(key.clone())),
            StatusCode::PRECONDITION_FAILED if create_only => {
                Err(ObjectStoreError::AlreadyExists(key.clone()))
            }
            _ => Err(self.conn.within(failure(resp)).await?),
        }
    }

    /// [`put_stream_new_tagged`](Self::put_stream_new_tagged) for a caller that can do without the
    /// tag: gives what the answer to the write that made the object says (a PUT's answer, or the
    /// completion of the multipart upload, whose answer has an `ETag` and no `Last-Modified`),
    /// and an answer with no `ETag` is not an error (the object is made).
    ///
    /// # Errors
    /// As [`put_stream_new_tagged`](Self::put_stream_new_tagged), except that no `ETag` is not a
    /// [`ObjectStoreError::Protocol`].
    pub async fn put_stream_new_answered(
        &self,
        key: &ObjectKey,
        len: u64,
        body: BodyStream,
    ) -> Result<PutAnswer, ObjectStoreError> {
        let none = PutChecksums::default();
        self.put_stream_new_checked(key, len, body, none).await
    }

    /// [`put_stream_new_answered`](Self::put_stream_new_answered), with the digests of the body
    /// that `checksums` names on its PUT for the store to check (see [`PutChecksums`]). A body
    /// sent as a multipart upload carries none of the digests, and the write token on its
    /// CreateMultipartUpload.
    ///
    /// # Errors
    /// As [`put_stream_new_answered`](Self::put_stream_new_answered), and a
    /// [`ObjectStoreError::Service`] error 400 (code `BadDigest` among others) for a body the
    /// store found not to be what `checksums` says.
    pub async fn put_stream_new_checked(
        &self,
        key: &ObjectKey,
        len: u64,
        body: BodyStream,
        checksums: PutChecksums,
    ) -> Result<PutAnswer, ObjectStoreError> {
        if !self.conn.capabilities.conditional_put {
            return Err(ObjectStoreError::Unsupported(
                "a create-only write on a store without conditional puts",
            ));
        }
        if self.sends_whole(len) {
            let mut headers = checksums.headers();
            headers.extend(self.create_only());
            return self.put_whole_with(key, len, body, headers, true).await;
        }
        let named = (None, checksums.write_token.as_ref());
        let etag = multipart::put(&self.conn, key, len, body, Rule::Create, named).await?;
        Ok(PutAnswer {
            etag,
            modified_millis: None,
        })
    }

    /// Writes the object whether the key has one or not (a plain PUT: no `If-None-Match`, no
    /// `If-Match`), with `len` bytes taken from `body` as they are sent, and gives what the
    /// answer to the write that made it says, as [`put_stream_new_answered`](Self::put_stream_new_answered)
    /// does. Works on a store without conditional writes too.
    ///
    /// A body of at most [`S3Tuning::single_put_max`](super::S3Tuning::single_put_max) bytes is
    /// streamed as one PUT; a longer one is a multipart upload whose completion carries no
    /// condition, so the object appears only in the last request, after the whole body was read,
    /// and the upload is aborted on any failure. A body that fails or has another length than
    /// `len` writes nothing. The write is sent once.
    ///
    /// # Errors
    /// The body's error, [`ObjectStoreError::Body`] for a body of another length than `len`, and
    /// the store's refusal.
    pub async fn put_stream_replacing_answered(
        &self,
        key: &ObjectKey,
        len: u64,
        body: BodyStream,
    ) -> Result<PutAnswer, ObjectStoreError> {
        let none = PutChecksums::default();
        self.put_stream_replacing_checked(key, len, body, none)
            .await
    }

    /// [`put_stream_replacing_answered`](Self::put_stream_replacing_answered), with the digests of
    /// the body that `checksums` names on its PUT for the store to check (see [`PutChecksums`]).
    /// A body sent as a multipart upload carries none of the digests, and the write token on its
    /// CreateMultipartUpload.
    ///
    /// # Errors
    /// As [`put_stream_replacing_answered`](Self::put_stream_replacing_answered), and a
    /// [`ObjectStoreError::Service`] error 400 (code `BadDigest` among others) for a body the
    /// store found not to be what `checksums` says.
    pub async fn put_stream_replacing_checked(
        &self,
        key: &ObjectKey,
        len: u64,
        body: BodyStream,
        checksums: PutChecksums,
    ) -> Result<PutAnswer, ObjectStoreError> {
        if self.sends_whole(len) {
            let headers = checksums.headers();
            return self.put_whole_with(key, len, body, headers, false).await;
        }
        let named = (None, checksums.write_token.as_ref());
        let etag = multipart::put(&self.conn, key, len, body, Rule::Replace, named).await?;
        Ok(PutAnswer {
            etag,
            modified_millis: None,
        })
    }

    /// [`put_stream_if_match`](Self::put_stream_if_match) for a body whose length is not known,
    /// which is never held whole: the first [`PART_BYTES`](super::PART_BYTES) of it are read, and if the body ends
    /// there it is one PUT with `If-Match`; if it has more, it is a multipart upload whose parts
    /// of [`PART_BYTES`](super::PART_BYTES) are each sent as soon as they are full (so the upload moves while the
    /// body is still being given), completed with `If-Match` after the whole body was read, and
    /// aborted on any failure. At most one part and one piece of the body are held. The object is
    /// replaced only by the last request; the write is sent once.
    ///
    /// # Errors
    /// As [`put_stream_if_match`](Self::put_stream_if_match), and the body's error.
    pub async fn put_stream_if_match_unsized(
        &self,
        key: &ObjectKey,
        body: BodyStream,
        etag: &str,
    ) -> Result<String, ObjectStoreError> {
        let mut rest = Unsized::new(body);
        let first = rest.next(multipart::part_len(&self.conn.tuning)).await?;
        if !rest.more().await? {
            return self.put_if_match(key, first, etag).await;
        }
        let done = multipart::put_unsized(&self.conn, key, first, rest, etag).await?;
        done.ok_or_else(|| bad(key, "the completion carries no ETag"))
    }
}

/// The digests of a body that its PUT names for the store to check against the bytes it takes:
/// a store that checks them refuses a body that is not them (400 `BadDigest`), one cut short
/// included, and keeps nothing of it. Amazon S3, MinIO and SeaweedFS check both. Each is the
/// digest of the whole body, known before it is sent; a body whose digests are not known is sent
/// with none ([`PutChecksums::default`]).
///
/// It also carries the name the caller gives the object it writes, `write_token`, which is not a
/// digest but is, like them, known before the body.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PutChecksums {
    /// The MD5 of the body, sent as `Content-MD5`.
    pub md5: Option<[u8; 16]>,
    /// The SHA-256 of the body, sent as `x-amz-checksum-sha256`.
    pub sha256: Option<[u8; 32]>,
    /// The write token of the object, which the write sends as the metadata
    /// `x-amz-meta-write-token` (32 lower-case hex digits), on the single PUT or on the
    /// CreateMultipartUpload, and which a HEAD gives back ([`ObjectHead::write_token`](super::ObjectHead::write_token)).
    /// None: a single PUT draws a token of its own, as every single PUT does, and a multipart
    /// upload carries none.
    pub write_token: Option<[u8; 16]>,
}

impl PutChecksums {
    /// The headers that carry the digests and the write token.
    fn headers(self) -> Vec<(&'static str, String)> {
        let md5 = self.md5.map(|md5| ("content-md5", base64_of(&md5)));
        let sha256 = self
            .sha256
            .map(|sha256| ("x-amz-checksum-sha256", base64_of(&sha256)));
        let token = self
            .write_token
            .map(|token| (cut_put::TOKEN_META, hex::encode(token)));
        md5.into_iter().chain(sha256).chain(token).collect()
    }
}

/// A protocol error of a read or write of `key`.
fn bad(key: &ObjectKey, why: &str) -> ObjectStoreError {
    ObjectStoreError::Protocol(format!("{key}: {why}"))
}

/// The protocol error of a body that is longer than the `limit` bytes asked for.
pub(super) fn too_long(limit: u64) -> ObjectStoreError {
    ObjectStoreError::Protocol(format!(
        "the body is longer than the {limit} bytes asked for"
    ))
}

/// Checks a 206 answer: `Content-Range` must name exactly the bytes asked for (cut at
/// the end of the object) and the body must be that long. Gives the size of the whole object,
/// the total of the `Content-Range`.
pub(super) fn check_partial(
    content_range: Option<&str>,
    range: ByteRange,
    body_len: usize,
) -> Result<u64, String> {
    let cr = content_range.ok_or("206 without Content-Range")?;
    let parsed = cr.strip_prefix("bytes ").and_then(|rest| {
        let (span, total) = rest.split_once('/')?;
        let (first, last) = span.split_once('-')?;
        Some((
            first.parse::<u64>().ok()?,
            last.parse::<u64>().ok()?,
            total.parse::<u64>().ok()?,
        ))
    });
    let Some((first, last, total)) = parsed else {
        return Err(format!("Content-Range {cr:?} does not parse"));
    };
    let want_last = range.last().min(total.saturating_sub(1));
    if first != range.offset() || last != want_last || last < first {
        return Err(format!(
            "asked for bytes {}-{} and got Content-Range {cr:?}",
            range.offset(),
            range.last()
        ));
    }
    if body_len as u64 != last - first + 1 {
        return Err(format!(
            "Content-Range {cr:?} but the body has {body_len} bytes"
        ));
    }
    Ok(total)
}
