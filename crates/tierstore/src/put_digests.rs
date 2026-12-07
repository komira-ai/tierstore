//! What a streamed put knows of its body before the body comes: the digests its request named
//! ([`BodyDigests`]), handed with the kind of the put ([`PutKind`]) to
//! [`Backend::put_stream_digested`](crate::Backend::put_stream_digested), which sends them for its
//! store to check; and what a backend did about the objects its store kept of puts that got no
//! answer ([`ShortObjects`], [`Backend::short_objects`](crate::Backend::short_objects)).

use crate::PutClaim;

/// The digests of a body that its request named before the body (`Content-MD5`, and the SHA-256
/// of `x-amz-content-sha256` or `x-amz-checksum-sha256`), which the front holds the body to as it
/// passes. A store that checks a body against them refuses a body that is not them, one cut short
/// included, and keeps nothing of it. None for a body whose request named none, or named one only
/// after the body (the trailer of an `aws-chunked` body).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BodyDigests {
    /// The MD5 of the body.
    pub md5: Option<[u8; 16]>,
    /// The SHA-256 of the body.
    pub sha256: Option<[u8; 32]>,
    /// Not a digest, but known before the body as they are: the write token the caller names the
    /// object by, which a backend that keeps write tokens ([`Backend::keeps_write_tokens`]) writes
    /// with the object (on S3, the metadata `x-amz-meta-write-token`, as 32 lower-case hex
    /// digits) and gives back in [`Meta::write_token`]. None: the caller names none.
    ///
    /// [`Backend::keeps_write_tokens`]: crate::Backend::keeps_write_tokens
    /// [`Meta::write_token`]: crate::Meta::write_token
    pub write_token: Option<[u8; 16]>,
}

/// How a streamed put of [`Backend::put_stream_digested`](crate::Backend::put_stream_digested)
/// writes: as [`Backend::put_stream`](crate::Backend::put_stream),
/// [`Backend::put_stream_hot_only`](crate::Backend::put_stream_hot_only) or
/// [`Backend::put_stream_replacing`](crate::Backend::put_stream_replacing).
#[derive(Clone, Copy, Debug)]
pub enum PutKind<'a> {
    /// Create-only.
    Creates,
    /// Create-only, in the first tier of a backend with two.
    CreatesHotOnly,
    /// S3's plain `PUT`, with what the request says of its body.
    Replaces(&'a PutClaim),
}

/// What a backend over an S3 store did after its writes that failed, since it was made: about the
/// objects the store kept of its single PUTs that got no answer, one look at the key after each
/// such PUT (`objstore-s3`'s `s3/cut_put.rs`); and about the multipart uploads whose abort failed
/// (`s3/cleanup.rs`). Both run in tasks of their own, after the write has given its error. It also
/// carries the caps of the answers the client reads whole and the answers refused for their size
/// (`s3/answer.rs`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ShortObjects {
    /// Objects of the wrong length the PUT had made, deleted.
    pub removed: u64,
    /// Objects of the wrong length the PUT had not made (one there before it began, or another
    /// writer's), left as they are.
    pub left: u64,
    /// Looks that could not be made or finished (in their deadline), so an object of the wrong
    /// length may have stayed.
    pub failed: u64,
    /// Looks not made: as many were running as may run at once.
    pub skipped: u64,
    /// The multipart uploads whose abort failed, kept to be aborted again when the store answers:
    /// the size of that list now, a gauge.
    pub failed_aborts: u64,
    /// Failed aborts dropped from that list (it was full, or the abort was tried every time it
    /// may be), left to the bucket's lifecycle rule.
    pub aborts_dropped: u64,
    /// The answers of the store refused for their size, by kind in the order of
    /// [`ANSWER_KINDS`] (`objstore-s3`'s `s3/answer.rs`), counters.
    pub answers_refused: [u64; ANSWER_KINDS.len()],
    /// The cap of each kind of answer, in bytes, in the same order: all 0 for an upstream that is
    /// not an S3 store, which has no such caps.
    pub answer_limits: [u64; ANSWER_KINDS.len()],
}

/// The kinds of answer the S3 client reads whole, which each have a cap: the labels of
/// `tierstore_upstream_answers_refused_total` and `tierstore_upstream_answer_limit_bytes`, in the
/// order of `objstore_s3::s3::AnswerKind::ALL`.
pub const ANSWER_KINDS: [&str; 7] = [
    "list", "parts", "uploads", "create", "complete", "copy", "object",
];

/// The bytes of a write token as [`Meta::write_token`](crate::Meta::write_token) writes it (32
/// hex digits), which a put names in [`BodyDigests::write_token`]; none for no token or one of
/// another form.
pub(crate) fn token_bytes(hex: Option<&str>) -> Option<[u8; 16]> {
    let mut token = [0; 16];
    hex::decode_to_slice(hex?, &mut token).ok()?;
    Some(token)
}
