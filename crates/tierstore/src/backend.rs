//! The minimal API of an S3-compatible store, as this crate uses it.

use async_trait::async_trait;
use bytes::{Bytes, BytesMut};
use futures::StreamExt;
use futures::stream::BoxStream;
#[cfg(feature = "s3")]
use objstore_s3::s3::{Connections, OpTimes, RequestOp};

use crate::{BodyDigests, Error, PutClaim, PutKind, Sha256Put, ShortObjects};
use crate::{StoreCopy, Stub, TreeDigest};

#[path = "backend_list.rs"]
mod list;
#[path = "backend_open.rs"]
mod open;
#[path = "backend_pages.rs"]
mod pages;
#[path = "backend_range.rs"]
mod range;
#[path = "backend_staged.rs"]
mod staged;

#[cfg(feature = "s3")]
pub(crate) use list::Cursor;
pub use list::{ListCursor, Listed, ListedPage};
pub(crate) use open::open_by_head;
pub use pages::{OpenUpload, UploadedPart, UploadsAfter};
pub(crate) use pages::{part_page, upload_page};
pub use range::{ByteRange, Span, Window};
pub use staged::Staged;

/// The body of a part of a multipart upload, as the chunks it arrives in, so that a part of any
/// size is stored without being held in memory whole.
///
/// A chunk that is an error ends the body: the backend stores nothing of the part and gives
/// that error.
pub type PartBody<'a> = BoxStream<'a, Result<Bytes, Error>>;

/// The bytes of a read as the chunks they arrive in, so that a reader of an object of any size
/// holds one chunk at a time. A chunk that is an error ends the body: the bytes before it were
/// not the whole of what was asked, and a reader must not take the body for complete.
pub type ReadBody = BoxStream<'static, Result<Bytes, Error>>;

/// The error of a multipart call that a backend does not override.
fn not_supported(call: &str) -> Error {
    Error::Unsupported(format!(
        "{call}: this backend does not do multipart uploads"
    ))
}

/// A read that is open: the object's [`Meta`], the [`Window`] of it that the body holds, and the
/// body as the chunks it arrives in. See [`Backend::open_read`].
pub struct Opened {
    /// What the object that the body is read from is.
    pub meta: Meta,
    /// Which bytes of that object the body holds.
    pub window: Window,
    /// The bytes, as in [`ReadBody`]; empty for an [`Window::Unsatisfiable`] window.
    pub body: ReadBody,
}

impl Opened {
    /// The number of bytes the body is to give.
    #[must_use]
    pub fn served(&self) -> u64 {
        self.window.bytes(self.meta.size)
    }
}

impl std::fmt::Debug for Opened {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Opened")
            .field("meta", &self.meta)
            .field("window", &self.window)
            .finish_non_exhaustive()
    }
}

/// What a HEAD says about an object: its size, a content tag and when it was last written.
///
/// Two objects are taken to hold the same bytes when [`Meta::same_content`] says so, so a
/// backend's tag must be a function of the content (a checksum, or an entity tag that the
/// backend computes from the bytes) and the same function on both sides of a comparison. The
/// time of the last write is not part of the content: it is a backend's own clock.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Meta {
    /// The object's size in bytes.
    pub size: u64,
    /// The object's content tag, compared as it is.
    pub tag: String,
    /// When the object was last written, in milliseconds since the Unix epoch, as the
    /// backend's clock counts them (a backend with a coarser clock, whole seconds as S3 has,
    /// gives equal times to objects written close together).
    pub modified: u64,
    /// The write token the object was written with ([`BodyDigests::write_token`], 32 lower-case
    /// hex digits), as a HEAD ([`Backend::head`]) of a backend that keeps them
    /// ([`Backend::keeps_write_tokens`]) gives it; none for an object written without one, and
    /// the meta of a read may leave it out. It names the write, not the content: it is no part of
    /// [`Meta::same_content`].
    pub write_token: Option<String>,
    /// What the object stands for if it is a stub ([`Stub`]): the zero-byte object an eviction
    /// left at the key of an object it took out of the hot tier, as a HEAD ([`Backend::head`]) of a
    /// backend that writes stubs ([`Backend::put_stub`]) gives it. None for any other object; the
    /// meta of a read may leave it out, and gives no more than its size then.
    pub stub: Option<Stub>,
    /// The generation the object was written at ([`Backend::put_stream_generation`], the metadata
    /// `x-amz-meta-tierstore-generation`), as a HEAD ([`Backend::head`]) of a backend that keeps it
    /// gives it; none for an object written without one, which counts as generation 0, and the
    /// meta of a read may leave it out. It names the write, not the content: it is no part of
    /// [`Meta::same_content`].
    pub generation: Option<u64>,
}

/// The condition of a put that writes a generation ([`Backend::put_stream_generation`];
/// `docs/design/write-behind-ownership.md`, section 5.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PutCondition<'a> {
    /// Only where the key has no object (`If-None-Match: *`).
    Absent,
    /// Only in place of the object whose content tag is this (`If-Match`), without quotes.
    Tag(&'a str),
}

/// What a backend's answer to a create-only put says of the object it made, so that a caller that
/// keeps a copy need not ask with a HEAD.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PutAnswer {
    /// The object's content tag, as [`Meta::tag`] has it for the same object.
    pub tag: String,
    /// When the object was last written, in milliseconds, if the answer says (S3's answer to a PUT
    /// does not); `None` leaves the time to the caller.
    pub modified: Option<u64>,
}

impl Meta {
    /// Whether both describe the same bytes: the same size and the same content tag.
    #[must_use]
    pub fn same_content(&self, other: &Meta) -> bool {
        (self.size, &self.tag) == (other.size, &other.tag)
    }
}

/// An S3-compatible object store with the calls this crate needs, and no more.
///
/// Objects are immutable: a key is written once. The exception is the few small objects that
/// the proxy and the reconciler keep for themselves (the lease, the checkpoints, the usage),
/// which [`Backend::put_if_match`] rewrites in place. The trait is used as `dyn Backend`, so
/// a proxy holds its two tiers without a type parameter.
///
/// An implementation over a network bounds each call with a timeout of its own: the proxy
/// and the reconciler wait for the calls they make, and a call that never returns stops the
/// copies to the cold tier and the deletes behind it. The exception is [`Backend::upload_part`],
/// whose time is set by the client that sends the part (see there).
#[async_trait]
pub trait Backend: Send + Sync {
    /// Whether a streamed body (of [`Backend::put_stream`] or [`Backend::upload_part_with_len`])
    /// must come with its length for the backend to avoid holding it whole. A store that needs
    /// the length of a request before it is sent (S3 does) says `true`: given no length it
    /// collects the body first, which is memory the client chooses. The S3 front refuses a
    /// request without a `Content-Length` (411) before reading its body when this is `true`.
    /// The default is `false`.
    fn needs_length(&self) -> bool {
        false
    }

    /// Whether the backend writes the object of [`Backend::put_stream_digested`] with the write
    /// token its [`BodyDigests::write_token`] names, and gives it back in [`Meta::write_token`]
    /// (S3 keeps it as the object's metadata `x-amz-meta-write-token`). The proxy names the object
    /// of a put in its marker (the marker's `put`) only over a hot tier that says `true`. The
    /// default is `false`: the token is not kept.
    fn keeps_write_tokens(&self) -> bool {
        false
    }

    /// Whether the store itself judges the tag of [`Backend::delete_if_match`] in the one step
    /// that deletes, so that an object put after the caller read the tag is never removed by it:
    /// `true` for the in-memory backend, and for the S3 backend whose tier's `conditional_delete`
    /// setting is on (it sends `If-Match` with the DELETE and trusts the store to enforce it). The
    /// default is `false`: the tag is read before a plain DELETE, or the call is refused. The
    /// proxy puts a plain put's object without a lock only over a hot tier that says `true`
    /// (`docs/design/hot-tier-at-store-speed.md`, 4.1 and 4.3).
    fn deletes_conditionally(&self) -> bool {
        false
    }

    /// The longest object, in bytes, that the backend writes with one request; it writes a longer
    /// one in several (an S3 multipart upload, whose completion is what a create-only write
    /// is refused at, after every part is sent). `None` for a backend with no such limit, which is
    /// the default.
    fn single_put_max(&self) -> Option<u64> {
        None
    }

    /// Whether a create-only write of a key the backend holds is refused only after the whole body
    /// was taken in (`true` for [`Proxy`](crate::Proxy)); `false`, the default, by `If-None-Match`.
    fn refuses_held_key_after_body(&self) -> bool {
        false
    }

    /// The times of the requests of `op` the backend has sent to its store so far: those of the
    /// S3 client of a store over S3; none, the default, for a backend that sends no requests.
    /// With the feature `s3` alone, which brings the S3 client and its operations.
    #[cfg(feature = "s3")]
    fn request_times(&self, _op: RequestOp) -> OpTimes {
        OpTimes::default()
    }

    /// The pools of the connections of the backend's S3 client to each of its endpoints
    /// ([`S3Store::connections`](objstore_s3::s3::S3Store::connections)): what they are doing now,
    /// for `/metricz`, and for another client of the same endpoints to share. None, the default,
    /// for a backend that is not over an S3 client. With the feature `s3` alone.
    #[cfg(feature = "s3")]
    fn connections(&self) -> Option<Connections> {
        None
    }

    /// Writes an object, only if the key does not exist (`If-None-Match: *`).
    ///
    /// # Errors
    /// [`Error::AlreadyExists`] if the key exists; the stored object is left as it was.
    /// [`Error::Full`] if the backend has no room for the object.
    async fn put(&self, key: &str, body: Bytes) -> Result<(), Error>;

    /// As [`Backend::put`], and gives the content tag of the object this write created, the tag
    /// a later [`Backend::delete_if_match`] must name to delete exactly this object.
    ///
    /// A backend that can must bind the tag to the write itself (the memory backend and the
    /// directory backend know it from the bytes they publish, S3 sends it as the `ETag` of the
    /// answer to the PUT), so that an object another writer puts under the key afterwards is
    /// never taken for this one. The provided implementation reads the tag with a HEAD after the
    /// write, which is not bound to it (the object may have been replaced between the two); it
    /// serves the fakes of tests, and every backend a proxy uses as its hot tier overrides it.
    ///
    /// # Errors
    /// As [`Backend::put`], and the error of the HEAD for the provided implementation. A write
    /// that succeeded and whose tag was not obtained is an error too: the caller then holds no
    /// tag, and so must delete nothing.
    async fn put_tagged(&self, key: &str, body: Bytes) -> Result<String, Error> {
        self.put(key, body).await?;
        Ok(self.head(key).await?.tag)
    }

    /// As [`Backend::put`], for a body that arrives as chunks: `len` is the number of bytes
    /// `body` is to give, or `None` if the caller does not know.
    ///
    /// The object becomes visible under `key` only after `body` has ended, and a body that ends
    /// with an error leaves nothing: no object under `key`, and nothing left behind that a
    /// listing or a get could find. The call gives that error. That is what lets a caller
    /// verify the bytes as they pass (a checksum is known only at the end) and end the stream
    /// with an error if they are wrong. The implementations of the directory and the S3
    /// backend do not hold the body in memory: the directory backend writes the chunks to a
    /// temporary file and links it to `key` after the last chunk; the S3 backend sends them to
    /// the store as they arrive, as one request or as a multipart upload that is completed (with
    /// `If-None-Match: *`) only after the last chunk, and aborted on any failure. A store that
    /// must know the length of a request before it is sent (S3 does) needs `len`; given
    /// `None`, the S3 backend holds the whole body first.
    ///
    /// The provided implementation collects the chunks and calls [`Backend::put`], which holds
    /// the body whole; it serves a backend that holds its objects in memory anyway, and the
    /// wrappers of other backends override the call to pass the stream on.
    ///
    /// # Errors
    /// As [`Backend::put`], and the error of `body`, if it ends with one.
    async fn put_stream(
        &self,
        key: &str,
        _len: Option<u64>,
        mut body: PartBody<'_>,
    ) -> Result<(), Error> {
        let mut whole = BytesMut::new();
        while let Some(chunk) = body.next().await {
            whole.extend_from_slice(&chunk?);
        }
        self.put(key, whole.freeze()).await
    }

    /// [`Backend::put_stream`], or [`Backend::put_stream_hot_only`] if `hot_only`, giving what the
    /// answer to the write says of the object when that is the tag [`Backend::head`] gives for it
    /// (and `None` when the backend cannot say without another call). For a caller that keeps a
    /// copy of what it writes and would otherwise ask with a HEAD, and for the S3 front (through
    /// [`Backend::put_stream_digested`]), which answers a put with that tag as its `ETag`.
    ///
    /// The provided implementation writes and answers `None`: the caller asks. A backend overrides
    /// it only if the tag of the answer is the tag its HEAD gives, which it must be for as long as
    /// the object stands.
    ///
    /// # Errors
    /// As [`Backend::put_stream`].
    async fn put_stream_answered(
        &self,
        key: &str,
        len: Option<u64>,
        body: PartBody<'_>,
        hot_only: bool,
    ) -> Result<Option<PutAnswer>, Error> {
        if hot_only {
            self.put_stream_hot_only(key, len, body).await?;
        } else {
            self.put_stream(key, len, body).await?;
        }
        Ok(None)
    }

    /// [`Backend::put_stream_answered`] in two steps, for a caller that has something else to
    /// learn before the object may exist: this call takes the body and writes it where no read,
    /// head or listing of the backend finds it, and [`Staged::publish`] then makes the object, as
    /// [`Backend::put_stream_answered`] does, or dropping the [`Staged`] leaves nothing. The
    /// caller learns what it must meanwhile, while the body is written.
    ///
    /// The provided implementation takes nothing: the body is read and written when the staged put
    /// is published. A backend overrides it where it can write the body ahead and make it the
    /// object with a step of its own that cannot fail for the body (a directory: a temporary file,
    /// synced, then linked to the name).
    ///
    /// # Errors
    /// As [`Backend::put_stream_answered`], for the part of the work done here: the body's error,
    /// a refused key, or a store that is full; [`Error::AlreadyExists`] comes only from
    /// [`Staged::publish`].
    async fn stage_stream<'a>(
        &'a self,
        key: &'a str,
        len: Option<u64>,
        body: PartBody<'a>,
        hot_only: bool,
    ) -> Result<Staged<'a>, Error> {
        Ok(Staged::new(
            self.put_stream_answered(key, len, body, hot_only),
        ))
    }

    /// [`Backend::put_stream`] for a writer that cannot be trusted to race: a backend with more
    /// than one tier writes the object to its first tier only, and answers [`Error::SlowDown`] and
    /// stores nothing when that tier has no room (whatever part of the body it took), so that one
    /// create-only write into one tier decides which of two concurrent puts of a key wins. The
    /// default is [`Backend::put_stream`], for a backend with one place to put an object.
    ///
    /// # Errors
    /// As [`Backend::put_stream`].
    async fn put_stream_hot_only(
        &self,
        key: &str,
        len: Option<u64>,
        body: PartBody<'_>,
    ) -> Result<(), Error> {
        self.put_stream(key, len, body).await
    }

    /// [`Backend::put_stream`] for a put that is S3's plain `PUT`: the request has no `If-None-Match`
    /// and no `If-Match`, so a key that exists is replaced and the last writer wins. `claim` names
    /// the content tags the body is known to have (see [`PutClaim`]); a body whose tag the key has
    /// already may be answered without a write, and a body that is not written is read to its end,
    /// so that a check the caller makes on it as it passes is made.
    ///
    /// Only a backend that replaces under a rule of its own overrides this; [`Proxy`](crate::Proxy)
    /// does when its format says `active-marks`, and creates, as before, under every other format;
    /// the S3 backend sends a PUT with no condition; the directory backend moves a new file over
    /// the object's. The provided implementation is
    /// [`Backend::put_stream`], create-only, and ignores `claim`; a backend that keeps a copy of
    /// what it reads (a cache) must forward the call and forget the key.
    ///
    /// The answer is what the write says of the object, as for [`Backend::put_stream_answered`]
    /// (the tag a HEAD gives for it, `None` where the backend cannot say without another call),
    /// for a caller that keeps a copy of what it writes.
    ///
    /// # Errors
    /// As [`Backend::put_stream`], except that [`Error::AlreadyExists`] is given only by a backend
    /// that does not replace.
    async fn put_stream_replacing(
        &self,
        key: &str,
        len: Option<u64>,
        body: PartBody<'_>,
        _claim: &PutClaim,
    ) -> Result<Option<PutAnswer>, Error> {
        self.put_stream(key, len, body).await.map(|()| None)
    }

    /// [`Backend::put_stream_answered`] (for [`PutKind::Creates`], and with `hot_only` for
    /// [`PutKind::CreatesHotOnly`]) or [`Backend::put_stream_replacing`] (for
    /// [`PutKind::Replaces`]) of a body whose request named `digests` of it (see [`BodyDigests`]).
    /// A backend whose store checks a body against its digests sends them with the write, so that
    /// the store refuses a body that is not them, one cut short included: the S3 backend does, and
    /// the local cache passes them to its upstream. The provided implementation ignores them, so a
    /// wrapper of another backend that does not override it does not pass them on.
    ///
    /// # Errors
    /// As the call it stands for, and the store's refusal of a body that is not `digests`.
    async fn put_stream_digested(
        &self,
        key: &str,
        len: Option<u64>,
        body: PartBody<'_>,
        kind: PutKind<'_>,
        digests: BodyDigests,
    ) -> Result<Option<PutAnswer>, Error> {
        let _ = digests;
        match kind {
            PutKind::Creates => self.put_stream_answered(key, len, body, false).await,
            PutKind::CreatesHotOnly => self.put_stream_answered(key, len, body, true).await,
            PutKind::Replaces(claim) => self.put_stream_replacing(key, len, body, claim).await,
        }
    }

    /// What the backend did about the objects its store kept of its puts that got no answer (see
    /// [`ShortObjects`]). The provided implementation is none: a backend whose store keeps
    /// nothing of a put that failed has nothing to do.
    fn short_objects(&self) -> ShortObjects {
        ShortObjects::default()
    }

    /// [`Backend::put_tagged`] for a body that arrives as chunks (`len` is the number of bytes it
    /// is to give, or `None` if the caller does not know): create-only, and gives the content
    /// tag of the object this write made, with no read after it.
    ///
    /// As for [`Backend::put_stream`], the object becomes visible only after `body` has ended
    /// without an error, and a body that ends with an error, or a call that is dropped half way,
    /// leaves nothing. The directory and S3 backends do not hold the body whole (S3 streams a
    /// body of at most `server.s3_single_put_max` as one PUT, and sends a longer one as a multipart upload).
    ///
    /// The provided implementation collects the chunks and calls [`Backend::put_tagged`]; it
    /// serves a backend that holds its objects in memory anyway, and the wrappers of other
    /// backends override the call to pass the stream on.
    ///
    /// # Errors
    /// As [`Backend::put_tagged`], and the error of `body`, if it ends with one.
    async fn put_stream_tagged(
        &self,
        key: &str,
        _len: Option<u64>,
        mut body: PartBody<'_>,
    ) -> Result<String, Error> {
        let mut whole = BytesMut::new();
        while let Some(chunk) = body.next().await {
            whole.extend_from_slice(&chunk?);
        }
        self.put_tagged(key, whole.freeze()).await
    }

    /// Writes an object of `len` bytes that hash to `sha256`, only if the key does not exist
    /// (`If-None-Match: *`); and if it exists, answers [`crate::PutOutcome::Existed`] when the
    /// object there is `len` bytes that hash to `sha256` (the same put sent again after its answer
    /// was lost), and [`Error::AlreadyExists`] when it is not; one that made it gives its answer.
    ///
    /// The body is checked as it passes: one that is not `len` bytes hashing to `sha256` ends
    /// with [`Error::BadDigest`] in place of its last chunk, so the backend stores nothing (as for
    /// [`Backend::put_stream`]). The S3 backend also sends the digest for the store to check,
    /// records it in the object's metadata and, for a key that exists, compares the digest a HEAD
    /// reads back. The provided implementation is [`Backend::put_stream_answered`] of the checked
    /// body and, for a key that exists, a read of the whole object to hash it.
    ///
    /// # Errors
    /// [`Error::AlreadyExists`] if the key holds other bytes. [`Error::BadDigest`] if the body is
    /// not `len` bytes that hash to `sha256`, or the store refused it for its checksum.
    /// [`Error::TooLarge`] if the store refused it for its size. [`Error::Conflict`] if the object
    /// was deleted between the refusal and the read that compares it. As
    /// [`Backend::put_stream`] otherwise.
    async fn put_stream_sha256(
        &self,
        key: &str,
        len: u64,
        body: PartBody<'_>,
        sha256: TreeDigest,
    ) -> Result<Sha256Put, Error> {
        crate::put_sha256::put(self, key, len, body, sha256).await
    }

    /// Replaces the object, only if its content tag is `etag` (`If-Match`), and gives the
    /// content tag of the new object.
    ///
    /// # Errors
    /// [`Error::NotFound`] if no object has the key. [`Error::PreconditionFailed`] if the
    /// object has another content tag; the stored object is left as it was.
    async fn put_if_match(&self, key: &str, body: Bytes, etag: &str) -> Result<String, Error>;

    /// As [`Backend::put_if_match`], for a body that arrives as chunks (`len` is the number of
    /// bytes it is to give, or `None` if the caller does not know), and gives the content tag of
    /// the new object.
    ///
    /// The object under `key` is replaced only after `body` has ended without an error and only if
    /// it has the content tag `etag` then: a body that ends with an error, or a tag that does not
    /// match, leaves the object as it was and leaves nothing behind. The directory backend writes
    /// the chunks to a temporary file and replaces the object under the lock and the tag check of
    /// [`Backend::put_if_match`]; the S3 backend sends one PUT with `If-Match` for a body of at
    /// most `server.s3_single_put_max` and a multipart upload whose completion carries `If-Match` for a longer one,
    /// aborted on any failure. A store that must know the length of a request before it is sent
    /// (S3 does) holds the body first when given `None`. The in-memory backend collects the body.
    ///
    /// The provided implementation is [`Error::Unsupported`]: a backend that wraps another must
    /// forward the call, and one that keeps a copy of what it reads (a cache) must forget the key.
    ///
    /// # Errors
    /// As [`Backend::put_if_match`], and the error of `body`, if it ends with one.
    /// [`Error::Unsupported`] unless the backend overrides this call.
    async fn put_stream_if_match(
        &self,
        _key: &str,
        _len: Option<u64>,
        _body: PartBody<'_>,
        _etag: &str,
    ) -> Result<String, Error> {
        Err(Error::Unsupported(
            "put_stream_if_match: this backend does not do it".to_owned(),
        ))
    }

    /// [`Backend::put_stream_tagged`] (create-only) without `if_match`, and
    /// [`Backend::put_stream_if_match`] on the content tag `if_match` with it, whose object is
    /// written with the write token `token` as [`Backend::put_stream_digested`] writes the token
    /// of its digests, so that a HEAD gives it back in [`Meta::write_token`]. Gives the content tag
    /// of the new object. The leader copies an object between the tiers with it, keeping its
    /// token, and the proxy's `If-Match` put names its object by it.
    ///
    /// The provided implementation is the call it stands for, without the token: a backend that
    /// keeps no tokens ([`Backend::keeps_write_tokens`]) has nothing to write it to. A backend that
    /// keeps them, and a wrapper of another backend, override it.
    ///
    /// # Errors
    /// As the call it stands for.
    async fn put_stream_with_token(
        &self,
        key: &str,
        len: Option<u64>,
        body: PartBody<'_>,
        if_match: Option<&str>,
        token: [u8; 16],
    ) -> Result<String, Error> {
        let _ = token;
        match if_match {
            None => self.put_stream_tagged(key, len, body).await,
            Some(etag) => self.put_stream_if_match(key, len, body, etag).await,
        }
    }

    /// Reads the object, or the bytes of `range` of it (see [`ByteRange`]).
    ///
    /// # Errors
    /// [`Error::NotFound`] if no object has the key.
    async fn get(&self, key: &str, range: Option<ByteRange>) -> Result<Bytes, Error>;

    /// As [`Backend::get`], with the content tag of the object ([`Meta::tag`]), both from one read
    /// of one object: the tag is that of the object the bytes were read from, never that of an
    /// object that was in the key before or after (a key that holds A, then B, then A again gives
    /// the tag of the A or of the B whose bytes it gives, not of the other). A backend that cannot
    /// give that (one that reads the bytes and asks for the tag in another call, where the key may
    /// be replaced, and replaced back, in between) must not make the call up from a HEAD and a
    /// read. The tag is the one [`Backend::head`] gives for that object, so a caller may use it as
    /// `etag` of the conditional calls.
    ///
    /// The provided implementation is [`Error::Unsupported`], so that a backend or a wrapper that
    /// forgets to forward the call fails loudly: a wrapper over another backend forwards it, and
    /// one that keeps a copy of what it reads (a cache) must not answer from the copy. The
    /// in-memory and the directory backend read both from one object (the directory backend
    /// from the one open file) and the S3 backend from the one answer of its GET, whole or ranged.
    ///
    /// # Errors
    /// As [`Backend::get`]. [`Error::Unsupported`] unless the backend overrides this call.
    async fn get_tagged(
        &self,
        _key: &str,
        _range: Option<ByteRange>,
    ) -> Result<(Bytes, String), Error> {
        Err(Error::Unsupported(
            "get_tagged: this backend does not do it".to_owned(),
        ))
    }

    /// As [`Backend::get`], for a read that is given as the chunks of the bytes: the bytes of
    /// `range` of the object, in order, ending with an error if they could not all be read. The
    /// body is complete only if it ends without an error; a caller that has the length it asked
    /// for (from a HEAD) must also count the bytes.
    ///
    /// The provided implementation reads the bytes whole with [`Backend::get`] and gives them as
    /// one chunk, which serves a backend that holds its objects in memory anyway. A backend whose
    /// objects may be larger than memory overrides it and gives the bytes as they are read, so
    /// that a reader holds one chunk and not the object: the directory backend reads its file in
    /// chunks of bounded size, and the S3 backend gives the body of its GET as it arrives.
    ///
    /// # Errors
    /// As [`Backend::get`].
    async fn get_stream(&self, key: &str, range: Option<ByteRange>) -> Result<ReadBody, Error> {
        let whole = self.get(key, range).await?;
        Ok(futures::stream::once(std::future::ready(Ok(whole))).boxed())
    }

    /// Whether `a` and `b`, two HEADs of one key, describe one version of the object. A reader
    /// that holds to a version while it reads (a cache filling from this backend) asks it of the
    /// backend the HEADs came from, since only the backend knows what its tags stand for.
    ///
    /// The provided implementation is [`Meta::same_content`]: the same size and tag. A backend
    /// whose tag of an object moves though the object does not (the proxy of two tiers, whose tag
    /// is the tag of the tier that answers) overrides it; a wrapper over another backend forwards
    /// the call.
    fn same_version(&self, a: &Meta, b: &Meta) -> bool {
        a.same_content(b)
    }

    /// Whether a tag of 32 hex digits is the MD5 of the bytes, as S3 makes it of an object put in
    /// one piece (`true`, the default); `false` where it is not (an S3 Express One Zone directory
    /// bucket's tags are random), and a cache's copy of a read is then kept without that check.
    fn tags_are_md5(&self) -> bool {
        true
    }

    /// Opens a read in one call: the object's [`Meta`] and the bytes of `span` of it (all of it
    /// without one) as a body that is read chunk by chunk, so that a reader that needs both (the
    /// S3 front answers with the headers of the object before the first byte) makes one request
    /// and not a HEAD and a GET, and holds one chunk and not the object.
    ///
    /// The [`Opened::meta`] and the body are those of one object: the in-memory backend reads
    /// both from one object, the directory backend from the one open file and the S3 backend from
    /// the one answer of its GET (whole, or ranged by the span). A span that starts at or past
    /// the end of the object gives [`Window::Unsatisfiable`] and an empty body, with the meta of
    /// the object.
    ///
    /// The provided implementation is a HEAD, then [`Backend::get_stream`] of the range the size
    /// resolves the span to: two calls, which may find two objects if the key is replaced between
    /// them. It serves the fakes of tests and the wrappers that pass a read on to the call of the
    /// backend they wrap.
    ///
    /// # Errors
    /// [`Error::NotFound`] if no object has the key. Errors of the body come as its last chunk.
    async fn open_read(&self, key: &str, span: Option<Span>) -> Result<Opened, Error> {
        open_by_head(self, key, span).await
    }

    /// The object's size, content tag and time of last write.
    ///
    /// # Errors
    /// [`Error::NotFound`] if no object has the key.
    async fn head(&self, key: &str) -> Result<Meta, Error>;

    /// A copy that the store makes of its own object, with no byte of it passing through the
    /// caller (S3's CopyObject and UploadPartCopy): the object [`StoreCopy::source`] into the object
    /// [`StoreCopy::key`], replacing one the key has, or into a part of an open upload of it, if
    /// the source's conditions hold of the object the store copies. The answer is the content tag
    /// of the object or the part made, as [`Meta::tag`] has it, and its time when the store says.
    ///
    /// `None`: the backend makes no such copy (the provided implementation), or not this one (S3:
    /// more bytes than one request copies). The caller then copies with a read and a put. A
    /// backend that keeps a copy of what it reads (a cache) forwards the call and forgets the key.
    ///
    /// # Errors
    /// [`Error::NotFound`] naming the source if it does not exist, or the upload id for an upload
    /// the backend does not hold; [`Error::PreconditionFailed`] if a condition fails, and nothing
    /// is written.
    async fn copy_in_store(&self, _copy: &StoreCopy<'_>) -> Result<Option<PutAnswer>, Error> {
        Ok(None)
    }

    /// Deletes the object. Deleting a key that does not exist succeeds, so a retried delete
    /// is safe.
    async fn delete(&self, key: &str) -> Result<(), Error>;

    /// Writes the zero-byte stub `stub` at `key` (`docs/design/hot-tier-at-store-speed.md`,
    /// section 5): in place of the object whose content tag is `if_match` (`If-Match`), or, with
    /// none, only where the key has no object (`If-None-Match: *`). A HEAD of the key then gives
    /// the stub in [`Meta::stub`]. Gives the content tag of the stub. Sent once: a failure that
    /// leaves the outcome unknown is read back with a HEAD.
    ///
    /// The provided implementation is [`Error::Unsupported`]: only a backend that keeps the
    /// stub's metadata with the object (S3, as `x-amz-meta-tierstore-stub`, and the in-memory
    /// backend) writes one.
    ///
    /// # Errors
    /// With `if_match`: [`Error::NotFound`] if no object has the key and
    /// [`Error::PreconditionFailed`] if the object has another content tag. Without:
    /// [`Error::AlreadyExists`] if the key has an object. The object is left as it was then.
    /// [`Error::Unsupported`] unless the backend overrides this call.
    async fn put_stub(
        &self,
        _key: &str,
        _stub: &Stub,
        _if_match: Option<&str>,
    ) -> Result<String, Error> {
        Err(Error::Unsupported(
            "put_stub: this backend does not do it".to_owned(),
        ))
    }

    /// Writes the object from `body` under `condition`, with the generation `generation` kept as
    /// its metadata, so that a HEAD of the key gives it back in [`Meta::generation`]. Gives the
    /// content tag of the new object. A body of unknown length is held first where the backend
    /// needs the length ([`Backend::needs_length`]). Sent once: a failure that leaves the outcome
    /// unknown is read back with a HEAD.
    ///
    /// The provided implementation is [`Error::Unsupported`]: a backend that keeps no metadata, or
    /// a wrapper that does not forward the call, must refuse rather than write without the
    /// generation.
    ///
    /// # Errors
    /// [`PutCondition::Absent`] and the key holds an object: [`Error::AlreadyExists`].
    /// [`PutCondition::Tag`]: [`Error::NotFound`] if no object has the key,
    /// [`Error::PreconditionFailed`] if it has another content tag. [`Error::Conflict`] for a
    /// store's 409. The object is left as it was then. [`Error::Unsupported`] unless the backend
    /// overrides this call.
    async fn put_stream_generation(
        &self,
        _key: &str,
        _len: Option<u64>,
        _body: PartBody<'_>,
        _condition: PutCondition<'_>,
        _generation: u64,
    ) -> Result<String, Error> {
        Err(Error::Unsupported(
            "put_stream_generation: this backend does not do it".to_owned(),
        ))
    }

    /// Deletes the object, only if its content tag is `etag` (the tag [`Backend::head`] gives,
    /// without quotes), on a best-effort basis.
    ///
    /// The tag names the content, not a write: an object deleted and put again with the same
    /// bytes has the same tag, and the call takes it. A caller that must not take an object it
    /// did not read has to know the object was not replaced by equal bytes.
    ///
    /// The in-memory and the directory backend check the tag and remove the object as one step
    /// of the backend (the directory backend among the calls of one backend only, as
    /// [`Backend::put_if_match`]). The S3 backend sends `If-Match` when its tier's
    /// `conditional_delete` setting is on, and otherwise reads the tag first and deletes after,
    /// which leaves a window for a replacement between the two. It is not repeated after a
    /// failure that leaves the outcome unknown; the repeat reads [`Error::NotFound`] if it had
    /// taken effect.
    ///
    /// The provided implementation is [`Error::Unsupported`]: a backend that keeps a copy of
    /// what it reads (the caches) must forget the key as well, so it overrides this call or
    /// refuses it.
    ///
    /// # Errors
    /// [`Error::NotFound`] if no object has the key (the S3 backend may give
    /// [`Error::PreconditionFailed`] instead, on a store that judges the tag first, so a caller
    /// takes both for "not the object it read"). [`Error::PreconditionFailed`] if the object
    /// has another content tag; it is left as it was. [`Error::Unsupported`] unless the backend
    /// overrides this call.
    async fn delete_if_match(&self, _key: &str, _etag: &str) -> Result<(), Error> {
        Err(Error::Unsupported(
            "delete_if_match: this backend does not do it".to_owned(),
        ))
    }

    /// Every object whose key starts with `prefix`, in ascending key order, except over a store
    /// that lists in an order of its own (a directory bucket, `backend_list.rs`). The listing need
    /// not be consistent with recent writes.
    async fn list(&self, prefix: &str) -> Result<Vec<Listed>, Error>;

    /// A page of the objects [`Backend::list`] gives: at most `max_keys` of those whose key
    /// sorts after `start_after` (all of them for `None`), in ascending key order.
    ///
    /// The last key of a page is the continuation token of the next one, and a page of fewer
    /// than `max_keys` objects is the last. The provided implementation cuts the whole
    /// listing; a backend over a network lists a page at a time instead, and one whose store
    /// caps a page (S3 gives at most 1000 keys) reads further pages until it has `max_keys`
    /// objects or the listing ends, because a caller takes a short page for the last. A store
    /// that refuses `start-after` (a directory bucket) answers only the first page; a caller that
    /// may list one reads its pages with [`Backend::list_from`].
    async fn list_page(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_keys: usize,
    ) -> Result<Vec<Listed>, Error> {
        list::cut_page(self, prefix, start_after, max_keys).await
    }

    /// A page of at most `max_keys` (at least 1) of the objects [`Backend::list`] gives, in the
    /// store's order, from where `from`, the cursor of the page before, says (the start for
    /// `None`), with the cursor of the next: every object held all through the listing is on one
    /// page, once. Only a page whose cursor is `None` is the last; a short page need not be. The
    /// provided one is [`Backend::list_page`] after the last key of the page before (as is a
    /// wrapper's that does not forward it); S3 resumes by the store's token (`backend_list.rs`).
    ///
    /// # Errors
    /// The backend's error for a failed listing, and [`Error::Other`] for a cursor of another
    /// store.
    async fn list_from(
        &self,
        prefix: &str,
        from: Option<&ListCursor>,
        max_keys: usize,
    ) -> Result<ListedPage, Error> {
        list::page_by_key(self, prefix, from, max_keys).await
    }

    /// Starts a multipart upload of an object `key`, and gives the id of the upload.
    ///
    /// The four calls of a multipart upload (this one, [`Backend::upload_part`],
    /// [`Backend::complete_upload`] and [`Backend::abort_upload`]) are provided: a backend
    /// that does not override them answers each with [`Error::Unsupported`] (so does
    /// [`Backend::upload_part_with_len`], which only adds the length of the part). A backend
    /// that does keeps the parts of an upload apart from the objects (they are not listed and not
    /// read), and the id names an upload of one key only. A backend may refuse a key it cannot
    /// store at once (the directory backend does, for a key that is empty or too long to be a
    /// file name); a key it would take is not looked at again until the upload is completed.
    ///
    /// # Errors
    /// [`Error::Unsupported`] unless the backend does multipart uploads. [`Error::Reserved`]
    /// for a key the backend keeps for itself. [`Error::Other`] for a key it cannot store.
    async fn create_upload(&self, _key: &str) -> Result<String, Error> {
        Err(not_supported("create_upload"))
    }

    /// Stores the part `number` of the upload `id` of `key` from `body`, in place of the part
    /// of that number if there is one, and gives the part's content tag, which a completion
    /// names.
    ///
    /// The body is read a chunk at a time and written as it arrives; an implementation does not
    /// hold the whole part in memory (the in-memory backend of the tests does). A body that
    /// ends with an error stores nothing, and the call gives that error.
    ///
    /// The time of the call is set by the client that sends the part, so a bound on it counts
    /// the time with no chunk taken, not the time of the whole call, which would cut a client
    /// that is slow and steady. The server already bounds the wait for each chunk of a body.
    ///
    /// # Errors
    /// [`Error::NotFound`] if no upload `id` of `key` is open. [`Error::Unsupported`] unless
    /// the backend does multipart uploads. The error of `body`, if it ends with one.
    async fn upload_part(
        &self,
        _key: &str,
        _id: &str,
        _number: u32,
        _body: PartBody<'_>,
    ) -> Result<String, Error> {
        Err(not_supported("upload_part"))
    }

    /// As [`Backend::upload_part`], for a part whose length may be known before it is read:
    /// `len` is the number of bytes `body` is to give, or `None` if the caller does not know.
    ///
    /// A store that needs the length of a request body before it is sent (S3 does) is written
    /// to by a backend that overrides this call, and sends the part as it arrives; it answers
    /// [`Backend::upload_part`] as this call with `None`, for which it must hold the part,
    /// since a stream does not say how long it is. A backend that uses `len` stores nothing
    /// of a body that gives more or fewer bytes, and the call is an error. The provided method
    /// ignores `len`, as the in-memory and the directory backend have no use for it.
    ///
    /// # Errors
    /// As [`Backend::upload_part`].
    async fn upload_part_with_len(
        &self,
        key: &str,
        id: &str,
        number: u32,
        _len: Option<u64>,
        body: PartBody<'_>,
    ) -> Result<String, Error> {
        self.upload_part(key, id, number, body).await
    }

    /// Completes the upload `id` of `key`: creates the object `key` from the parts named, in
    /// the order given, which is ascending by part number, each with the content tag
    /// [`Backend::upload_part`] gave it. Gives the content tag of the new object, which
    /// [`Backend::head`] gives it too. The in-memory and the directory backend give the tag a
    /// [`Backend::put`] of the same bytes gives; a store that tags an object made of parts by
    /// its parts (S3 does: a hash of the tags of the parts and their number) gives that tag,
    /// which is not the tag of a put of the same bytes, so the tags of two tiers tell that two
    /// objects are the same only if both were made the same way. The parts and the upload are
    /// gone once the object is created.
    ///
    /// Like [`Backend::put`] the completion only creates: where the key exists the upload is
    /// left open.
    ///
    /// # Errors
    /// [`Error::NotFound`] if no upload `id` of `key` is open. [`Error::InvalidPart`] if a part
    /// named was not uploaded or has another content tag. [`Error::AlreadyExists`] if the key
    /// exists. [`Error::Unsupported`] unless the backend does multipart uploads.
    async fn complete_upload(
        &self,
        _key: &str,
        _id: &str,
        _parts: &[(u32, String)],
    ) -> Result<String, Error> {
        Err(not_supported("complete_upload"))
    }

    /// As [`Backend::complete_upload`], for an object that is to replace the one in the key: the
    /// completion makes the object `key` from the parts named only if the object that is there
    /// has the content tag `etag` (`If-Match`), and gives the content tag of the new object, which
    /// [`Backend::head`] gives it too. Where the tag does not match, or there is no object, the
    /// upload is left open and the object as it was.
    ///
    /// The provided implementation is [`Error::Unsupported`], as for [`Backend::put_stream_if_match`]:
    /// a backend that wraps another forwards the call, and one that keeps a copy of what it
    /// reads (a cache) forgets the key.
    ///
    /// # Errors
    /// As [`Backend::complete_upload`], except that [`Error::AlreadyExists`] is never given.
    /// [`Error::NotFound`] naming the key if no object has it (naming the id if no upload `id`
    /// of `key` is open). [`Error::PreconditionFailed`] if the object has another content tag.
    /// [`Error::Unsupported`] unless the backend overrides this call.
    async fn complete_upload_if_match(
        &self,
        _key: &str,
        _id: &str,
        _parts: &[(u32, String)],
        _etag: &str,
    ) -> Result<String, Error> {
        Err(Error::Unsupported(
            "complete_upload_if_match: this backend does not do it".to_owned(),
        ))
    }

    /// [`Backend::complete_upload`] for S3's `CompleteMultipartUpload`, which makes the object
    /// whatever the key held: a key that exists is replaced and the last writer wins. Only a
    /// backend that replaces under a rule of its own overrides this; [`Proxy`](crate::Proxy) does
    /// when its format says `active-marks`, and the directory backend moves the joined file over
    /// the object's. The provided implementation is
    /// [`Backend::complete_upload`], create-only; a backend that keeps a copy of what it reads (a
    /// cache) must forward the call and forget the key.
    ///
    /// # Errors
    /// As [`Backend::complete_upload`], except that [`Error::AlreadyExists`] is given only by a
    /// backend that does not replace.
    async fn complete_upload_replacing(
        &self,
        key: &str,
        id: &str,
        parts: &[(u32, String)],
    ) -> Result<String, Error> {
        self.complete_upload(key, id, parts).await
    }

    /// Drops the upload `id` of `key` and the parts it holds.
    ///
    /// # Errors
    /// [`Error::NotFound`] if no upload `id` of `key` is open. [`Error::Unsupported`] unless
    /// the backend does multipart uploads.
    async fn abort_upload(&self, _key: &str, _id: &str) -> Result<(), Error> {
        Err(not_supported("abort_upload"))
    }

    /// A page of the uploads that are open (started, and neither completed nor aborted) for a
    /// key that starts with `prefix`: at most `max_uploads` of them, in ascending order of
    /// key, and within a key in the order the backend keeps (by id for the in-memory and the
    /// directory backend, by the time of the start for a store over S3).
    ///
    /// `after` is the last upload of the page before: the page starts after that upload,
    /// or, where `after` names a key and no id, after every upload of that key. A page of
    /// fewer than `max_uploads` uploads is the last. The order within a key is the backend's,
    /// so the marker of a page is read by the backend that gave it. An upload that is started
    /// or ended while the listing is read may or may not be in it. Like the other multipart
    /// calls, this one is [`Error::Unsupported`] unless the backend overrides it.
    ///
    /// # Errors
    /// [`Error::Unsupported`] unless the backend does multipart uploads.
    async fn list_uploads(
        &self,
        _prefix: &str,
        _after: Option<UploadsAfter<'_>>,
        _max_uploads: usize,
    ) -> Result<Vec<OpenUpload>, Error> {
        Err(not_supported("list_uploads"))
    }

    /// A page of the parts stored in the open upload `id` of `key`: those numbered above
    /// `after` (all of them when it is `None`), in ascending order of number, at most
    /// `max_parts`. A part sent again with a number replaces the one before, so each number is
    /// there once, with the tag, the size and the time of the part that stays.
    ///
    /// A page of fewer than `max_parts` parts is the last. A part stored or an upload ended
    /// while the listing is read may or may not be in it. Like the other multipart calls, this
    /// one is [`Error::Unsupported`] unless the backend overrides it.
    ///
    /// # Errors
    /// [`Error::NotFound`] if no upload `id` of `key` is open. [`Error::Unsupported`] unless the
    /// backend does multipart uploads.
    async fn list_parts(
        &self,
        _key: &str,
        _id: &str,
        _after: Option<u32>,
        _max_parts: usize,
    ) -> Result<Vec<UploadedPart>, Error> {
        Err(not_supported("list_parts"))
    }
}
