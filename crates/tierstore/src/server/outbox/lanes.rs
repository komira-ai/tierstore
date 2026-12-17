//! The lanes of an outbox (6.1): a fixed number of append-only lane files, one body written into
//! each at a time. A put takes a free lane, waiting for one, and writes its record: the header,
//! its body as chunks of up to 1 MiB, never held whole, and the trailer. The sequence number is
//! assigned as the trailer is written, under one lock, so sequence order is commit order; a body
//! that fails ends with a void trailer, which takes none. A lane moves to a new file once its
//! file passes `lane_bytes` after a record, and the new files are made, and their directory
//! synced, ahead of need ([`Lanes::prepare`]), so that a put does not wait for a directory sync.

use std::collections::VecDeque;
use std::num::NonZeroUsize;
use std::sync::{Arc, Condvar, Mutex};

use sha2::{Digest, Sha256};

use super::commit::GroupCommit;
use super::files::{LaneFiles, LaneName};
use super::format::{CHUNK_BYTES, FRAME_BYTES, Header, Kind, Level, Outcome, Trailer, chunk_frame};
use super::replay::{Replay, replay};
use super::{LaneError, lock, wait};

/// The shape of the lanes (`[local_cache.outbox]` `lanes` and `lane_bytes`, section 14).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LaneConfig {
    /// How many records are written at once: 16 by default.
    pub(crate) lanes: NonZeroUsize,
    /// The size past which a lane moves to a new file after a record: 64 MiB by default.
    pub(crate) lane_bytes: u64,
}

impl Default for LaneConfig {
    fn default() -> Self {
        Self {
            lanes: NonZeroUsize::new(16).unwrap_or(NonZeroUsize::MIN),
            lane_bytes: 64 << 20,
        }
    }
}

/// Where a record is: its lane file, the offset of its header, of its body's first chunk, and
/// its length from the header to the end of its trailer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RecordAt {
    /// The lane file.
    pub(crate) file: LaneName,
    /// The offset of the header.
    pub(crate) offset: u64,
    /// The offset of the body's first chunk frame.
    pub(crate) body: u64,
    /// The bytes from the header to the end of the trailer.
    pub(crate) len: u64,
}

impl RecordAt {
    /// The offset just past the record.
    pub(crate) fn end(&self) -> u64 {
        self.offset + self.len
    }
}

/// A committed record: where it is, its sequence number, and its body's length and SHA-256.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Stored {
    /// Its sequence number, from 1, in commit order.
    pub(crate) seq: u64,
    /// Where it is.
    pub(crate) at: RecordAt,
    /// The body's length.
    pub(crate) body_len: u64,
    /// The body's SHA-256.
    pub(crate) sha256: [u8; 32],
}

/// A lane: its current file and where the next record starts. A lane whose write failed is
/// broken: its file's tail is unknown, so its next record starts a new file.
#[derive(Debug, Clone, Copy)]
struct Lane {
    file: LaneName,
    end: u64,
    broken: bool,
}

#[derive(Debug)]
struct Pool {
    /// The free lanes: at most `lanes`.
    free: Vec<Lane>,
    /// Lane files made, and their names synced, that no lane has taken: at most `lanes`.
    spares: VecDeque<LaneName>,
    /// Spares being made by [`Lanes::prepare`].
    making: usize,
    /// The number of the next file to make.
    next_file: u64,
    /// The writers waiting for a free lane.
    waiting: usize,
    /// The files lanes moved off since [`Lanes::take_left`] was last called, each with its
    /// length: nothing is written to them again. At most one per record begun since then.
    left: Vec<(LaneName, u64)>,
}

/// The lanes of one outbox directory, and its group commit.
pub(crate) struct Lanes<F: LaneFiles> {
    files: F,
    lanes: usize,
    lane_bytes: u64,
    pool: Mutex<Pool>,
    freed: Condvar,
    /// The next sequence number; held while a trailer is written.
    next_seq: Mutex<u64>,
    commit: GroupCommit,
}

impl<F: LaneFiles> Lanes<F> {
    /// Replays the lane files of `files` (6.4), then makes a new file for each lane and as many
    /// spares, and syncs the directory once: a record is never written after a restart into a
    /// file that one before it wrote, whose tail a replay may have cut.
    pub(crate) fn open(files: F, config: LaneConfig) -> Result<(Arc<Self>, Replay), LaneError> {
        let replayed = replay(&files)?;
        let lanes = config.lanes.get();
        let this = Self {
            files,
            lanes,
            lane_bytes: config.lane_bytes,
            pool: Mutex::new(Pool {
                free: Vec::with_capacity(lanes),
                spares: VecDeque::with_capacity(lanes),
                making: 0,
                next_file: replayed.files.last().map_or(1, |last| last.0 + 1),
                waiting: 0,
                left: Vec::new(),
            }),
            freed: Condvar::new(),
            next_seq: Mutex::new(replayed.next_seq),
            commit: GroupCommit::new(lanes),
        };
        let first = this.make_files(lanes * 2)?;
        let mut pool = lock(&this.pool);
        pool.free.extend(first[..lanes].iter().map(|&file| Lane {
            file,
            end: 0,
            broken: false,
        }));
        pool.spares.extend(&first[lanes..]);
        drop(pool);
        Ok((Arc::new(this), replayed))
    }

    /// The files.
    #[cfg(test)]
    pub(crate) fn files(&self) -> &F {
        &self.files
    }

    /// The group commit.
    #[cfg(test)]
    pub(crate) fn commit(&self) -> &GroupCommit {
        &self.commit
    }

    /// The writers waiting for a free lane.
    #[cfg(test)]
    pub(crate) fn waiting(&self) -> usize {
        lock(&self.pool).waiting
    }

    /// The lane files whose sync failed, in the round of the group commit that failed: none
    /// while no sync failed. Once one failed, the lanes take no record until the process
    /// restarts.
    pub(crate) fn failed_files(&self) -> Vec<LaneName> {
        self.commit.failed_files()
    }

    /// Reads the record `stored` back and checks it: its header and trailer as a replay does
    /// (their framing and CRC, and the trailer's sequence number, length, SHA-256 and outcome
    /// those of `stored`), and its body as a read does (each chunk's CRC32C, the length and the
    /// SHA-256).
    ///
    /// # Errors
    /// The first check that failed, or a read of the file that failed.
    pub(crate) fn check(&self, stored: &Stored) -> Result<(), LaneError> {
        super::replay::check(&self.files, stored)?;
        let mut body = self.body(stored);
        while body.next_chunk()?.is_some() {}
        Ok(())
    }

    /// The files lanes moved off since the last call, each with its length: no record is
    /// written to them again, so their owner may remove each once its records have passed.
    pub(crate) fn take_left(&self) -> Vec<(LaneName, u64)> {
        std::mem::take(&mut lock(&self.pool).left)
    }

    /// Runs `with` on the sequence number the next record takes, holding it: no record commits
    /// meanwhile, so `with` sees every record committed before it as its committer's
    /// [`RecordWriter::commit_gated`] left it.
    pub(crate) fn with_next_seq<T>(&self, with: impl FnOnce(u64) -> T) -> T {
        let next = lock(&self.next_seq);
        with(*next)
    }

    /// Syncs every lane file written so far, through the group commit (a record of `page`
    /// included): what a hand-over of the cache lock does before it passes the lock (6.5).
    ///
    /// # Errors
    /// [`LaneError::SyncFailed`] when a sync failed, now or before.
    pub(crate) fn sync_written(&self) -> Result<(), LaneError> {
        self.commit.sync_written(&self.files)
    }

    /// Makes spare lane files until there are as many as lanes, and syncs the directory once;
    /// the owner calls it off the path of a put, after a lane moved to a spare. Returns how many
    /// it made.
    pub(crate) fn prepare(&self) -> Result<usize, LaneError> {
        let want = {
            let mut pool = lock(&self.pool);
            let want = self.lanes.saturating_sub(pool.spares.len() + pool.making);
            pool.making += want;
            want
        };
        if want == 0 {
            return Ok(0);
        }
        let made = self.make_files(want);
        let mut pool = lock(&self.pool);
        pool.making -= want;
        pool.spares.extend(made.as_deref().unwrap_or_default());
        drop(pool);
        made.map(|m| m.len())
    }

    /// Makes `n` new lane files and syncs the directory.
    fn make_files(&self, n: usize) -> Result<Vec<LaneName>, LaneError> {
        let names: Vec<LaneName> = {
            let mut pool = lock(&self.pool);
            let first = pool.next_file;
            pool.next_file += n as u64;
            (first..first + n as u64).map(LaneName).collect()
        };
        for &name in &names {
            self.files
                .create(name)
                .map_err(|source| LaneError::file("create", name, source))?;
        }
        self.files
            .sync_dir()
            .map_err(|source| LaneError::Dir { source })?;
        Ok(names)
    }

    /// Begins a record of `header` in a free lane, waiting for one.
    pub(crate) fn begin(self: &Arc<Self>, header: &Header) -> Result<RecordWriter<F>, LaneError> {
        let encoded = header.encode()?;
        self.commit.check()?;
        let mut lane = self.take_lane();
        if lane.broken || lane.end >= self.lane_bytes {
            match self.take_spare() {
                Ok(file) => {
                    lock(&self.pool).left.push((lane.file, lane.end));
                    lane = Lane {
                        file,
                        end: 0,
                        broken: false,
                    };
                }
                Err(e) => {
                    self.give_back(lane);
                    return Err(e);
                }
            }
        }
        Ok(RecordWriter::new(self.clone(), lane, header, encoded))
    }

    fn take_lane(&self) -> Lane {
        let mut pool = lock(&self.pool);
        pool.waiting += 1;
        loop {
            if let Some(lane) = pool.free.pop() {
                pool.waiting -= 1;
                return lane;
            }
            pool = wait(&self.freed, pool);
        }
    }

    fn give_back(&self, lane: Lane) {
        lock(&self.pool).free.push(lane);
        self.freed.notify_one();
    }

    /// A spare file, or, when none is left, a file made now and its name synced.
    fn take_spare(&self) -> Result<LaneName, LaneError> {
        if let Some(file) = lock(&self.pool).spares.pop_front() {
            return Ok(file);
        }
        Ok(self.make_files(1)?[0])
    }

    /// A reader of the body of `record`, which checks each chunk's CRC32C, the length and the
    /// SHA-256 as it reads.
    pub(crate) fn body(&self, record: &Stored) -> BodyReader<'_, F> {
        BodyReader {
            files: &self.files,
            file: record.at.file,
            pos: record.at.body,
            body_len: record.body_len,
            sha256: record.sha256,
            read: 0,
            hasher: Sha256::new(),
            done: false,
            window: None,
        }
    }

    /// A reader of `len` bytes of the body of `record` from its byte `first`: it steps over the
    /// chunks before them reading only their frames, checks the CRC32C of each chunk it reads,
    /// and gives only the bytes of the window. The SHA-256 of the whole body is not checked.
    pub(crate) fn body_window(&self, record: &Stored, first: u64, len: u64) -> BodyReader<'_, F> {
        BodyReader {
            window: Some((first, first.saturating_add(len))),
            done: len == 0,
            ..self.body(record)
        }
    }
}

/// How a record that reached its trailer ended ([`RecordWriter::commit_gated`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ended {
    /// Live: indexed, served and copied.
    Live(Stored),
    /// Void at its trailer: its body is in its lane, and nothing of it is indexed or copied.
    Void(Stored),
}

/// A record being written into a lane. Its bytes go to the lane file a chunk at a time; at most
/// one chunk and the header are held. [`RecordWriter::commit`] ends it live, and
/// [`RecordWriter::abort`], or a drop without either, ends it void.
pub(crate) struct RecordWriter<F: LaneFiles> {
    lanes: Arc<Lanes<F>>,
    /// The lane, until the record ends.
    lane: Option<Lane>,
    kind: Kind,
    level: Level,
    declared_len: Option<u64>,
    /// The CRC32C of the header's bytes.
    header_crc: u32,
    header_len: u64,
    /// The bytes of the record written to the file so far.
    flushed: u64,
    /// The record's bytes not yet written; the current chunk's frame is at `chunk_at`, its
    /// bytes after it.
    pending: Vec<u8>,
    chunk_at: usize,
    hasher: Sha256,
    body_len: u64,
    /// A write of the record failed: it can only be given up, and its lane is broken.
    failed: bool,
}

impl<F: LaneFiles> RecordWriter<F> {
    fn new(lanes: Arc<Lanes<F>>, lane: Lane, header: &Header, encoded: Vec<u8>) -> Self {
        let header_crc = crc32c::crc32c(&encoded);
        let header_len = encoded.len() as u64;
        let mut pending = encoded;
        let chunk_at = pending.len();
        pending.extend_from_slice(&[0; FRAME_BYTES]);
        Self {
            lanes,
            lane: Some(lane),
            kind: header.kind,
            level: header.level,
            declared_len: header.declared_len,
            header_crc,
            header_len,
            flushed: 0,
            pending,
            chunk_at,
            hasher: Sha256::new(),
            body_len: 0,
            failed: false,
        }
    }

    /// Appends `data` to the body, writing each chunk that fills.
    pub(crate) fn write(&mut self, mut data: &[u8]) -> Result<(), LaneError> {
        self.usable()?;
        if self.kind == Kind::Delete && !data.is_empty() {
            return Err(LaneError::DeleteBody);
        }
        let got = self.body_len + data.len() as u64;
        if let Some(declared) = self.declared_len.filter(|&d| got > d) {
            return Err(LaneError::Length { declared, got });
        }
        while !data.is_empty() {
            let room = CHUNK_BYTES - self.chunk_bytes();
            let (now, rest) = data.split_at(room.min(data.len()));
            self.pending.extend_from_slice(now);
            self.hasher.update(now);
            self.body_len += now.len() as u64;
            data = rest;
            if self.chunk_bytes() == CHUNK_BYTES {
                self.seal();
                let lane = self.lane_now()?;
                let upto = self.chunk_at;
                self.write_out(lane, upto)?;
            }
        }
        Ok(())
    }

    /// Ends the record live: writes what is left of the body and the trailer, with the next
    /// sequence number, in one write; for a `disk` record, waits for the group commit round that
    /// syncs its lane file. A body whose length is not the one the request declared ends void.
    #[cfg(test)]
    pub(crate) fn commit(self) -> Result<Stored, LaneError> {
        match self.commit_gated(|| true, |_, _| ())? {
            Ended::Live(stored) | Ended::Void(stored) => Ok(stored),
        }
    }

    /// [`RecordWriter::commit`], calling `then` with the record once its trailer is written and
    /// before any later record takes a sequence number, so the records reach `then` in sequence
    /// order (and before a `disk` record's sync); `live`, asked under the lock of the sequence
    /// numbers as the trailer is written, says whether the record ends live: when it says no, the record ends
    /// void (`docs/design/write-behind-ownership.md` 4.2: a trailer that finds the node's claim
    /// lapsed), takes no sequence number and is not synced. `then` is called with the record and
    /// whether it is live, under that lock, once a live record's lane file is counted among the
    /// files written ([`Lanes::sync_written`] covers it); a void record is given with the sequence
    /// number 0 and its body's real length and SHA-256, so that its body can be read back from its
    /// lane once.
    pub(crate) fn commit_gated(
        mut self,
        live: impl FnOnce() -> bool,
        then: impl FnOnce(&Stored, bool),
    ) -> Result<Ended, LaneError> {
        self.usable()?;
        if let Some(declared) = self.declared_len.filter(|&d| d != self.body_len) {
            self.give_up()?;
            return Err(LaneError::Length {
                declared,
                got: self.body_len,
            });
        }
        let lane = self.lane_now()?;
        self.end_body();
        let sha256: [u8; 32] = std::mem::take(&mut self.hasher).finalize().into();
        let lanes = Arc::clone(&self.lanes);
        let (stored, round) = {
            let mut next = lock(&lanes.next_seq);
            lanes.commit.check()?;
            let live = live();
            let trailer = Trailer {
                seq: if live { *next } else { 0 },
                body_len: self.body_len,
                sha256: if live { sha256 } else { [0; 32] },
                outcome: if live { Outcome::Live } else { Outcome::Void },
            };
            self.pending.extend(trailer.encode(self.header_crc));
            self.write_out(lane, self.pending.len())?;
            if live {
                *next += 1;
            }
            let at = RecordAt {
                file: lane.file,
                offset: lane.end,
                body: lane.end + self.header_len,
                len: self.flushed,
            };
            let stored = Stored {
                seq: trailer.seq,
                at,
                body_len: self.body_len,
                sha256,
            };
            // The lane file is among the written ones before `then` is told of the record: the
            // outbox frees the write's slot there, and a hand-over that waited for the slots
            // syncs the files written (6.5), so a file marked only after would be missed.
            let round = live.then(|| lanes.commit.written(lane.file));
            // From here a live record is live: a `disk` record whose sync then fails is still
            // indexed, served and copied, and its writer's error says only that its durability
            // is not known, as an error after the upstream took a put does.
            then(&stored, live);
            (stored, round)
        };
        self.lane = None;
        self.lanes.give_back(Lane {
            file: lane.file,
            end: stored.at.end(),
            broken: false,
        });
        let Some(round) = round else {
            return Ok(Ended::Void(stored));
        };
        if self.level == Level::Disk {
            self.lanes.commit.wait(&self.lanes.files, round)?;
        }
        Ok(Ended::Live(stored))
    }

    /// Ends the record void: nothing of it is indexed or visible, and its space is dead.
    pub(crate) fn abort(mut self) -> Result<(), LaneError> {
        self.give_up()
    }

    /// Writes the void trailer and gives the lane back; a lane whose write failed is given back
    /// broken, with nothing more written. Does nothing once the record has ended.
    fn give_up(&mut self) -> Result<(), LaneError> {
        let Some(mut lane) = self.lane.take() else {
            return Ok(());
        };
        let result = if self.failed {
            Ok(())
        } else {
            self.end_body();
            let trailer = Trailer {
                seq: 0,
                body_len: self.body_len,
                sha256: [0; 32],
                outcome: Outcome::Void,
            };
            self.pending.extend(trailer.encode(self.header_crc));
            self.write_out(lane, self.pending.len())
        };
        lane.broken = self.failed;
        lane.end += self.flushed;
        self.lanes.give_back(lane);
        result
    }

    fn usable(&self) -> Result<(), LaneError> {
        if self.failed || self.lane.is_none() {
            return Err(LaneError::Failed);
        }
        Ok(())
    }

    fn lane_now(&self) -> Result<Lane, LaneError> {
        self.lane.ok_or(LaneError::Failed)
    }

    /// The bytes of the current chunk.
    fn chunk_bytes(&self) -> usize {
        self.pending.len() - self.chunk_at - FRAME_BYTES
    }

    /// Fills in the current chunk's frame and starts the next chunk.
    fn seal(&mut self) {
        let frame = chunk_frame(&self.pending[self.chunk_at + FRAME_BYTES..]);
        self.pending[self.chunk_at..self.chunk_at + FRAME_BYTES].copy_from_slice(&frame);
        self.chunk_at = self.pending.len();
        self.pending.extend_from_slice(&[0; FRAME_BYTES]);
    }

    /// Seals the current chunk unless it is empty: the empty chunk after it ends the body.
    fn end_body(&mut self) {
        if self.chunk_bytes() > 0 {
            self.seal();
        }
    }

    /// Writes the first `upto` pending bytes at the record's next offset in `lane`'s file; a
    /// failure breaks the record and its lane.
    fn write_out(&mut self, lane: Lane, upto: usize) -> Result<(), LaneError> {
        let offset = lane.end + self.flushed;
        if let Err(source) = self
            .lanes
            .files
            .write_at(lane.file, offset, &self.pending[..upto])
        {
            self.failed = true;
            return Err(LaneError::file("write", lane.file, source));
        }
        self.flushed += upto as u64;
        self.pending.drain(..upto);
        self.chunk_at -= upto.min(self.chunk_at);
        Ok(())
    }
}

impl<F: LaneFiles> Drop for RecordWriter<F> {
    /// A record dropped before it ended (its client went away) ends void.
    fn drop(&mut self) {
        let _ = self.give_up();
    }
}

/// Reads the body of a record a chunk at a time, checking as it goes.
pub(crate) struct BodyReader<'a, F: LaneFiles> {
    files: &'a F,
    file: LaneName,
    pos: u64,
    body_len: u64,
    sha256: [u8; 32],
    read: u64,
    hasher: Sha256,
    done: bool,
    /// The bytes of the body to give, from and to, when not the whole of it.
    window: Option<(u64, u64)>,
}

impl<F: LaneFiles> BodyReader<'_, F> {
    /// The next chunk's bytes, or `None` at the end, once the body's length and SHA-256 are
    /// those of the trailer; `Err` names the first check that failed.
    pub(crate) fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, LaneError> {
        if self.done {
            return Ok(None);
        }
        let frame = self.read_exact(FRAME_BYTES)?;
        let mut fixed = [0; FRAME_BYTES];
        fixed.copy_from_slice(&frame);
        let (len, crc) = super::format::decode_frame(&fixed);
        if let Some((first, end)) = self.window {
            return self.next_in_window(len, crc, first, end);
        }
        if len == 0 {
            if self.read != self.body_len {
                return Err(self.fault(BodyFault::Length));
            }
            let sha256: [u8; 32] = std::mem::take(&mut self.hasher).finalize().into();
            if sha256 != self.sha256 {
                return Err(self.fault(BodyFault::Digest));
            }
            self.done = true;
            return Ok(None);
        }
        if len as usize > CHUNK_BYTES || self.read + u64::from(len) > self.body_len {
            return Err(self.fault(BodyFault::Length));
        }
        self.pos += FRAME_BYTES as u64;
        let bytes = self.read_exact(len as usize)?;
        if crc32c::crc32c(&bytes) != crc {
            return Err(self.fault(BodyFault::Crc));
        }
        self.pos += u64::from(len);
        self.read += u64::from(len);
        self.hasher.update(&bytes);
        Ok(Some(bytes))
    }

    /// The next chunk of a window `first..end` whose frame, of a chunk of `len` bytes and CRC
    /// `crc`, was just read: the chunks before the window are stepped over unread.
    fn next_in_window(
        &mut self,
        mut len: u32,
        mut crc: u32,
        first: u64,
        end: u64,
    ) -> Result<Option<Vec<u8>>, LaneError> {
        loop {
            if len == 0 || len as usize > CHUNK_BYTES {
                // The body ended before the window did, or a frame is not one.
                return Err(self.fault(BodyFault::Length));
            }
            let chunk_end = self.read + u64::from(len);
            self.pos += FRAME_BYTES as u64;
            if chunk_end > first {
                break;
            }
            self.pos += u64::from(len);
            self.read = chunk_end;
            let frame = self.read_exact(FRAME_BYTES)?;
            let mut fixed = [0; FRAME_BYTES];
            fixed.copy_from_slice(&frame);
            (len, crc) = super::format::decode_frame(&fixed);
        }
        let bytes = self.read_exact(len as usize)?;
        if crc32c::crc32c(&bytes) != crc {
            return Err(self.fault(BodyFault::Crc));
        }
        let start = self.read;
        self.pos += u64::from(len);
        self.read += u64::from(len);
        if self.read >= end {
            self.done = true;
        }
        let from = (first.max(start) - start) as usize;
        let to = (end.min(self.read) - start) as usize;
        Ok(Some(bytes[from..to].to_vec()))
    }

    /// The whole body, checked: for the tests, whose bodies are small.
    #[cfg(test)]
    pub(crate) fn read_all(mut self) -> Result<Vec<u8>, LaneError> {
        let mut all = Vec::new();
        while let Some(chunk) = self.next_chunk()? {
            all.extend(chunk);
        }
        Ok(all)
    }

    fn read_exact(&mut self, n: usize) -> Result<Vec<u8>, LaneError> {
        let bytes = self
            .files
            .read_at(self.file, self.pos, n)
            .map_err(|source| LaneError::file("read", self.file, source))?;
        if bytes.len() < n {
            return Err(self.fault(BodyFault::Short));
        }
        Ok(bytes)
    }

    fn fault(&mut self, fault: BodyFault) -> LaneError {
        self.done = true;
        LaneError::Body {
            file: self.file,
            offset: self.pos,
            fault,
        }
    }
}

/// Why a body read back does not check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum BodyFault {
    /// A chunk's bytes do not match its CRC32C.
    #[error("a chunk does not match its CRC32C")]
    Crc,
    /// The file ends inside the body.
    #[error("the body is cut short")]
    Short,
    /// The chunks hold more or fewer bytes than the trailer says.
    #[error("the body's length is not its trailer's")]
    Length,
    /// The bytes do not hash to the trailer's SHA-256.
    #[error("the body's SHA-256 is not its trailer's")]
    Digest,
}
