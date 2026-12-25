//! What the server reads of a request: its path and query, its body, and the hashes the body is
//! held to.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use bytes::{Buf, Bytes, BytesMut};
use futures::StreamExt;
use futures::stream::unfold;
use http_body_util::{BodyExt, LengthLimitError, Limited};
use hyper::StatusCode;
use hyper::body::Body;
use hyper::header::HeaderMap;
use percent_encoding::percent_decode_str;

use crate::{BodyDigests, Clock, Error, PartBody, PutClaim};

use super::chunked::{Decoder, Framing};
use super::digests::{Algorithm, Digests};
use super::reply::{PAYLOAD_HEADER, S3Error};

/// The error of a request body.
pub(crate) type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// The value of a header, if there is one and it is text.
pub(crate) fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name)?.to_str().ok()
}

/// What a path names.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Target {
    /// The service: no bucket.
    Root,
    /// The bucket the server serves.
    Bucket,
    /// An object of the bucket, by key.
    Object(String),
}

pub(super) fn decode(text: &str) -> Option<String> {
    percent_decode_str(text)
        .decode_utf8()
        .ok()
        .map(Cow::into_owned)
}

/// The bucket and the key a path-style path names (`/bucket/key`), decoded.
///
/// # Errors
/// A path that is not percent-encoded UTF-8, or one that names another bucket than `bucket`.
pub(crate) fn resolve(bucket: &str, path: &str) -> Result<Target, S3Error> {
    let decoded = decode(path).ok_or_else(S3Error::invalid_uri)?;
    let rest = decoded.strip_prefix('/').unwrap_or(&decoded);
    let (name, key) = rest.split_once('/').unwrap_or((rest, ""));
    match (name, key) {
        ("", _) => Ok(Target::Root),
        (name, _) if name != bucket => Err(S3Error::no_such_bucket(name)),
        (_, "") => Ok(Target::Bucket),
        (_, key) => Ok(Target::Object(key.to_owned())),
    }
}

/// The pairs of a query string, decoded.
pub(crate) fn query_pairs(raw: Option<&str>) -> Option<Vec<(String, String)>> {
    raw.unwrap_or_default()
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            Some((decode(name)?, decode(value)?))
        })
        .collect()
}

/// The decoded query of a request.
#[derive(Debug)]
pub(crate) struct Query(Vec<(String, String)>);

impl Query {
    pub(crate) fn parse(raw: Option<&str>) -> Result<Self, S3Error> {
        let pairs = query_pairs(raw).ok_or_else(S3Error::invalid_uri)?;
        Ok(Self(pairs))
    }

    /// The value of the first parameter called `name`.
    pub(crate) fn get(&self, name: &str) -> Option<&str> {
        let found = self.0.iter().find(|(key, _)| key.as_str() == name);
        found.map(|(_, value)| value.as_str())
    }

    pub(crate) fn has(&self, name: &str) -> bool {
        self.get(name).is_some()
    }

    /// Whether any of the parameters is among `names`.
    pub(crate) fn has_any(&self, names: &[&str]) -> bool {
        names.iter().any(|name| self.has(name))
    }

    /// Whether every parameter is among `allowed`.
    pub(crate) fn only(&self, allowed: &[&str]) -> bool {
        self.0
            .iter()
            .all(|(key, _)| allowed.contains(&key.as_str()))
    }
}

/// A request body, read a piece at a time: it has at most a limit of bytes, and it must not be
/// idle: a wait for the next piece that takes longer than the idle timeout ends the read. The
/// time that the whole body takes is not bounded, so a body that is slow and steady is read, but
/// a body may be held to a least average rate ([`Reader::with_floor`]).
pub(crate) struct Reader<B> {
    body: Pin<Box<Limited<B>>>,
    limit: usize,
    idle: Duration,
    floor: Option<Floor>,
    /// The decoder of an `aws-chunked` body: what [`Reader::next`] gives is then the data of the
    /// chunks, not the pieces of the wire.
    decoder: Option<Decoder>,
    /// Decoded pieces that [`Reader::next`] has not given yet.
    ready: VecDeque<Bytes>,
    /// The text of the trailing checksum of an `aws-chunked` body, once the body has ended.
    trailer: Option<String>,
}

/// The least average rate of a body, counted over the time the reader spent waiting for the
/// client to send a piece, once that time has passed the grace. Time the reader spent not
/// waiting for the client (a backend that is slow to take the pieces already read, so that the
/// queue is full and the reader is not asked for more) is not counted: it is not the client's.
/// The time is read from the clock of the server, so that a test moves it by hand.
struct Floor {
    min_bytes_per_sec: u64,
    grace_millis: u64,
    clock: Arc<dyn Clock>,
    /// The milliseconds spent waiting for the client so far.
    waited_millis: u64,
    taken: u64,
}

impl Floor {
    /// Counts a piece of `len` bytes, and says whether the body is now slower than the floor.
    fn too_slow(&mut self, len: usize) -> bool {
        self.taken = self.taken.saturating_add(len as u64);
        if self.waited_millis <= self.grace_millis {
            return false;
        }
        let wanted = u128::from(self.min_bytes_per_sec) * u128::from(self.waited_millis);
        u128::from(self.taken) * 1000 < wanted
    }
}

impl<B> Reader<B>
where
    B: Body,
    B::Error: Into<BoxError>,
{
    /// A reader of `body` that gives at most `limit` bytes and waits at most `idle` for each
    /// piece.
    pub(crate) fn new(body: B, limit: usize, idle: Duration) -> Self {
        Self {
            body: Box::pin(Limited::new(body, limit)),
            limit,
            idle,
            floor: None,
            decoder: None,
            ready: VecDeque::new(),
            trailer: None,
        }
    }

    /// The same reader, giving the data of the `aws-chunked` body `decoder` decodes, if there is
    /// one. The limit, the idle timeout and the floor are those of the wire.
    pub(crate) fn with_decoder(mut self, decoder: Option<Decoder>) -> Self {
        self.decoder = decoder;
        self
    }

    /// The trailing checksum of an `aws-chunked` body, once [`Reader::next`] has given its end.
    pub(crate) fn trailer(&self) -> Option<&str> {
        self.trailer.as_deref()
    }

    /// The same reader, held to an average of at least `min_bytes_per_sec` over the time it
    /// waits for the client, once that time has passed `grace` (zero: no floor), by the time
    /// `clock` tells. A piece that makes the average fall under it ends the read with a
    /// `RequestTimeout`.
    pub(crate) fn with_floor(
        mut self,
        min_bytes_per_sec: u64,
        grace: Duration,
        clock: Arc<dyn Clock>,
    ) -> Self {
        self.floor = (min_bytes_per_sec > 0).then(|| Floor {
            min_bytes_per_sec,
            grace_millis: u64::try_from(grace.as_millis()).unwrap_or(u64::MAX),
            clock,
            waited_millis: 0,
            taken: 0,
        });
        self
    }

    /// The next piece of the body (of its data, for an `aws-chunked` body), or `None` at its end.
    ///
    /// # Errors
    /// `RequestTimeout` for no piece within the idle timeout, or for a body under its floor;
    /// `EntityTooLarge` for a body of
    /// more than the limit; `IncompleteBody` for one that could not be read; the errors of
    /// [`Decoder::feed`] and [`Decoder::finish`] for an `aws-chunked` body.
    pub(crate) async fn next(&mut self) -> Result<Option<Bytes>, S3Error> {
        loop {
            if let Some(piece) = self.ready.pop_front() {
                return Ok(Some(piece));
            }
            let Some(wire) = self.wire().await? else {
                if let Some(decoder) = self.decoder.take() {
                    self.trailer = decoder.finish()?;
                }
                return Ok(None);
            };
            let Some(decoder) = &mut self.decoder else {
                return Ok(Some(wire));
            };
            decoder.feed(wire, &mut self.ready)?;
        }
    }

    /// The next piece of the wire, or `None` at its end.
    async fn wire(&mut self) -> Result<Option<Bytes>, S3Error> {
        loop {
            let began = self.floor.as_ref().map(|floor| floor.clock.now());
            let waiting = tokio::time::timeout(self.idle, self.body.frame());
            let Ok(frame) = waiting.await else {
                return Err(S3Error::request_timeout(self.idle));
            };
            if let (Some(floor), Some(began)) = (&mut self.floor, began) {
                let spent = floor.clock.now().saturating_sub(began);
                floor.waited_millis = floor.waited_millis.saturating_add(spent);
            }
            match frame {
                None => return Ok(None),
                Some(Err(error)) => return Err(self.refusal(&error)),
                Some(Ok(frame)) => {
                    if let Ok(mut data) = frame.into_data() {
                        let piece = data.copy_to_bytes(data.remaining());
                        if let Some(floor) = &mut self.floor
                            && floor.too_slow(piece.len())
                        {
                            return Err(S3Error::too_slow(floor.min_bytes_per_sec));
                        }
                        return Ok(Some(piece));
                    }
                }
            }
        }
    }

    /// The error of a body that failed to be read.
    fn refusal(&self, error: &BoxError) -> S3Error {
        if error.is::<LengthLimitError>() {
            let limit = self.limit;
            let text = format!("The request body is over the limit of {limit} bytes.");
            S3Error::new(StatusCode::PAYLOAD_TOO_LARGE, "EntityTooLarge", text)
        } else {
            let text = "The request body could not be read in full.";
            S3Error::new(StatusCode::BAD_REQUEST, "IncompleteBody", text)
        }
    }

    /// The whole body, if it has at most the limit and comes to the hashes of `check`: what the
    /// tests of the reader read. The server reads a whole body with [`Reader::read_whole`].
    ///
    /// # Errors
    /// As [`Reader::read_whole`].
    #[cfg(test)]
    pub(crate) async fn read_all(self, check: Check) -> Result<Bytes, S3Error> {
        let (whole, _) = self.read_whole(check, || async { Ok(()) }).await?;
        Ok(whole)
    }

    /// The whole body, if it has at most the limit and comes to the hashes of `check`, and what
    /// `at_first` gave when the first byte of it came, before that byte is kept (none for a body
    /// of no bytes): the server takes a permit of the bodies there (`bounds`).
    ///
    /// # Errors
    /// As [`Reader::next`], the error of `at_first`, and the error of [`Check::finish`].
    pub(crate) async fn read_whole<T, F, Fut>(
        mut self,
        mut check: Check,
        at_first: F,
    ) -> Result<(Bytes, Option<T>), S3Error>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<T, S3Error>>,
    {
        let mut whole = BytesMut::new();
        let mut at_first = Some(at_first);
        let mut taken = None;
        while let Some(piece) = self.next().await? {
            if !piece.is_empty()
                && let Some(first) = at_first.take()
            {
                taken = Some(first().await?);
            }
            check.update(&piece);
            whole.extend_from_slice(&piece);
        }
        check.accept_trailer(self.trailer())?;
        check.finish()?;
        Ok((whole.freeze(), taken))
    }
}

/// A hash that a body must come to, as a header of the request claimed.
struct Want {
    header: &'static str,
    algorithm: Algorithm,
    expected: Vec<u8>,
}

/// What the body of a request must hash to: the hash the signature covers (the
/// `x-amz-content-sha256` header), and each hash the request claims in `Content-MD5`,
/// `x-amz-checksum-crc32`, `x-amz-checksum-crc32c`, `x-amz-checksum-sha1`,
/// `x-amz-checksum-sha256` or `x-amz-checksum-crc64nvme`. The body is fed to the check a piece at
/// a time, so a body of any size is checked without being held; each algorithm is hashed once,
/// however many of the claims name it.
pub(crate) struct Check {
    wants: Vec<Want>,
    digests: Digests,
    /// The framing of an `aws-chunked` body, if it is one.
    framing: Option<Framing>,
    /// The place in `wants` of the checksum the trailer of an `aws-chunked` body carries.
    trailer: Option<usize>,
}

impl Check {
    /// The check of a request that claims `claim` as the hash of its body in
    /// `x-amz-content-sha256`, and the hashes of its checksum headers. `data` says whether the
    /// body is the data of an object or of a part: only then are the `x-amz-checksum-*` headers
    /// read, since on any other request (the completion of an upload) they are the checksums of
    /// the object the call makes, not of its body. `Content-MD5` is held to every body.
    ///
    /// # Errors
    /// `NotImplemented` for a signed or chunked payload;
    /// `InvalidDigest` for a checksum header whose value is not the base64 of a hash of the
    /// right length.
    pub(crate) fn new(claim: &str, headers: &HeaderMap, data: bool) -> Result<Self, S3Error> {
        let mut wants = Vec::new();
        let framing = if data {
            Framing::parse(claim, headers)?
        } else {
            None
        };
        match claim {
            "UNSIGNED-PAYLOAD" => {}
            _ if framing.is_some() => {}
            _ if claim.starts_with("STREAMING-") => {
                let text =
                    "an aws-chunked body is accepted only as the data of an object or a part";
                return Err(S3Error::unsupported(text));
            }
            _ => wants.push(Want {
                header: PAYLOAD_HEADER,
                algorithm: Algorithm::Sha256,
                expected: hex::decode(claim).unwrap_or_default(),
            }),
        }
        let trailing = framing.as_ref().and_then(Framing::trailer);
        let trailing = trailing.and_then(Algorithm::from_header);
        let trailer = trailing.map(|_| wants.len());
        if let Some(algorithm) = trailing {
            wants.push(Want {
                header: algorithm.header(),
                algorithm,
                expected: Vec::new(),
            });
        }
        for algorithm in Algorithm::ALL {
            let name = algorithm.header();
            let claimed = headers.get(name);
            let Some(value) = claimed.filter(|_| data || algorithm == Algorithm::Md5) else {
                continue;
            };
            let text = value.to_str().unwrap_or_default();
            let decoded = STANDARD.decode(text.trim()).ok();
            let Some(expected) = decoded.filter(|bytes| bytes.len() == algorithm.length()) else {
                return Err(S3Error::invalid_digest(name));
            };
            wants.push(Want {
                header: name,
                algorithm,
                expected,
            });
        }
        let digests = Digests::new(wants.iter().map(|want| want.algorithm));
        Ok(Self {
            wants,
            digests,
            framing,
            trailer,
        })
    }

    /// What the request says of the content tags its body would have: the hex of the MD5 it claimed
    /// in `Content-MD5` (the tag of an object in an S3 hot tier) and the hex of the SHA-256 it
    /// claimed in `x-amz-checksum-sha256` (the tag in a memory hot tier). A hash the trailer of an
    /// `aws-chunked` body carries is not known before the body, so it is not named. The body is
    /// held to every hash named, as it streams, so that a put answered from the claim alone is
    /// still refused when the body is not what the headers say.
    pub(crate) fn claim(&self) -> PutClaim {
        let tags = self
            .wants
            .iter()
            .filter(|want| want.header == want.algorithm.header())
            .filter(|want| matches!(want.algorithm, Algorithm::Md5 | Algorithm::Sha256))
            .filter(|want| want.expected.len() == want.algorithm.length())
            .map(|want| hex::encode(&want.expected))
            .collect();
        PutClaim { tags }
    }

    /// The digests of the body the request named before it, for the store to check it against
    /// (see [`BodyDigests`]): the MD5 of `Content-MD5`, and the SHA-256 the signature covers
    /// (`x-amz-content-sha256`) or of `x-amz-checksum-sha256`. A hash the trailer of an
    /// `aws-chunked` body carries is not known yet, and is not named.
    pub(crate) fn digests(&self) -> BodyDigests {
        BodyDigests {
            md5: named(&self.wants, Algorithm::Md5),
            sha256: named(&self.wants, Algorithm::Sha256),
            write_token: None,
        }
    }

    /// The framing of the body, if it is an `aws-chunked` one.
    pub(crate) fn framing(&self) -> Option<&Framing> {
        self.framing.as_ref()
    }

    /// The checksum an `aws-chunked` body carried after its data, as its text: it is the one to
    /// hold the body to, and the body is `BadDigest` if its data does not come to it.
    ///
    /// # Errors
    /// `InvalidDigest` for a value that is not the base64 of a hash of the right length.
    pub(crate) fn accept_trailer(&mut self, value: Option<&str>) -> Result<(), S3Error> {
        let (Some(text), Some(at)) = (value, self.trailer) else {
            return Ok(());
        };
        for want in self.wants.iter_mut().skip(at).take(1) {
            let decoded = STANDARD.decode(text.trim()).ok();
            let bytes = decoded.filter(|bytes| bytes.len() == want.algorithm.length());
            want.expected = bytes.ok_or_else(|| S3Error::invalid_digest(want.header))?;
        }
        Ok(())
    }

    /// Feeds the next piece of the body to the hashes.
    pub(crate) fn update(&mut self, data: &[u8]) {
        self.digests.update(data);
    }

    /// Compares the hashes of the whole body with the ones the request claimed.
    ///
    /// # Errors
    /// `BadDigest` for a checksum header whose hash is not the body's, and
    /// `XAmzContentSHA256Mismatch` for the hash the signature covers.
    pub(crate) fn finish(self) -> Result<(), S3Error> {
        let done = self.digests.finish();
        for want in self.wants {
            let computed = done.get(&want.algorithm).map(Vec::as_slice);
            if computed != Some(want.expected.as_slice()) {
                return Err(S3Error::mismatch(want.header));
            }
        }
        Ok(())
    }
}

/// The first hash of `algorithm` that `wants` names in full: a claim of no hash yet (the
/// trailer's, before the body) or of one of another length names none.
fn named<const N: usize>(wants: &[Want], algorithm: Algorithm) -> Option<[u8; N]> {
    wants
        .iter()
        .filter(|want| want.algorithm == algorithm)
        .find_map(|want| <[u8; N]>::try_from(want.expected.as_slice()).ok())
}

/// The answer to send for a streamed body that was refused (its hashes did not match, it was
/// too large, it stalled), which the backend sees only as a body that failed.
#[derive(Clone, Default)]
pub(crate) struct Refused(Arc<Mutex<Option<S3Error>>>);

impl Refused {
    fn slot(&self) -> MutexGuard<'_, Option<S3Error>> {
        // No method panics while holding the lock, so a poisoned slot is still whole.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set(&self, error: S3Error) {
        *self.slot() = Some(error);
    }

    /// The error that refused the body, if one did.
    pub(crate) fn take(&self) -> Option<S3Error> {
        self.slot().take()
    }

    /// [`Refused::take`] for the body of a write of `key` (a put, or a part of it), with a
    /// warning that names the key when the body was refused: the write was aborted, its stream
    /// to the backend ended with an error, so the backend keeps nothing of it.
    pub(crate) fn aborted(&self, key: &str) -> Option<S3Error> {
        let error = self.take()?;
        let (code, why) = (error.code(), error.message());
        tracing::warn!(
            key,
            code,
            "tierstore: a write was aborted, and nothing of it is stored: {why}"
        );
        Some(error)
    }
}

/// The pieces of a request body as the stream the backend stores a part from, held to `check`:
/// a body that is refused ends the stream with an error, after the pieces that were fine, and
/// `refused` has the answer to send. A backend stores nothing of a part whose stream fails, so
/// a part whose hashes do not match is not stored.
pub(crate) fn pieces<'a, B>(reader: Reader<B>, check: Check, refused: Refused) -> PartBody<'a>
where
    B: Body + Send + 'a,
    B::Data: Send,
    B::Error: Into<BoxError>,
{
    let state = (reader, Some(check), refused);
    unfold(state, |(mut reader, check, refused)| async move {
        let mut check = check?;
        let outcome = match reader.next().await {
            Ok(Some(piece)) => {
                check.update(&piece);
                return Some((Ok(piece), (reader, Some(check), refused)));
            }
            Ok(None) => {
                let accepted = check.accept_trailer(reader.trailer());
                accepted.and_then(|()| check.finish())
            }
            Err(error) => Err(error),
        };
        refused.set(outcome.err()?);
        let failure = Error::Other("the request body was refused".to_owned());
        Some((Err(failure), (reader, None, refused)))
    })
    .boxed()
}
