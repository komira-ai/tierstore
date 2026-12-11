//! The replay of the lane files at a start (6.4). For each file, from its start, it reads each
//! record's header and trailer, stepping over the body a chunk frame at a time (one small read
//! per MiB of body), and checks the CRC of the header and the trailer; the chunks' CRCs and the
//! SHA-256 are checked when a body is read ([`super::lanes::BodyReader`]), not here.
//!
//! **The cut rule.** Replay of a file stops at its first bad record (torn, zeroed or cut short),
//! and the rest of the file is dead. That loses no `disk` record: an `fdatasync` of a lane file
//! makes every byte before it durable, so a bad record had no completed sync after it in its
//! file, and every record after it was unsynced as well. Each cut is one [`Cut`].
//!
//! **The floor.** A record below the outbox's floor ([`super::floor`]) has passed: it is dropped,
//! and the next sequence number is above the floor even when every file was removed.

use super::LaneError;
use super::files::{LaneFiles, LaneName};
use super::floor;
use super::format::{
    CHUNK_BYTES, Decoded, FRAME_BYTES, HEADER_PREFIX_BYTES, Header, MAX_HEADER_BYTES,
    MAX_TRAILER_BYTES, Outcome, RECORD_MAGIC, ReadTrailer, TRAILER_MAGIC, TRAILER_PREFIX_BYTES,
    TRAILER_V1_BYTES, decode_frame, decode_header, decode_trailer,
};
use super::lanes::{RecordAt, Stored};

/// A live put or delete record found by a replay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Replayed {
    /// Its header.
    pub(crate) header: Header,
    /// Where it is, its sequence number and its body's length and SHA-256.
    pub(crate) stored: Stored,
}

/// A record this release cannot read and must not drop (12.2): it is never copied or freed,
/// and while one is live the outbox takes no write-behind put.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Kept {
    /// Where it is.
    pub(crate) at: RecordAt,
    /// Its format version.
    pub(crate) version: u8,
    /// Its kind's code.
    pub(crate) kind: u8,
    /// Its sequence number.
    pub(crate) seq: u64,
}

/// Where a lane file was cut: the offset of its first bad record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Cut {
    /// The lane file.
    pub(crate) file: LaneName,
    /// The offset of the first bad record; the file is dead from there.
    pub(crate) offset: u64,
}

/// What a replay found in an outbox directory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Replay {
    /// The lane files, in order of name.
    pub(crate) files: Vec<LaneName>,
    /// The live put and delete records, in sequence order.
    pub(crate) records: Vec<Replayed>,
    /// The records kept untouched.
    pub(crate) kept: Vec<Kept>,
    /// The records of a kind this release does not know whose must-understand flag was clear,
    /// passed over.
    pub(crate) skipped: u64,
    /// The void records.
    pub(crate) voids: u64,
    /// The files cut at a bad record (`tierstore_outbox_dropped_total{why="torn"}`).
    pub(crate) cuts: Vec<Cut>,
    /// The sequence number the next record takes: one past the highest found, from 1, and not
    /// below the floor.
    pub(crate) next_seq: u64,
    /// The floor found, 0 when there is none: every record below it has passed.
    pub(crate) floor: u64,
    /// The live put and delete records dropped because they are below the floor.
    pub(crate) below_floor: u64,
}

/// Replays every lane file of `files`.
pub(crate) fn replay<F: LaneFiles>(files: &F) -> Result<Replay, LaneError> {
    let found = files
        .read_floor()
        .map_err(|source| LaneError::Dir { source })?;
    let floor = found.map_or(Ok(0), |bytes| floor::decode(&bytes))?;
    let mut out = Replay {
        files: files.list().map_err(|source| LaneError::Dir { source })?,
        next_seq: floor.max(1),
        floor,
        ..Replay::default()
    };
    for file in out.files.clone() {
        replay_file(files, file, &mut out)?;
    }
    let before = out.records.len();
    out.records.retain(|r| r.stored.seq >= floor);
    out.below_floor = (before - out.records.len()) as u64;
    out.records.sort_by_key(|r| r.stored.seq);
    Ok(out)
}

fn replay_file<F: LaneFiles>(files: &F, file: LaneName, out: &mut Replay) -> Result<(), LaneError> {
    let len = files
        .len(file)
        .map_err(|source| LaneError::file("read", file, source))?;
    let mut offset = 0;
    while offset < len {
        let Some(found) = (Scan { files, file, len }).record(offset)? else {
            out.cuts.push(Cut { file, offset });
            return Ok(());
        };
        offset = found.at.end();
        let trailer = decode_trailer(&found.trailer);
        let decoded = decode_header(&found.header);
        if trailer.outcome == Some(Outcome::Void) {
            out.voids += 1;
            continue;
        }
        out.next_seq = out.next_seq.max(trailer.seq.saturating_add(1));
        match (trailer.outcome, decoded) {
            (Some(Outcome::Live), Decoded::Record(header)) => out.records.push(Replayed {
                header,
                stored: Stored {
                    seq: trailer.seq,
                    at: found.at,
                    body_len: trailer.body_len,
                    sha256: trailer.sha256,
                },
            }),
            (
                _,
                Decoded::Unknown {
                    must_understand: false,
                    ..
                },
            ) => out.skipped += 1,
            (_, decoded) => {
                let (version, kind) = match decoded {
                    Decoded::Unknown { version, kind, .. } => (version, kind),
                    Decoded::Record(_) => (found.header[0], found.header[1]),
                };
                out.kept.push(Kept {
                    at: found.at,
                    version,
                    kind,
                    seq: trailer.seq,
                });
            }
        }
    }
    Ok(())
}

/// Checks that the record `stored` is in its lane file as it was written: a record whose framing
/// and CRC hold at its offset, of its length, whose trailer has its sequence number, body length
/// and SHA-256 and the outcome `live`. Its body's chunks are not read.
///
/// # Errors
/// [`LaneError::Record`] when it is not, or a read of the file that failed.
pub(crate) fn check<F: LaneFiles>(files: &F, stored: &Stored) -> Result<(), LaneError> {
    let file = stored.at.file;
    let len = files
        .len(file)
        .map_err(|source| LaneError::file("read", file, source))?;
    let found = (Scan { files, file, len }).record(stored.at.offset)?;
    let read = found.map(|found| (found.at, decode_trailer(&found.trailer)));
    let written = ReadTrailer {
        seq: stored.seq,
        body_len: stored.body_len,
        sha256: stored.sha256,
        outcome: Some(Outcome::Live),
    };
    if read != Some((stored.at, written)) {
        return Err(LaneError::Record {
            file,
            offset: stored.at.offset,
        });
    }
    Ok(())
}

/// A record whose framing and CRC hold: its header and trailer bytes after their magic and
/// length, and where it is.
struct Found {
    header: Vec<u8>,
    trailer: Vec<u8>,
    at: RecordAt,
}

/// Reads records of one lane file of `len` bytes.
struct Scan<'a, F> {
    files: &'a F,
    file: LaneName,
    len: u64,
}

impl<F: LaneFiles> Scan<'_, F> {
    /// The record at `offset`, or `None` when it is bad.
    fn record(&self, offset: u64) -> Result<Option<Found>, LaneError> {
        let Some(prefix) = self.read(offset, HEADER_PREFIX_BYTES)? else {
            return Ok(None);
        };
        let header_len = u32::from_le_bytes([prefix[4], prefix[5], prefix[6], prefix[7]]);
        if prefix[..4] != RECORD_MAGIC || !(3..=MAX_HEADER_BYTES).contains(&header_len) {
            return Ok(None);
        }
        let body = offset + HEADER_PREFIX_BYTES as u64 + u64::from(header_len);
        let Some(header) = self.read(offset + HEADER_PREFIX_BYTES as u64, header_len as usize)?
        else {
            return Ok(None);
        };
        let Some(trailer_at) = self.step_over_body(body)? else {
            return Ok(None);
        };
        let Some(tprefix) = self.read(trailer_at, TRAILER_PREFIX_BYTES)? else {
            return Ok(None);
        };
        let trailer_len = u16::from_le_bytes([tprefix[4], tprefix[5]]);
        if tprefix[..4] != TRAILER_MAGIC
            || !(TRAILER_V1_BYTES..=MAX_TRAILER_BYTES).contains(&trailer_len)
        {
            return Ok(None);
        }
        let rest_at = trailer_at + TRAILER_PREFIX_BYTES as u64;
        let Some(mut trailer) = self.read(rest_at, usize::from(trailer_len))? else {
            return Ok(None);
        };
        let crc_at = trailer.len() - 4;
        let crc = u32::from_le_bytes([
            trailer[crc_at],
            trailer[crc_at + 1],
            trailer[crc_at + 2],
            trailer[crc_at + 3],
        ]);
        let mut sum = crc32c::crc32c(&prefix);
        for part in [&header[..], &tprefix[..], &trailer[..crc_at]] {
            sum = crc32c::crc32c_append(sum, part);
        }
        if sum != crc {
            return Ok(None);
        }
        trailer.truncate(crc_at);
        let end = rest_at + u64::from(trailer_len);
        Ok(Some(Found {
            header,
            trailer,
            at: RecordAt {
                file: self.file,
                offset,
                body,
                len: end - offset,
            },
        }))
    }

    /// Steps over the chunks of a body that starts at `at`, reading only their frames; the
    /// offset of the trailer, or `None` when a frame is bad or the file ends first.
    fn step_over_body(&self, mut at: u64) -> Result<Option<u64>, LaneError> {
        loop {
            let Some(frame) = self.read(at, FRAME_BYTES)? else {
                return Ok(None);
            };
            let mut fixed = [0; FRAME_BYTES];
            fixed.copy_from_slice(&frame);
            let (len, crc) = decode_frame(&fixed);
            at += FRAME_BYTES as u64;
            if len == 0 {
                return Ok((crc == 0).then_some(at));
            }
            at += u64::from(len);
            if len as usize > CHUNK_BYTES || at > self.len {
                return Ok(None);
            }
        }
    }

    /// `n` bytes from `offset`, or `None` when the file ends first.
    fn read(&self, offset: u64, n: usize) -> Result<Option<Vec<u8>>, LaneError> {
        let bytes = self
            .files
            .read_at(self.file, offset, n)
            .map_err(|source| LaneError::file("read", self.file, source))?;
        Ok((bytes.len() == n).then_some(bytes))
    }
}
