//! The reads of the cache as streams: the chunks of a read are handed on as they are read from a
//! file or from the upstream, so that a read holds one chunk (`fill_chunk` bytes) in memory
//! whatever the size of the object.
//!
//! - A hit is read from the object's file a piece at a time (a MiB, or `fill_chunk` if that is
//!   less), the next piece read while one is sent, so a read holds at most two pieces.
//! - A miss whose fill runs is read from the file the fill stages, up to the bytes the fill has
//!   written, while the fill goes on: the readers of one key each read the file with a handle of
//!   their own and share no bytes in memory. The last `fill_chunk` bytes of the window a reader
//!   asked for are held back until the fill has ended and said whether the object is good (the
//!   hash of a key named by its content, the second HEAD of any other key, the link into
//!   `obj/`), so a body that is not good never ends with all of its bytes: it ends with the
//!   error of the fill, which the answer turns into a broken response, never a clean end.
//! - A read that goes to the upstream (a key that is not kept, a range of a large object, a miss
//!   that finds every fill running) is read a chunk at a time by ranged reads, each made when
//!   the one before has been taken. These are the reads of `get_stream`; the S3 front's
//!   `open_read` reads the upstream with one GET (module `tee`).
//! - Every read of all of a key named by its content (`<prefix>l/<sha256>`) is checked against its
//!   name, whichever way its bytes come ([`Verify`]): a read from the upstream, the rest of a read
//!   that followed a fill that ended without an object, and the S3 front's pass-through. Its last
//!   bytes are given only once the whole has hashed to the name; a body that does not ends with
//!   the error of a fill whose bytes do not hash, counted as one (`hash_mismatch`), never cleanly.
//!   A range that is not all of the object cannot be checked against the hash of the whole, and
//!   is given as the upstream sends it; nor can a range of at most one chunk that `get_stream`
//!   reads with no HEAD, whose object's size it does not learn. The fill of a range, when there is
//!   one, is checked before the cache keeps the object.

use std::fs::File;
use std::future;
use std::io;
use std::os::unix::fs::FileExt as _;
use std::sync::Arc;

use bytes::{Bytes, BytesMut};
use futures::StreamExt as _;
use futures::stream;
use sha2::{Digest as _, Sha256};
use tokio::sync::watch;

use crate::{ByteRange, ContentAddressed, Error, Meta, ReadBody};

use super::fill::{Filled, Live, Pending, Stop, not_its_name, tagged, written_over};
use super::layout::{Name, Sidecar, data_path, meta_path, name_in};
use super::loaded::Checked;
use super::metrics::{add, bump};
use super::scrub::identity;
use super::{Inner, locked};

/// The offset and length that `range` asks of an object of `size` bytes.
pub(super) fn window(range: Option<ByteRange>, size: u64) -> Result<(u64, u64), Error> {
    let Some(range) = range else {
        return Ok((0, size));
    };
    if range.offset() > size {
        let text = format!(
            "range starting at {} is past the end of the {size}-byte object",
            range.offset()
        );
        return Err(Error::Other(text));
    }
    Ok((range.offset(), range.size().min(size - range.offset())))
}

/// The check of the bytes a read gives on from the upstream against the name of a key named by
/// its content: the SHA-256 of every byte given so far, from the first, and the digest the whole
/// must have.
pub(super) struct Verify {
    hasher: Sha256,
    wanted: String,
}

impl Verify {
    /// The check of a read of all of `key` from its first byte; none for a key that is not named
    /// by its content under the folder `content`.
    pub(super) fn of(content: &ContentAddressed, key: &str) -> Option<Self> {
        let wanted = name_in(content, key).content?;
        let hasher = Sha256::new();
        Some(Self { hasher, wanted })
    }

    /// Takes the next bytes given.
    pub(super) fn update(&mut self, bytes: &[u8]) {
        self.hasher.update(bytes);
    }

    /// Whether the bytes given, all of the object, hash to its name.
    pub(super) fn matches(self) -> bool {
        hex::encode(self.hasher.finalize()) == self.wanted
    }
}

/// Whether `error` says the file is not there, or not as long as the cache believes.
pub(super) fn gone(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::UnexpectedEof
    )
}

/// Where the bytes of a read came from, for the counters.
#[derive(Clone, Copy)]
enum Served {
    /// The cache answered on its own.
    Local,
    /// The upstream's bytes (read on to the client, whether or not they were kept).
    Upstream,
}

/// The most bytes a read of a cached file holds in one piece: a hit of an object of many MiB is
/// handed on a MiB at a time, with the next MiB read meanwhile ([`Inner::from_file`]).
pub(super) const FILE_PIECE: u64 = 1 << 20;

/// The piece a read of a cached file is made of: [`FILE_PIECE`], or `fill_chunk` if that is less,
/// so that a read holds at most two pieces (the one being sent and the one read ahead), never more
/// than two chunks.
pub(super) fn file_piece(chunk: u64) -> u64 {
    chunk.clamp(1, FILE_PIECE)
}

/// A read of a window of a cached file a piece at a time, with the read of the next piece begun
/// when a piece is handed on (see [`Inner::from_file`]).
struct Ahead {
    inner: Arc<Inner>,
    file: Arc<File>,
    /// The offset of the next piece to hand on.
    at: u64,
    end: u64,
    piece: u64,
    /// The read of the piece at `at`, once begun.
    reading: Option<crate::blocking::Spawned<io::Result<Bytes>>>,
}

impl Ahead {
    /// The read of the piece at `offset`, begun in the work lane of the blocking calls, on a
    /// thread that may block.
    fn begin(&self, offset: u64) -> crate::blocking::Spawned<io::Result<Bytes>> {
        let len = (self.end - offset).min(self.piece);
        let file = Arc::clone(&self.file);
        crate::blocking::spawn_work(move || read_at(&file, offset, len))
    }

    /// The next piece, `None` at the end of the window; the read of the one after it is begun
    /// before this one is returned.
    async fn next(&mut self) -> Result<Option<Bytes>, Error> {
        if self.at >= self.end {
            return Ok(None);
        }
        let reading = match self.reading.take() {
            Some(reading) => reading,
            None => self.begin(self.at),
        };
        // A read whose task panicked is an error of the read, as its own failure is.
        let bytes = reading
            .await
            .map_err(io::Error::other)
            .and_then(|read| read);
        let bytes =
            bytes.map_err(|error| Error::Other(format!("reading the cached object: {error}")))?;
        self.at += bytes.len() as u64;
        if self.at < self.end {
            self.reading = Some(self.begin(self.at));
        }
        Ok(Some(bytes))
    }
}

/// `len` bytes of `file` from `offset`, read on the calling thread, which may block.
fn read_at(file: &File, offset: u64, len: u64) -> io::Result<Bytes> {
    // `len` is at most a chunk, which memory holds.
    let mut bytes = vec![0; len as usize];
    file.read_exact_at(&mut bytes, offset)?;
    Ok(Bytes::from(bytes))
}

/// `len` bytes of `file` from `offset`, read on a thread that may block, in the work lane of the
/// blocking calls.
#[expect(
    clippy::expect_used,
    reason = "a blocking task's panic is a bug, passed on"
)]
pub(super) async fn read_piece(file: Arc<File>, offset: u64, len: u64) -> io::Result<Bytes> {
    let reading = crate::blocking::work(move || read_at(&file, offset, len));
    reading.await.expect("a read does not panic")
}

/// A file that is not the object the cache recorded: why, and the file that was found on the
/// name, held open with its identity (none if no file could be opened), so that an entry is
/// dropped for it only while the name is still that file (see `drop_if_unchanged`).
struct Unfit {
    error: io::Error,
    found: Option<(File, (u64, u64))>,
}

impl Unfit {
    /// The device and inode of the file that was found, if one was.
    fn identity(&self) -> Option<(u64, u64)> {
        self.found.as_ref().map(|(_, identity)| *identity)
    }
}

impl From<io::Error> for Unfit {
    fn from(error: io::Error) -> Self {
        Self { error, found: None }
    }
}

/// The file at `path`, opened, if it is a regular file of exactly `size` bytes, the size the
/// cache recorded when it kept the object. A file of another size (a power cut left it short,
/// the cache does not sync its fills) is `UnexpectedEof`, which the caller takes as a lost object.
/// The check costs one `fstat` of a file that is being opened anyway.
fn open_whole(path: &std::path::Path, size: u64) -> Result<File, Unfit> {
    let file = File::open(path)?;
    let meta = file.metadata()?;
    let error = if !meta.is_file() {
        io::Error::other("the object's name is not a file")
    } else if meta.len() != size {
        io::Error::from(io::ErrorKind::UnexpectedEof)
    } else {
        return Ok(file);
    };
    let found = Some((file, identity(&meta)));
    Err(Unfit { error, found })
}

/// What a read-only cache's index says of an object, to check against the directory: the holder
/// may have deleted the object and put it again since the scan.
pub(super) struct Believed {
    pub size: u64,
    pub tag: String,
}

/// The file at `path` as [`open_whole`] opens it, if it is the object that `believed` describes:
/// exactly the size of the index, and the sidecar of `root` says the size and tag of the index.
/// The sidecar is read after the file is opened: the holder renames a new sidecar into place
/// before it links the new data file, so a file that is a new version has a sidecar that is a
/// new version too, and a file that is the old version is whole and still the one the index
/// describes. A mismatch is `InvalidData`.
fn open_believed(root: &std::path::Path, hex: &str, believed: &Believed) -> Result<File, Unfit> {
    let file = open_whole(&data_path(root, hex), believed.size)?;
    if !same_version_on_disk(root, hex, believed) {
        return Err(io::Error::from(io::ErrorKind::InvalidData).into());
    }
    Ok(file)
}

/// Whether the sidecar of `hex` under `root` reads and says the size and tag of `believed`.
pub(super) fn same_version_on_disk(root: &std::path::Path, hex: &str, believed: &Believed) -> bool {
    std::fs::read(meta_path(root, hex))
        .ok()
        .and_then(|text| serde_json::from_slice::<Sidecar>(&text).ok())
        .is_some_and(|sidecar| sidecar.size == believed.size && sidecar.tag == believed.tag)
}

/// The bytes of `body`, collected: a read held whole.
pub(super) async fn whole(mut body: ReadBody) -> Result<Bytes, Error> {
    let mut whole = BytesMut::new();
    while let Some(chunk) = body.next().await {
        whole.extend_from_slice(&chunk?);
    }
    Ok(whole.freeze())
}

/// `body` with its first chunk taken, so that a read that fails at once (the object is not
/// there, the range is past its end) is the error of the call and not of the body.
pub(super) async fn eager(mut body: ReadBody) -> Result<ReadBody, Error> {
    match body.next().await {
        None => Ok(stream::empty().boxed()),
        Some(Err(error)) => Err(error),
        Some(Ok(first)) => Ok(stream::once(future::ready(Ok(first))).chain(body).boxed()),
    }
}

/// The bytes of `body`, which may be no more than `want`: the read ends with an error at the first
/// byte past them, so a body that is far too long is never held. A body of one piece is given as
/// it is, with no copy.
pub(super) async fn read_within(mut body: ReadBody, want: u64) -> Result<Bytes, Error> {
    let mut pieces = Vec::new();
    let mut held = 0_u64;
    while let Some(piece) = body.next().await {
        let piece = piece?;
        held += piece.len() as u64;
        if held > want {
            return Err(Error::Other(
                "the upstream gave more bytes than were asked".to_owned(),
            ));
        }
        pieces.push(piece);
    }
    if pieces.len() == 1 {
        return Ok(pieces.remove(0));
    }
    Ok(Bytes::from(pieces.concat()))
}

impl Inner {
    /// Whether the object the index holds is the one on the disk. A read-only cache's index is
    /// its scan, and the holder may have put the object again since, so the sidecar is read; a
    /// read-write cache, and a key named by its content, need no check.
    /// An entry loaded from the saved index and not checked since is checked first (`loaded`).
    pub(super) async fn unchanged(self: &Arc<Self>, name: &Name, meta: &Meta) -> bool {
        match self.check_loaded_name(name).await {
            Checked::Bad => return false,
            Checked::Good | Checked::Nothing => {}
        }
        if self.read_write() || name.content.is_some() {
            return true;
        }
        let believed = Believed {
            size: meta.size,
            tag: meta.tag.clone(),
        };
        let (root, hex) = (self.config.path.clone(), name.hex.clone());
        let reading = crate::blocking::work(move || same_version_on_disk(&root, &hex, &believed));
        reading.await.unwrap_or(false)
    }

    /// The bytes a read holds at a time.
    fn chunk(&self) -> u64 {
        self.config.fill_chunk.max(1)
    }

    fn served(&self, from: Served, len: u64) {
        let counters = &self.counters;
        match from {
            Served::Local => add(&counters.bytes_served_local, len),
            Served::Upstream => add(&counters.bytes_served_upstream, len),
        }
    }

    /// `len` bytes of the object from `offset` (to its end for `None`), read from the upstream a
    /// chunk at a time, keeping nothing.
    ///
    /// A read of more than one chunk is pinned to the version it began with: a HEAD before the
    /// first chunk and another before the last chunk is given, and a body whose object changed
    /// between them ends with an error, so a same-size overwrite never makes one body of two
    /// versions. `expect` is the version bytes already given to the client came from (a read
    /// that goes on after a fill); the read is pinned, whatever its size, and fails if the
    /// upstream has another. A read of all of a key named by its content is checked against its
    /// name before its last chunk is given ([`Verify`]); `verify` is the check of the bytes
    /// already given to the client, for the rest of a whole read that followed a fill.
    pub(super) fn chunked(
        self: &Arc<Self>,
        key: &str,
        window: (u64, Option<u64>),
        expect: Option<Meta>,
        verify: Option<Verify>,
    ) -> ReadBody {
        let (offset, len) = window;
        let chunks = Chunks {
            inner: Arc::clone(self),
            key: key.to_owned(),
            at: offset,
            left: len,
            expect,
            pin: None,
            verify,
            started: false,
            finished: false,
        };
        stream::unfold(chunks, |mut chunks| async move {
            let item = chunks.next().await?;
            Some((item, chunks))
        })
        .boxed()
    }

    /// The bytes of `range` of the object `key`, of the on-disk name `name`, as a stream, if it is
    /// in the cache: `hit` says whether this is a read the cache answers on its own (a hit) or the
    /// read that follows a fill.
    #[expect(
        clippy::expect_used,
        reason = "a blocking task's panic is a bug, passed on"
    )]
    pub(super) async fn open_kept(
        self: &Arc<Self>,
        key: &str,
        name: &Name,
        range: Option<ByteRange>,
        hit: bool,
    ) -> Result<Option<ReadBody>, Error> {
        // An entry loaded from the saved index is checked at its first use: one that is not what
        // the file said is dropped, and the read is a miss.
        if self.check_loaded_name(name).await == Checked::Bad {
            return Ok(None);
        }
        let used = locked(&self.index).used(&name.hex, self.clock.now());
        let Some(size) = used else {
            return self.open_extent(key, name, range).await;
        };
        // A read-only cache's index is its scan, and the holder may have put the object again
        // since: the file and its sidecar are checked against the index. The bytes of a key named
        // by its content cannot change.
        let believed = (!self.read_write() && name.content.is_none())
            .then(|| self.believed(&name.hex))
            .flatten();
        let checked = believed.is_some();
        let (offset, len) = match window(range, size) {
            Ok(window) => window,
            // The object may be longer now, so the range may not be past its end.
            Err(_) if checked => return Ok(None),
            Err(error) => return Err(error),
        };
        let root = self.config.path.clone();
        let hex = name.hex.clone();
        let opening = crate::blocking::work(move || match believed {
            Some(believed) => open_believed(&root, &hex, &believed),
            None => open_whole(&data_path(&root, &hex), size),
        });
        match opening.await.expect("an open does not panic") {
            Ok(file) => {
                if hit {
                    bump(&self.counters.hits);
                }
                let from = if hit { Served::Local } else { Served::Upstream };
                Ok(Some(self.from_file(Arc::new(file), (offset, len), from)))
            }
            // The file is gone or short: the entry is a lie, so it is dropped, but only if no fill
            // of the name runs and the name is still the file that was found (or still none): a
            // fill may have put the object again since the size was read. A read-only cache has
            // no say over the files (the holder may have evicted this one, or be publishing it),
            // so it drops nothing; the read is a miss either way.
            Err(unfit) if gone(&unfit.error) => {
                #[cfg(test)]
                self.trace_before_lost_drop();
                let _ = self.drop_if_unchanged(&name.hex, unfit.identity());
                drop(unfit);
                Ok(None)
            }
            // Out of descriptors, a failing disk: the object may be fine, so it stays.
            Err(_) => Ok(None),
        }
    }

    /// A read of a range that an entry by extents holds whole (see `extents`), as a hit is read;
    /// none if no entry does, or the file is not what the entry says (the entry is dropped, if it
    /// is still the one whose file was opened).
    #[expect(
        clippy::expect_used,
        reason = "a blocking task's panic is a bug, passed on"
    )]
    pub(super) async fn open_extent(
        self: &Arc<Self>,
        key: &str,
        name: &Name,
        range: Option<ByteRange>,
    ) -> Result<Option<ReadBody>, Error> {
        let Some((size, window, serial)) = self.extent_window(key, name, range) else {
            return Ok(None);
        };
        let path = self.extent_path(&name.hex);
        let opening = crate::blocking::work(move || open_whole(&path, size));
        match opening.await.expect("an open does not panic") {
            Ok(file) => {
                bump(&self.counters.hits);
                Ok(Some(self.from_file(Arc::new(file), window, Served::Local)))
            }
            Err(unfit) if gone(&unfit.error) => {
                #[cfg(test)]
                self.trace_before_lost_drop();
                self.drop_partial_of(&name.hex, serial);
                Ok(None)
            }
            Err(_) => Ok(None),
        }
    }

    /// What the index says of the object `hex`: the size and the tag.
    pub(super) fn believed(&self, hex: &str) -> Option<Believed> {
        let index = locked(&self.index);
        let entry = index.get(hex)?;
        Some(Believed {
            size: entry.size,
            tag: entry.tag.clone(),
        })
    }

    /// `len` bytes of `file` from `offset`, a piece at a time ([`file_piece`]), each piece read
    /// while the one before it is sent: the read of the next piece starts as a piece is handed
    /// on, so the disk and the client's socket work at once, and the first byte goes out after one
    /// piece, not after the whole object. No thread waits for the client: the read ahead is a
    /// blocking call of its own (in the work lane), whose bytes wait in memory (one piece) until
    /// they are asked for.
    fn from_file(self: &Arc<Self>, file: Arc<File>, window: (u64, u64), from: Served) -> ReadBody {
        let (offset, len) = window;
        let piece = file_piece(self.chunk());
        let start = Ahead {
            inner: Arc::clone(self),
            file,
            at: offset,
            end: offset + len,
            piece,
            reading: None,
        };
        stream::try_unfold(start, move |mut ahead| async move {
            let Some(bytes) = ahead.next().await? else {
                return Ok(None);
            };
            ahead.inner.served(from, bytes.len() as u64);
            Ok(Some((bytes, ahead)))
        })
        .boxed()
    }

    /// A read of `range` of `key` that follows the fill `pending`.
    pub(super) fn follow(
        self: &Arc<Self>,
        key: &str,
        range: Option<ByteRange>,
        pending: Pending,
    ) -> ReadBody {
        let follower = Follower {
            inner: Arc::clone(self),
            key: key.to_owned(),
            // A whole read is checked against the name of its key, should it go on from the
            // upstream: the fill's own check covers the bytes only if the fill keeps them.
            verify: range.map_or_else(|| Verify::of(&self.config.content_addressed, key), |_| None),
            range,
            live: pending.live.clone(),
            live_open: true,
            done: pending,
            verdict: None,
            first: range.map_or(0, ByteRange::offset),
            sent: range.map_or(0, ByteRange::offset),
            meta: None,
            end: None,
            tail: None,
            finished: false,
        };
        stream::unfold(follower, |mut follower| async move {
            let item = follower.next().await?;
            Some((item, follower))
        })
        .boxed()
    }
}

/// A reader of a miss whose fill runs.
struct Follower {
    inner: Arc<Inner>,
    key: String,
    /// The check of the bytes given, for a whole read of a key named by its content.
    verify: Option<Verify>,
    range: Option<ByteRange>,
    /// The end of the fill.
    done: Pending,
    /// How far the fill has written.
    live: watch::Receiver<Live>,
    /// Whether the fill can still change `live` (its task has not ended).
    live_open: bool,
    /// How the fill ended, once it has.
    verdict: Option<Result<Filled, Error>>,
    /// The offset in the object of the first byte this reader asked for.
    first: u64,
    /// The offset in the object of the next byte to give.
    sent: u64,
    /// What the upstream said of the object when the fill began, once the fill has said it.
    meta: Option<Meta>,
    /// The offset in the object where the window ends, once the size is known.
    end: Option<u64>,
    /// The rest of the read from the upstream, once the fill ended without an object.
    tail: Option<ReadBody>,
    finished: bool,
}

impl Follower {
    /// Ends the body with `error`.
    fn fail(&mut self, error: Error) -> Option<Result<Bytes, Error>> {
        self.finished = true;
        Some(Err(error))
    }

    /// Reads the rest from the upstream: the fill ended without an object (no room, every fill
    /// running, the cache directory failed), which is not the reader's error.
    fn resume(&mut self) {
        let limit = self
            .end
            .or_else(|| self.range.map(|r| r.offset().saturating_add(r.size())));
        // A read of the whole object has no length of its own: the size is read again from the
        // upstream, so that a body shorter than the object is known for what it is.
        let left = self
            .range
            .and(limit)
            .map(|limit| limit.saturating_sub(self.sent));
        // A reader that was given bytes goes on only if the upstream still has the version they
        // came from (it may have been deleted or written over, which is what ended the fill).
        let had = self.meta.clone().filter(|_| self.sent > self.first);
        let verify = self.verify.take();
        let tail = self
            .inner
            .chunked(&self.key, (self.sent, left), had, verify);
        self.tail = Some(tail);
    }

    /// The next chunk, or `None` at the end of the window.
    async fn next(&mut self) -> Option<Result<Bytes, Error>> {
        loop {
            if self.finished {
                return None;
            }
            if let Some(tail) = &mut self.tail {
                return tail.next().await;
            }
            let staged = match &*self.live.borrow_and_update() {
                Live::Starting => None,
                Live::Staging {
                    meta,
                    file,
                    written,
                } => Some((meta.clone(), Arc::clone(file), *written)),
            };
            if let (Some((meta, _, _)), None) = (&staged, self.end) {
                self.meta = Some(meta.clone());
                match window(self.range, meta.size) {
                    Ok((offset, len)) => self.end = Some(offset + len),
                    Err(error) => return self.fail(error),
                }
            }
            // The end of the window, once the fill has said the object is good (a window of no
            // bytes has nothing held back, and still waits for the verdict).
            let whole = matches!(self.verdict, Some(Ok(Filled::Kept)));
            if whole && self.end.is_some_and(|end| self.sent >= end) {
                return None;
            }
            // How far this reader may read: up to what is written and no further than the last
            // chunk of its window until the fill says the object is good, then to the end.
            let hold = self.inner.chunk();
            let ready = match (&self.verdict, &staged, self.end) {
                (None, Some((_, file, written)), Some(end)) => {
                    Some((file, (*written).min(end.saturating_sub(hold))))
                }
                (Some(Ok(Filled::Kept)), Some((_, file, _)), Some(end)) => Some((file, end)),
                _ => None,
            };
            if let Some((file, upto)) = ready
                && upto > self.sent
            {
                let len = (upto - self.sent).min(hold);
                let piece = read_piece(Arc::clone(file), self.sent, len).await;
                return match piece {
                    Ok(bytes) => {
                        self.sent += len;
                        self.inner.served(Served::Upstream, len);
                        if let Some(verify) = &mut self.verify {
                            verify.update(&bytes);
                        }
                        Some(Ok(bytes))
                    }
                    Err(error) => {
                        let text = format!("reading the staged object: {error}");
                        self.fail(Error::Other(text))
                    }
                };
            }
            match &self.verdict {
                Some(Err(error)) => {
                    let error = error.clone();
                    return self.fail(error);
                }
                // The object was written over: a reader given bytes of the old one cannot go on.
                Some(Ok(Filled::Changed)) if self.sent > self.first => {
                    return self.fail(written_over());
                }
                Some(Ok(_)) => self.resume(),
                None => {
                    tokio::select! {
                        changed = self.live.changed(), if self.live_open => {
                            self.live_open = changed.is_ok();
                        }
                        ended = &mut self.done => self.verdict = Some(ended),
                    }
                }
            }
        }
    }
}

/// A read from the upstream a chunk at a time (see [`Inner::chunked`]).
struct Chunks {
    inner: Arc<Inner>,
    key: String,
    /// The offset of the next byte.
    at: u64,
    /// The bytes still to read; `None` only until the size is known.
    left: Option<u64>,
    expect: Option<Meta>,
    /// The version the read is held to, once it has one.
    pin: Option<Meta>,
    /// The check of the bytes against the name of the key, for a read of all of the object.
    verify: Option<Verify>,
    started: bool,
    finished: bool,
}

impl Chunks {
    async fn next(&mut self) -> Option<Result<Bytes, Error>> {
        if self.finished {
            return None;
        }
        let step = self.step().await;
        self.finished = !matches!(step, Ok(Some(_)));
        step.transpose()
    }

    /// Takes the version of a read that has to have one, and sizes the window by it.
    async fn begin(&mut self) -> Result<(), Error> {
        let chunk = self.inner.chunk();
        if self.expect.is_none() && self.left.is_some_and(|left| left <= chunk) {
            return Ok(());
        }
        let meta = self.inner.upstream_head(&self.key).await?;
        tagged(&self.key, &meta)?;
        if self
            .expect
            .as_ref()
            .is_some_and(|had| !self.inner.same_version(&meta, had))
        {
            return Err(written_over());
        }
        let asked = ByteRange::new(self.at, self.left.unwrap_or(u64::MAX));
        let left = window(Some(asked), meta.size)?.1;
        if self.at == 0 && left == meta.size && self.verify.is_none() {
            self.verify = Verify::of(&self.inner.config.content_addressed, &self.key);
        }
        self.left = Some(left);
        self.pin = Some(meta);
        Ok(())
    }

    /// The check of all of the object against its name, once its bytes have all arrived: a body
    /// that does not hash is an error in place of its last chunk, counted.
    fn check(&mut self) -> Result<(), Error> {
        if self.verify.take().is_some_and(|verify| !verify.matches()) {
            self.inner.count(&Stop::Mismatch);
            return Err(not_its_name());
        }
        Ok(())
    }

    /// Whether the object is still the version the read began with: asked before the last chunk
    /// is given, so that no body of a changed object ends cleanly.
    async fn still_pinned(&self) -> Result<(), Error> {
        let Some(pinned) = &self.pin else {
            return Ok(());
        };
        let now = self.inner.upstream_head(&self.key).await?;
        if self.inner.same_version(&now, pinned) {
            return Ok(());
        }
        Err(written_over())
    }

    async fn step(&mut self) -> Result<Option<Bytes>, Error> {
        if !self.started {
            self.started = true;
            self.begin().await?;
        }
        let chunk = self.inner.chunk();
        let want = self.left.map_or(chunk, |left| left.min(chunk));
        if want == 0 {
            // An object of no bytes, or a rest of none, has its check here.
            self.check()?;
            return Ok(None);
        }
        let range = ByteRange::new(self.at, want);
        let bytes = self.inner.upstream_get_within(&self.key, range, want);
        let bytes = bytes.await?;
        let got = bytes.len() as u64;
        self.inner.served(Served::Upstream, got);
        self.at += got;
        let last = self.left.is_some_and(|left| left == got);
        if got < want && self.pin.is_some() {
            // The object is shorter than its HEAD said: not the end of a body that is whole.
            return Err(written_over());
        }
        self.left = self.left.map(|left| left - got);
        if let Some(verify) = &mut self.verify {
            verify.update(&bytes);
        }
        if last || got < want {
            self.still_pinned().await?;
            self.check()?;
            self.left = Some(0);
        }
        Ok((got > 0).then_some(bytes))
    }
}
