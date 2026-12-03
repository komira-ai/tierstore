//! The pin index: an entry `pins/<kind>/<hex>` says which blob of the store a download pinned by
//! the `<kind>` hash `<hex>` is. Its value is the SHA-256 of that blob, in lower-case hex, and the
//! blob is `<prefix>l/<that SHA-256>` under the folder of the objects named by their hash
//! (`[content_addressed] prefix`, `cas/` by default: `cas/l/<that SHA-256>`). The front takes an
//! entry only once it has hashed the blob itself: whoever signs the write, the hash is the gate.
//!
//! An entry is a key of one of three forms: `pins/<kind>/<hex>`, `ns/shared/pins/<kind>/<hex>` and
//! `ns/private/<principal>/pins/<kind>/<hex>`. `<kind>` is `sha1`, `sha256` or `sha512`, and
//! `<hex>` is a hash of that kind in lower-case hex (40, 64 or 128 characters). A `sha256` pin is
//! its own blob's key and needs no entry; one is taken all the same when its blob hashes to it.
//!
//! A write of such a key is one `PUT` of the 64 characters, create-only whatever its
//! `If-None-Match`. The front refuses, and stores nothing, when:
//! - the key is under `pins/` but not of the form (400 `InvalidArgument`);
//! - the write is a copy, a multipart upload, or a `PUT` with `If-Match` (400 `InvalidRequest`);
//! - the body is not a SHA-256 in lower-case hex (400 `InvalidArgument`);
//! - the blob is not in the store, is longer than `server.pin_verify_max_bytes`, or does not hash
//!   to `<hex>` under `<kind>` (409 `PinNotVerified`).
//!
//! The blob is read once, as a stream, and each chunk is hashed as it arrives; the read holds one
//! of the front's read permits (`server.max_concurrent_reads`). A second write of the value the
//! key holds is answered 200 and changes nothing; a write of another value is 412
//! `PreconditionFailed`.

use bytes::Bytes;
use futures::StreamExt;
use hyper::StatusCode;
use hyper::body::Body;
use hyper::http::request::Parts;
use ring::digest::{Algorithm, Context, SHA1_FOR_LEGACY_USE_ONLY, SHA256, SHA512};

use crate::{BodyDigests, Error, Opened, PutKind};

use super::super::Server;
use super::super::reply::{Answer, S3Error};
use super::super::request::{BoxError, Check, Reader, header};
use super::{Writes, body_len, conditional, landed, refuse_reserved, refuse_unstorable};

/// The code of the refusal of an entry whose blob the front could not hash to the pin.
const NOT_VERIFIED: &str = "PinNotVerified";

/// What a well-formed entry key is, for the messages of a refusal.
const FORM: &str = "a pin index entry is pins/<sha1|sha256|sha512>/<lower-case hex of that hash>, \
    at the top of the bucket, under ns/shared/ or under ns/private/<principal>/";

/// The length of an entry's value: a SHA-256 in hex.
const VALUE_LEN: usize = 64;

/// The hash a pin is of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PinKind {
    Sha1,
    Sha256,
    Sha512,
}

impl PinKind {
    /// The kind a key names by `name`, if it is one.
    fn named(name: &str) -> Option<Self> {
        match name {
            "sha1" => Some(Self::Sha1),
            "sha256" => Some(Self::Sha256),
            "sha512" => Some(Self::Sha512),
            _ => None,
        }
    }

    /// The name of the kind in a key.
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Sha1 => "sha1",
            Self::Sha256 => "sha256",
            Self::Sha512 => "sha512",
        }
    }

    fn algorithm(self) -> &'static Algorithm {
        match self {
            Self::Sha1 => &SHA1_FOR_LEGACY_USE_ONLY,
            Self::Sha256 => &SHA256,
            Self::Sha512 => &SHA512,
        }
    }

    /// The length of a hash of this kind in hex.
    fn hex_len(self) -> usize {
        self.algorithm().output_len() * 2
    }
}

/// A pin index entry's key: the hash of the pin.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Entry {
    pub(super) kind: PinKind,
    pub(super) hex: String,
}

/// What follows `pins/` in `key`, if the key is in the pin index: at the top of the bucket, under
/// `ns/shared/` or under `ns/private/<principal>/` (an empty principal included, which
/// [`Entry::parse`] refuses).
fn pin_path(key: &str) -> Option<(&str, bool)> {
    if let Some(rest) = key.strip_prefix("pins/") {
        return Some((rest, true));
    }
    if let Some(rest) = key.strip_prefix("ns/shared/pins/") {
        return Some((rest, true));
    }
    let (principal, rest) = key.strip_prefix("ns/private/")?.split_once('/')?;
    let rest = rest.strip_prefix("pins/")?;
    Some((rest, !principal.is_empty()))
}

/// Whether `key` is in the pin index, and so is written only as an entry ([`Server::pin_write`]).
pub(super) fn claims(key: &str) -> bool {
    pin_path(key).is_some()
}

impl Entry {
    /// The entry `key` names.
    ///
    /// # Errors
    /// 400 `InvalidArgument` if `key` is in the pin index but is not an entry's key: a kind that is
    /// not one of the three, a hash that is not lower-case hex of the kind's length, more path, or
    /// an empty principal.
    pub(super) fn parse(key: &str) -> Result<Self, S3Error> {
        let malformed = || S3Error::invalid(format!("{key}: {FORM}."));
        let (rest, principal) = pin_path(key).ok_or_else(malformed)?;
        let (kind, hex) = rest.split_once('/').ok_or_else(malformed)?;
        let kind = PinKind::named(kind).ok_or_else(malformed)?;
        if !principal || hex.len() != kind.hex_len() || !is_lower_hex(hex) {
            return Err(malformed());
        }
        Ok(Self {
            kind,
            hex: hex.to_owned(),
        })
    }
}

fn is_lower_hex(text: &str) -> bool {
    text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The SHA-256 an entry's body names.
///
/// # Errors
/// 400 `InvalidArgument` if `body` is not 64 characters of lower-case hex.
fn value(body: &[u8]) -> Result<&str, S3Error> {
    let text = std::str::from_utf8(body).ok();
    text.filter(|text| text.len() == VALUE_LEN && is_lower_hex(text))
        .ok_or_else(bad_value)
}

/// The refusal of a body that is not an entry's value.
fn bad_value() -> S3Error {
    S3Error::invalid(format!(
        "The body of a pin index entry is the SHA-256 of its blob: {VALUE_LEN} characters of lower-case hex."
    ))
}

/// The refusal of an entry whose blob does not verify it.
fn not_verified(message: String) -> S3Error {
    S3Error::new(StatusCode::CONFLICT, NOT_VERIFIED, message)
}

/// A write that is not one `PUT` of the entry's value.
fn not_one_put(why: &str) -> S3Error {
    S3Error::invalid_request(format!(
        "A pin index entry is written by one PUT of its blob's SHA-256 and never replaced: {why}."
    ))
}

impl Server {
    /// A `PUT` or `POST` of `key`, a key of the pin index ([`claims`]): the entry is stored,
    /// create-only, once the blob it names hashes to the pin (module docs). `one_put` is whether
    /// the request is a `PUT` that is not a part of a multipart upload.
    ///
    /// # Errors
    /// The refusals of the module docs, the refusals of the body's own hashes and limits, the
    /// errors of the store's read of the blob and of its write of the entry.
    pub(super) async fn pin_write<B>(
        &self,
        parts: &Parts,
        key: &str,
        one_put: bool,
        reader: Reader<B>,
        check: Check,
        writes: Writes<'_>,
    ) -> Result<Answer, S3Error>
    where
        B: Body + Send,
        B::Data: Send,
        B::Error: Into<BoxError>,
    {
        let entry = Entry::parse(key)?;
        refuse_reserved(key)?;
        refuse_unstorable(key)?;
        if !one_put {
            return Err(not_one_put("this is a multipart upload"));
        }
        if header(&parts.headers, "x-amz-copy-source").is_some() {
            return Err(not_one_put("this is a copy"));
        }
        let refused = || conditional::refused(&parts.headers);
        let writes = conditional::streamed(&parts.headers, writes).ok_or_else(refused)?;
        if let Writes::Swaps(_) = writes {
            return Err(not_one_put("this PUT has If-Match"));
        }
        if body_len(parts, &check).is_some_and(|len| len != VALUE_LEN as u64) {
            // Refused before the body is read: no entry has another length.
            return Err(bad_value());
        }
        let (body, _held) = self.whole_body(reader, check).await?;
        let blob = value(&body)?.to_owned();
        self.verify_pin(&entry, &blob).await?;
        let put = self.put_entry(key, body, matches!(writes, Writes::Presigned(_)));
        self.counted_put(put.await)
    }

    /// Reads `<prefix>l/<blob>` once (`cas/l/<blob>` by default), as a stream, hashing it with the
    /// pin's kind, and holds the hash to the pin.
    ///
    /// # Errors
    /// 409 `PinNotVerified` if the blob is not in the store, is longer than
    /// `server.pin_verify_max_bytes`, or hashes to another value; 503 `SlowDown` when every read
    /// permit is taken; the errors of the read.
    pub(super) async fn verify_pin(&self, entry: &Entry, blob: &str) -> Result<(), S3Error> {
        let _permit = self.read_permit()?;
        let blob_key = self.config.content_addressed.object_key(blob);
        let cap = self.config.pin_verify_max_bytes;
        let Opened { meta, mut body, .. } = match self.backend.open_read(&blob_key, None).await {
            Ok(opened) => opened,
            Err(Error::NotFound(_)) => {
                return Err(not_verified(format!(
                    "The blob {blob_key} that the entry names is not in the store."
                )));
            }
            Err(error) => return Err(S3Error::from(error)),
        };
        // The size is the opened object's own, so the stream below gives at most `cap` bytes.
        if meta.size > cap {
            return Err(not_verified(format!(
                "The blob {blob_key} is longer than server.pin_verify_max_bytes ({cap} bytes), the most the front reads to verify a pin."
            )));
        }
        let mut hash = Context::new(entry.kind.algorithm());
        while let Some(chunk) = body.next().await {
            hash.update(&chunk.map_err(S3Error::from)?);
        }
        let got = hex::encode(hash.finish());
        if got == entry.hex {
            return Ok(());
        }
        let kind = entry.kind.name();
        Err(not_verified(format!(
            "The blob {blob_key} hashes to {kind} {got}, not to the pin {kind} {}.",
            entry.hex
        )))
    }

    /// Stores the entry `key` with `body` create-only (in the hot tier alone for a presigned URL).
    /// A key that holds `body` already is answered as stored, unchanged.
    ///
    /// # Errors
    /// 412 `PreconditionFailed` if the key holds another value, and the errors of the write.
    async fn put_entry(&self, key: &str, body: Bytes, hot_only: bool) -> Result<Answer, S3Error> {
        let kind = if hot_only {
            PutKind::CreatesHotOnly
        } else {
            PutKind::Creates
        };
        let len = body.len() as u64;
        let stream = futures::stream::once(std::future::ready(Ok(body.clone()))).boxed();
        let digests = BodyDigests::default();
        let put = self
            .backend
            .put_stream_digested(key, Some(len), stream, kind, digests)
            .await;
        match put {
            Ok(answered) => Ok(landed::answer_put(self.backend.as_ref(), key, answered).await),
            Err(Error::AlreadyExists(_)) => {
                let held = self.backend.get(key, None).await.map_err(S3Error::from)?;
                if held == body {
                    Ok(landed::answer_put(self.backend.as_ref(), key, None).await)
                } else {
                    Err(S3Error::from(Error::AlreadyExists(key.to_owned())))
                }
            }
            Err(error) => Err(S3Error::from(error)),
        }
    }
}
