//! The record of a lane file, version 1 (`docs/design/ack-levels.md`, 6.1;
//! `docs/stored-formats.md`, "Outbox lane file"). Every integer is little-endian.
//!
//! - **Header**: the magic `TSOR`; the length of the rest of the header (u32, from 3 to
//!   [`MAX_HEADER_BYTES`]); the format version (u8, 1); the kind (u8: 1 put, 2 delete); the flags
//!   (u8: bit 0, must-understand). Then, for a put or a delete: the asked level (u8: 1 `page`,
//!   2 `disk`), the write mode (u8: 0 plain, 1 create-only), whether the request declared the
//!   body's length (u8: 0 or 1) and that length (u64, 0 when it did not), the key (u16 length,
//!   UTF-8 bytes) and the order group (u16 length, UTF-8 bytes; empty for the policy's own
//!   group). Then, only when it is not 0, the generation of the claim the record was written
//!   under (u64, `docs/design/write-behind-ownership.md` 13): a record that ends at the group has
//!   generation 0, and one written under no claim ends there. A reader passes over bytes after
//!   the fields it knows, so a field is added at the end.
//! - **Body**: chunks, each its length (u32, 1 to [`CHUNK_BYTES`]), the CRC32C of its bytes
//!   (u32) and the bytes; an empty chunk (length 0, CRC 0) ends it. A delete's body is that empty
//!   chunk alone.
//! - **Trailer**: the magic `TSOT`; the length of the rest of the trailer (u16, from
//!   [`TRAILER_V1_BYTES`] to [`MAX_TRAILER_BYTES`]); the sequence number (u64; 0 in a void
//!   record, which takes none); the body's length (u64); its SHA-256 (32 bytes; zeros in a void
//!   record); the outcome (u8: 1 live, 2 void); and, as its last 4 bytes, the CRC32C of the
//!   header's bytes and of the trailer's bytes before it.
//!
//! A record whose CRCs hold but which this release cannot read (a later version, kind, level,
//! mode or outcome) is never dropped: it is kept untouched, except one of a kind this release
//! does not know whose must-understand flag is clear, which is passed over (12.2).

use super::LaneError;

/// The magic of a record's header.
pub(crate) const RECORD_MAGIC: [u8; 4] = *b"TSOR";
/// The magic of a record's trailer.
pub(crate) const TRAILER_MAGIC: [u8; 4] = *b"TSOT";
/// The format version this release writes.
pub(crate) const VERSION: u8 = 1;
/// The most bytes of body in one chunk.
pub(crate) const CHUNK_BYTES: usize = 1 << 20;
/// The most bytes of a key, and of an order group's name (S3's limit on a key).
pub(crate) const MAX_NAME_BYTES: usize = 1024;
/// The most bytes of a header after its magic and length that a reader takes.
pub(crate) const MAX_HEADER_BYTES: u32 = 64 * 1024;
/// The bytes of a trailer of version 1 after its magic and length.
pub(crate) const TRAILER_V1_BYTES: u16 = 8 + 8 + 32 + 1 + 4;
/// The most bytes of a trailer after its magic and length that a reader takes.
pub(crate) const MAX_TRAILER_BYTES: u16 = 4096;
/// The bytes of a chunk's frame: its length and its CRC32C.
pub(crate) const FRAME_BYTES: usize = 8;
/// The bytes of a header's magic and length.
pub(crate) const HEADER_PREFIX_BYTES: usize = 8;
/// The bytes of a trailer's magic and length.
pub(crate) const TRAILER_PREFIX_BYTES: usize = 6;

const KIND_PUT: u8 = 1;
const KIND_DELETE: u8 = 2;
const FLAG_MUST_UNDERSTAND: u8 = 1;
const OUTCOME_LIVE: u8 = 1;
const OUTCOME_VOID: u8 = 2;

/// What a record asks of the upstream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// A put of the record's body under its key.
    Put,
    /// A delete of its key; the body is empty.
    Delete,
}

/// The level a write-behind put or delete asked for (1.1): whether it is answered once written
/// (`page`) or once its lane is synced (`disk`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Level {
    /// Answered once the record is in the lane file, in the page cache.
    Page,
    /// Answered once a group commit synced the lane file (6.2).
    Disk,
}

/// How the copier sends a put upstream (4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WriteMode {
    /// A put that replaces the key.
    Plain,
    /// A create-only put (`If-None-Match: *`).
    CreateOnly,
}

/// How a record ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Its body was whole: the record is committed, with a sequence number.
    Live,
    /// Its body failed (the client went away, or its checksum did not match): the record's
    /// space is dead and nothing of it is visible.
    Void,
}

/// The header of a put or delete record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Header {
    /// A put or a delete.
    pub(crate) kind: Kind,
    /// The level the request asked for.
    pub(crate) level: Level,
    /// Plain or create-only.
    pub(crate) mode: WriteMode,
    /// The object's key.
    pub(crate) key: String,
    /// The order group's name (5.2); empty for the policy's own group.
    pub(crate) group: String,
    /// The body's length, when the request declared it.
    pub(crate) declared_len: Option<u64>,
    /// The generation of the claim the record was written under (at least 1), or 0 for a record
    /// written under none.
    pub(crate) generation: u64,
}

impl Header {
    /// The header's bytes, magic and length first; a key or a group this format cannot hold is
    /// refused.
    pub(crate) fn encode(&self) -> Result<Vec<u8>, LaneError> {
        if self.key.is_empty() {
            return Err(LaneError::EmptyKey);
        }
        if self.key.len() > MAX_NAME_BYTES {
            return Err(LaneError::KeyTooLong(self.key.len()));
        }
        if self.group.len() > MAX_NAME_BYTES {
            return Err(LaneError::GroupTooLong(self.group.len()));
        }
        let mut b = Vec::with_capacity(40 + self.key.len() + self.group.len());
        b.extend_from_slice(&RECORD_MAGIC);
        b.extend_from_slice(&[0; 4]);
        b.push(VERSION);
        b.push(match self.kind {
            Kind::Put => KIND_PUT,
            Kind::Delete => KIND_DELETE,
        });
        b.push(FLAG_MUST_UNDERSTAND);
        b.push(match self.level {
            Level::Page => 1,
            Level::Disk => 2,
        });
        b.push(match self.mode {
            WriteMode::Plain => 0,
            WriteMode::CreateOnly => 1,
        });
        b.push(u8::from(self.declared_len.is_some()));
        b.extend_from_slice(&self.declared_len.unwrap_or(0).to_le_bytes());
        for name in [&self.key, &self.group] {
            // Both are at most MAX_NAME_BYTES, checked above.
            b.extend_from_slice(&(name.len() as u16).to_le_bytes());
            b.extend_from_slice(name.as_bytes());
        }
        if crate::GENERATIONS && self.generation != 0 {
            b.extend_from_slice(&self.generation.to_le_bytes());
        }
        let rest = (b.len() - HEADER_PREFIX_BYTES) as u32;
        b[4..8].copy_from_slice(&rest.to_le_bytes());
        Ok(b)
    }
}

/// What a reader makes of a header whose record checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Decoded {
    /// A put or a delete of version 1.
    Record(Header),
    /// A record this release cannot read: of another version or kind, or with a field value it
    /// does not know. It is kept untouched when `must_understand`, else passed over; only a
    /// kind this release does not know, of version 1 with the flag clear, is passed over.
    Unknown {
        /// The format version.
        version: u8,
        /// The kind's code.
        kind: u8,
        /// Whether a reader that cannot read it must keep it.
        must_understand: bool,
    },
}

/// Reads a header from its bytes after the magic and the length (at least 3 of them: the
/// reader checks that before it checks the CRC).
pub(crate) fn decode_header(rest: &[u8]) -> Decoded {
    let mut r = Reader(rest);
    let (version, kind, flags) = (
        r.u8().unwrap_or(0),
        r.u8().unwrap_or(0),
        r.u8().unwrap_or(0),
    );
    let known = version == VERSION && (kind == KIND_PUT || kind == KIND_DELETE);
    if known && let Some(header) = fields_v1(kind, &mut r) {
        return Decoded::Record(header);
    }
    Decoded::Unknown {
        version,
        kind,
        must_understand: flags & FLAG_MUST_UNDERSTAND != 0 || version != VERSION || known,
    }
}

/// The fields of a put or delete of version 1, or `None` when one does not read.
fn fields_v1(kind: u8, r: &mut Reader<'_>) -> Option<Header> {
    let level = match r.u8()? {
        1 => Level::Page,
        2 => Level::Disk,
        _ => return None,
    };
    let mode = match r.u8()? {
        0 => WriteMode::Plain,
        1 => WriteMode::CreateOnly,
        _ => return None,
    };
    let declared = r.u8()?;
    let len = r.u64()?;
    let declared_len = match declared {
        0 => None,
        1 => Some(len),
        _ => return None,
    };
    let key = r.name()?;
    let group = r.name()?;
    // A record written before the field, or under no claim, ends at the group: fewer than 8 bytes
    // after it read as no generation, and never fail the header.
    let generation = if crate::GENERATIONS {
        r.u64().unwrap_or(0)
    } else {
        0
    };
    Some(Header {
        kind: if kind == KIND_PUT {
            Kind::Put
        } else {
            Kind::Delete
        },
        level,
        mode,
        key,
        group,
        declared_len,
        generation,
    })
}

/// The trailer of a record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Trailer {
    /// The sequence number; 0 in a void record.
    pub(crate) seq: u64,
    /// The body's length.
    pub(crate) body_len: u64,
    /// The body's SHA-256; zeros in a void record.
    pub(crate) sha256: [u8; 32],
    /// Live or void.
    pub(crate) outcome: Outcome,
}

impl Trailer {
    /// The trailer's bytes, magic first and CRC last; `header_crc` is the CRC32C of the record's
    /// header bytes.
    pub(crate) fn encode(&self, header_crc: u32) -> Vec<u8> {
        let mut b = Vec::with_capacity(TRAILER_PREFIX_BYTES + usize::from(TRAILER_V1_BYTES));
        b.extend_from_slice(&TRAILER_MAGIC);
        b.extend_from_slice(&TRAILER_V1_BYTES.to_le_bytes());
        b.extend_from_slice(&self.seq.to_le_bytes());
        b.extend_from_slice(&self.body_len.to_le_bytes());
        b.extend_from_slice(&self.sha256);
        b.push(match self.outcome {
            Outcome::Live => OUTCOME_LIVE,
            Outcome::Void => OUTCOME_VOID,
        });
        let crc = crc32c::crc32c_append(header_crc, &b);
        b.extend_from_slice(&crc.to_le_bytes());
        b
    }
}

/// A trailer as read, its outcome a code this release may not know.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReadTrailer {
    /// The sequence number.
    pub(crate) seq: u64,
    /// The body's length.
    pub(crate) body_len: u64,
    /// The body's SHA-256.
    pub(crate) sha256: [u8; 32],
    /// The outcome, or `None` for a code this release does not know.
    pub(crate) outcome: Option<Outcome>,
}

/// Reads a trailer from its bytes after the magic and the length (at least
/// [`TRAILER_V1_BYTES`] of them: the reader checks that before it checks the CRC).
pub(crate) fn decode_trailer(rest: &[u8]) -> ReadTrailer {
    let mut r = Reader(rest);
    let seq = r.u64().unwrap_or(0);
    let body_len = r.u64().unwrap_or(0);
    let sha256 = r.array().unwrap_or([0; 32]);
    let outcome = match r.u8() {
        Some(OUTCOME_LIVE) => Some(Outcome::Live),
        Some(OUTCOME_VOID) => Some(Outcome::Void),
        _ => None,
    };
    ReadTrailer {
        seq,
        body_len,
        sha256,
        outcome,
    }
}

/// The frame of a chunk of `bytes`: its length and its CRC32C. An empty chunk's frame (all
/// zeros) ends a body.
pub(crate) fn chunk_frame(bytes: &[u8]) -> [u8; FRAME_BYTES] {
    let mut frame = [0; FRAME_BYTES];
    // A chunk is at most CHUNK_BYTES.
    frame[..4].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
    frame[4..].copy_from_slice(&crc32c::crc32c(bytes).to_le_bytes());
    frame
}

/// A frame as read: the chunk's length and its CRC32C.
pub(crate) fn decode_frame(frame: &[u8; FRAME_BYTES]) -> (u32, u32) {
    let mut r = Reader(frame);
    (r.u32().unwrap_or(0), r.u32().unwrap_or(0))
}

/// Little-endian fields from the front of a slice.
struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Option<&[u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }

    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }

    fn u8(&mut self) -> Option<u8> {
        self.array::<1>().map(|[b]| b)
    }

    fn u32(&mut self) -> Option<u32> {
        self.array().map(u32::from_le_bytes)
    }

    fn u64(&mut self) -> Option<u64> {
        self.array().map(u64::from_le_bytes)
    }

    /// A u16 length and that many bytes of UTF-8.
    fn name(&mut self) -> Option<String> {
        let len = self.array().map(u16::from_le_bytes)?;
        let bytes = self.take(usize::from(len))?;
        String::from_utf8(bytes.to_vec()).ok()
    }
}
