//! How much of a store's answer the client reads. Every body the client reads whole has a cap
//! by the kind of answer, and an answer over its cap is refused as
//! [`ObjectStoreError::AnswerTooLarge`] and counted ([`S3Store::refused_answers`]); the body of
//! an error answer, which only feeds a message, is cut at [`ERROR_BODY_MAX`] and not refused.
//!
//! The caps are constants, with their arithmetic on each. An answer whose `Content-Length` is
//! over its cap is refused before a byte of its body is read; one with no length, or one whose
//! length lies, is refused at the piece that takes it past the cap, with the rest unread, so the
//! client holds at most the cap and one piece of any answer.

use std::sync::atomic::{AtomicU64, Ordering};

use bytes::{Bytes, BytesMut};
use reqwest::Response;

use super::{Conn, S3Store, transport};
use crate::ObjectStoreError;

/// The cap of a ListObjectsV2 answer (`list`, `list_stamped`): 16 MiB. A page is at most 1000
/// keys, and a key is at most 1024 bytes, so with the XML around each (about 200 bytes) a page is
/// at most 1000 x 1.3 KB = 1.3 MB; a page of 1000 keys of typical length is about 1 MB; 16 MiB
/// is twelve times the largest page the protocol allows.
pub const LIST_ANSWER_MAX: u64 = 16 << 20;

/// The cap of a ListParts answer: 16 MiB. A page is at most 1000 parts of about 250 bytes of
/// XML each, 250 KB; 16 MiB is sixty times that.
pub const PARTS_ANSWER_MAX: u64 = 16 << 20;

/// The cap of a ListMultipartUploads answer: 16 MiB. A page is at most 1000 uploads, each with
/// a key of at most 1024 bytes and about 300 bytes of XML around it, 1.3 MB; 16 MiB is twelve
/// times that.
pub const UPLOADS_ANSWER_MAX: u64 = 16 << 20;

/// The cap of the answer to CreateMultipartUpload, CompleteMultipartUpload, CopyObject and
/// UploadPartCopy: 1 MiB. Each is a document of one key, one id and one tag, under 4 KB.
pub const SMALL_ANSWER_MAX: u64 = 1 << 20;

/// The cap of the whole object [`S3Store::get_all`] reads: 256 MiB. Its callers read the small
/// records the store keeps for coordination (a lease, the usage record, an entry's record, the
/// format marker), a few KB each; a tree record is at most a few MB. 256 MiB is far past any of
/// them, and what it stops is an object of any size read into memory whole.
pub const OBJECT_ANSWER_MAX: u64 = 256 << 20;

/// The most bytes of an error answer's body that are read: 64 KiB. An S3 error is a document of
/// a code and a message, under 1 KB; the rest of a longer body is dropped, and the error is
/// made from what was read.
pub const ERROR_BODY_MAX: usize = 64 << 10;

/// The kinds of answer read whole, each with a cap of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnswerKind {
    /// A ListObjectsV2 page ([`LIST_ANSWER_MAX`]).
    List,
    /// A ListParts page ([`PARTS_ANSWER_MAX`]).
    Parts,
    /// A ListMultipartUploads page ([`UPLOADS_ANSWER_MAX`]).
    Uploads,
    /// The answer to CreateMultipartUpload ([`SMALL_ANSWER_MAX`]).
    Create,
    /// The answer to CompleteMultipartUpload ([`SMALL_ANSWER_MAX`]).
    Complete,
    /// The answer to CopyObject or UploadPartCopy ([`SMALL_ANSWER_MAX`]).
    Copy,
    /// The object [`S3Store::get_all`] reads ([`OBJECT_ANSWER_MAX`]).
    Object,
}

impl AnswerKind {
    /// Every kind, in the order of [`RefusedAnswers`].
    pub const ALL: [AnswerKind; 7] = [
        AnswerKind::List,
        AnswerKind::Parts,
        AnswerKind::Uploads,
        AnswerKind::Create,
        AnswerKind::Complete,
        AnswerKind::Copy,
        AnswerKind::Object,
    ];

    /// The kind's name, as a label and in the error's text.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            AnswerKind::List => "list",
            AnswerKind::Parts => "parts",
            AnswerKind::Uploads => "uploads",
            AnswerKind::Create => "create",
            AnswerKind::Complete => "complete",
            AnswerKind::Copy => "copy",
            AnswerKind::Object => "object",
        }
    }

    /// The most bytes of an answer of this kind that are read.
    #[must_use]
    pub const fn limit(self) -> u64 {
        match self {
            AnswerKind::List => LIST_ANSWER_MAX,
            AnswerKind::Parts => PARTS_ANSWER_MAX,
            AnswerKind::Uploads => UPLOADS_ANSWER_MAX,
            AnswerKind::Create | AnswerKind::Complete | AnswerKind::Copy => SMALL_ANSWER_MAX,
            AnswerKind::Object => OBJECT_ANSWER_MAX,
        }
    }

    const fn index(self) -> usize {
        self as usize
    }
}

/// The answers refused for their size since the store was made, by kind. A store and its clones
/// count together.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RefusedAnswers([u64; AnswerKind::ALL.len()]);

impl RefusedAnswers {
    /// The answers of `kind` refused.
    #[must_use]
    pub const fn of(&self, kind: AnswerKind) -> u64 {
        self.0[kind.index()]
    }
}

/// The caps in force and the count of refusals, one of each per kind.
#[derive(Debug)]
pub(super) struct Answers {
    limits: [AtomicU64; AnswerKind::ALL.len()],
    refused: [AtomicU64; AnswerKind::ALL.len()],
}

impl Answers {
    pub(super) fn new() -> Self {
        Self {
            limits: std::array::from_fn(|i| AtomicU64::new(AnswerKind::ALL[i].limit())),
            refused: Default::default(),
        }
    }

    pub(super) fn limit(&self, kind: AnswerKind) -> u64 {
        self.limits[kind.index()].load(Ordering::Relaxed)
    }

    /// Lowers the cap of `kind` (tests only: the caps are constants).
    #[cfg(test)]
    pub(super) fn set_limit(&self, kind: AnswerKind, limit: u64) {
        self.limits[kind.index()].store(limit, Ordering::Relaxed);
    }

    /// Counts a refusal of an answer of `kind` and gives the error.
    fn refuse(&self, kind: AnswerKind, limit: u64) -> ObjectStoreError {
        self.refused[kind.index()].fetch_add(1, Ordering::Relaxed);
        ObjectStoreError::AnswerTooLarge {
            kind: kind.name(),
            limit,
        }
    }

    fn read(&self) -> RefusedAnswers {
        RefusedAnswers(std::array::from_fn(|i| {
            self.refused[i].load(Ordering::Relaxed)
        }))
    }
}

impl Conn {
    /// The body of a 2xx answer of `kind`, read a piece at a time and refused, counted, once it
    /// is over the cap of its kind (module docs).
    pub(super) async fn read_answer(
        &self,
        mut resp: Response,
        kind: AnswerKind,
    ) -> Result<Bytes, ObjectStoreError> {
        let limit = self.answers.limit(kind);
        if resp.content_length().is_some_and(|length| length > limit) {
            return Err(self.answers.refuse(kind, limit));
        }
        let mut body = BytesMut::new();
        while let Some(piece) = resp.chunk().await.map_err(transport)? {
            if body.len() as u64 + piece.len() as u64 > limit {
                return Err(self.answers.refuse(kind, limit));
            }
            body.extend_from_slice(&piece);
        }
        Ok(body.freeze())
    }
}

/// The body of an error answer: at most [`ERROR_BODY_MAX`] bytes of it, the rest unread, or
/// nothing if the body fails before it ends.
pub(super) async fn error_body(mut resp: Response) -> Bytes {
    let mut body = BytesMut::new();
    while body.len() < ERROR_BODY_MAX {
        match resp.chunk().await {
            Ok(Some(piece)) => {
                let room = ERROR_BODY_MAX - body.len();
                body.extend_from_slice(&piece[..piece.len().min(room)]);
            }
            Ok(None) => break,
            Err(_) => return Bytes::new(),
        }
    }
    body.freeze()
}

impl S3Store {
    /// The answers refused for their size so far (module docs).
    #[must_use]
    pub fn refused_answers(&self) -> RefusedAnswers {
        self.conn.answers.read()
    }
}
