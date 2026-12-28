//! The read of the S3 front ([`Backend::open_read`](crate::Backend::open_read)) of a key the
//! cache does not hold: one GET of the upstream, whose answer is the reader's, given on as it
//! arrives. A whole read of a kept key copies the bytes into the cache as they pass (a tee).
//!
//! What happens before the reader's first byte is the upstream's GET and nothing else: no HEAD
//! (the answer has the size, the tag and the time), no fill to wait for, no write, sync, link or
//! lock of the directory. The front's headers are made from the answer's meta. With the read path's
//! large objects attached (module `large`), the GET is sent without asking the upstream first too:
//! only an answer over `whole_fill_limit`, of an object the cache keeps, is dropped for the
//! engine's read (after a `LOCATE`), and gives its connection, its place and its permit back
//! unused, before the engine's first cell is waited for.
//!
//! A read of the whole object by [`LocalCache::open_whole`] (the mount provider's reads of a tree's
//! L2 sidecar and list, which the provider bounds and admits itself and reads whole into memory) is
//! never the engine's, whatever its size and `whole_fill_limit`: the book of the large objects is
//! not asked, no `LOCATE` follows the answer, and the read is the GET's, copied into `obj/` as it
//! passes as any whole read that misses is, then a hit there. So such a read takes no read buffer
//! of the path, no lane of it, no cell of the engine and no place in the engine's queues, which
//! every other large read of the node (another job's tree, an artifact) shares.
//!
//! - **A hit** is read as before: the index's meta, then the file (`open_kept`). An old hit is
//!   checked once, by the cache's HEAD that gives the meta (module `revalidate`), and the read of
//!   the file is not checked again.
//! - **A whole read that misses** takes a permit of `max_concurrent_fills` (not waited for: with
//!   none free, the read only passes through, counted in `fills_skipped_busy`) and the key's place
//!   in the table of the fills, sends the GET, reserves the object's size, and gives the body to
//!   the reader while each piece is also queued for a task that writes it to a file of `.stage/`.
//!   That task makes the file too, so the reader waits for nothing of the cache's disk, not even
//!   the file's making, which a disk under load or a busy pool of blocking threads can hold for
//!   seconds; the pieces wait in the queue meanwhile. The queue holds at most `fill_chunk` bytes,
//!   whatever the size of the pieces (the first piece is always taken): a piece that finds it full
//!   drops the copy, never the reader (counted in `fills_skipped_slow`), so a slow disk costs the
//!   node the copy and the reader nothing (while the file is being made, a body larger than the
//!   queue loses its copy in the same way). The task hashes the bytes as it writes them (SHA-256
//!   for the sidecar and the scrub; MD5 when the tag has its form and the upstream's tags are
//!   MD5s), so they are read once. The copy is kept only if it is whole and checked, by a task of
//!   its own once the last byte has passed:
//!   - the body gave exactly the bytes its answer said, and then ended (a body that ends short,
//!     or runs long, is the reader's error and keeps nothing);
//!   - a key named by its content (`<prefix>l/<sha256>`) hashes to its name: the check is made when
//!     the last byte has arrived and before it is given, so a body that does not hash ends with an
//!     error, never cleanly, and nothing is kept;
//!   - a tag that has the form of an MD5 (32 hex digits: S3's `ETag` of an object put in one
//!     piece) is the MD5 of the bytes, or the copy is not kept (counted in `fills_skipped`) and the
//!     object is filled again by a fill of its own, which holds its reads to one version by HEAD
//!     (an object stored with SSE-KMS has a tag of that form that is no MD5). The reader, whose
//!     bytes are the upstream's answer, is not failed for it. An upstream whose tags of that form
//!     are not MD5s says so ([`Backend::tags_are_md5`](crate::Backend::tags_are_md5) is `false`:
//!     an S3 Express One Zone directory bucket, a proxy over one): its copy is not hashed for it,
//!     and is the object the answer named by its tag and size, as the checks above hold it, so it
//!     is kept and the object is read once;
//!   - then the steps of every fill (`settle`): the link, the index, the mark of a delete or
//!     write that came meanwhile (see `forget`), the lock of the directory.
//!
//!   One GET is one version of the object, so no HEAD holds the read to a version. A reader that
//!   goes away before the last byte drops the copy (counted in `fills_skipped_cut`); so does an
//!   error of the upstream's body. Nothing of a copy that is not kept is left: its stage file is
//!   removed and its permit, room and place in the table are given back.
//!
//!   The permit is the copy's while its reader reads, not while it is kept: it is given back when
//!   the reader's body ends, before the front gives the reader its last chunk, or, if the writer
//!   still has bytes queued then, once they are written. So a reader whose next request is a miss
//!   finds the permit of its last one free, and the permits still bound the chunks the copies
//!   hold.
//! - **A ranged read that misses** is the GET of its range alone, given on as it arrives (a range
//!   that is the whole object is copied as a whole read is). Its bytes are teed into the partial
//!   entry of the object, which holds the range once the body has ended where its answer said;
//!   then the cells around it (all of an object of at most `whole_limit` bytes) are filled off the
//!   reader's path, by identity, each byte once (`extents::front`). A ranged read whose first
//!   byte a partial entry holds is served from it. A range from the first byte that could not
//!   take the key's place keeps nothing.
//! - **A read that finds a fill of the key running** does not wait for it: it is a GET of its own,
//!   and keeps nothing.
//! - A key the cache does not keep, and every read of a read-only cache, is the upstream's GET
//!   given on as it is.
//! - Every read that is all of a key named by its content is checked against its name, whether it
//!   is copied or only given on (no permit, a fill running, a read-only cache, a key the cache does
//!   not keep): its last piece is given only once the whole has hashed to the name, and a body that
//!   does not ends with an error in its place, counted as a fill whose bytes do not hash
//!   (`hash_mismatch`). A range that is not all of the object cannot be checked so, and is given on
//!   as it comes.
//!
//! Every body is given in pieces of at most `fill_chunk` bytes, and a body whose first piece is an
//! error is the error of the call (see `eager`).

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use bytes::Bytes;
use futures::{StreamExt as _, stream};
use md5::Md5;
use sha2::{Digest as _, Sha256};
use tokio::sync::{OwnedSemaphorePermit, mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::{Backend as _, ByteRange, Error, Meta, Opened, ReadBody, Span, Window};

use super::extents::RangeTee;
use super::fill::{Ended, Filled, Flight, Launch, Reserved, Staged, Stop, not_its_name, tagged};
use super::layout::{Name, Origin, Sidecar};
use super::metrics::{add, bump};
use super::stream::{Verify, eager};
use super::{Inner, LocalCache, locked, refuse_reserved};

/// Whether a read that misses may be the engine's (module `large`): the S3 front's reads may, a
/// read by [`LocalCache::open_whole`] may not (module docs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Route {
    /// An object over `whole_fill_limit` is read by the engine, as the S3 front reads it.
    Engine,
    /// The object is read whole through `obj/`, whatever its size.
    Whole,
}

/// Why a copy's writer ends when the cache no longer owns its directory.
const LOCK_LOST: &str = "the cache lost the lock of its directory";

/// How the copy of a read ended, as the task that keeps it is told.
enum Outcome {
    /// The bytes are all in the queue of the writer, and checked.
    Whole(Box<Copied>),
    /// The copy is not kept, for this reason.
    Stopped(Stop),
    /// The copy is not kept, and nothing went wrong (no room, a tag that cannot tell versions
    /// apart): counted in `fills_skipped` where it was decided.
    Skipped,
    /// The read was a range of the object, not all of it: no copy, and the place is given back
    /// (the range is kept in a partial entry, see `extents::front`).
    Released,
}

/// The way to the task that keeps a copy, and the fill permit (`max_concurrent_fills`) the copy
/// holds while its reader reads. The permit is given back when the outcome is sent, which for a
/// whole copy is when the reader's body ends, before the front gives the reader its last chunk
/// (the answer holds its last chunk until the body has ended): a lane whose next request is a
/// miss finds the permit of its last one free. The keeping of the copy (the link, the index)
/// holds none; only a copy whose writer still has bytes queued keeps the permit until they are
/// written, so the permits still bound the chunks the copies hold in memory.
pub(super) struct End {
    sender: oneshot::Sender<Outcome>,
    permit: OwnedSemaphorePermit,
}

impl End {
    /// Gives the permit back and sends `outcome`.
    fn send(self, outcome: Outcome) {
        drop(self.permit);
        let _ = self.sender.send(outcome);
    }
}

/// A whole, checked copy, handed to the task that keeps it.
struct Copied {
    writer: Writer,
    reservation: Reserved,
    meta: Meta,
    generation: u64,
    /// The fill permit, while the writer has bytes still to write (see [`End`]).
    permit: Option<OwnedSemaphorePermit>,
}

/// The copy of a read that is being made.
struct Copy {
    writer: Writer,
    reservation: Reserved,
    meta: Meta,
    generation: u64,
    /// The way to the task that keeps the copy. Dropped unsent (the reader went away), the task
    /// takes the copy as cut, and the permit is given back with it.
    end: End,
}

impl Copy {
    fn stop(self, stop: Stop) {
        self.end.send(Outcome::Stopped(stop));
    }

    /// Hands the whole copy on, to be checked and kept. The fill permit is given back now, unless
    /// the writer has bytes still queued: then once they are written (see [`End`]).
    fn complete(self) {
        let End { sender, permit } = self.end;
        let permit = self.writer.behind().then_some(permit);
        let copied = Copied {
            writer: self.writer,
            reservation: self.reservation,
            meta: self.meta,
            generation: self.generation,
            permit,
        };
        let _ = sender.send(Outcome::Whole(Box::new(copied)));
    }
}

/// What the writer of a copy made: the stage file, and the hex SHA-256 of its bytes and their hex
/// MD5 (if it was asked for), worked out as they were written.
struct Written {
    staged: Staged,
    sha256: String,
    md5: Option<String>,
}

/// The task that writes the pieces of a copy to its stage file and hashes them as it writes them
/// (the bytes are read once), and the way to it. At most `limit` bytes wait in its queue,
/// whatever the size of the pieces; the first piece is always taken.
struct Writer {
    pieces: Option<mpsc::UnboundedSender<Bytes>>,
    queued: Arc<AtomicU64>,
    limit: u64,
    /// Aborted if the copy is dropped before it is finished, which removes the stage file.
    task: Option<JoinHandle<io::Result<Written>>>,
}

/// Why a piece was not queued.
enum Refused {
    /// The queue was full: the disk fell behind.
    Full,
    /// The task ended: its file could not be made, a write failed, or the cache lost its
    /// directory.
    Ended,
}

impl Writer {
    /// Starts the task, which first makes the stage file of a copy made while the cache owns its
    /// directory as of `generation`: the pieces sent meanwhile wait in the queue.
    fn start(inner: &Arc<Inner>, md5: bool, generation: u64) -> Self {
        let (pieces, mut queue) = mpsc::unbounded_channel::<Bytes>();
        let queued = Arc::new(AtomicU64::new(0));
        let limit = inner.config.fill_chunk.max(1);
        let (inner, counted) = (Arc::clone(inner), Arc::clone(&queued));
        let task = tokio::spawn(async move {
            if !inner.owns(generation) {
                return Err(io::Error::other(LOCK_LOST));
            }
            // Made on a task of its own, which an abort of this one (the copy dropped while the
            // disk makes the file) does not cut half way: the file of a copy dropped meanwhile is
            // removed with its `Staged`, never left in the stage directory uncounted.
            let making = Arc::clone(&inner);
            let made = tokio::spawn(async move { Staged::create(&making).await });
            let mut staged = made.await.map_err(io::Error::other)??;
            let (mut sha256, mut md5) = (Sha256::new(), md5.then(<Md5 as md5::Digest>::new));
            while let Some(piece) = queue.recv().await {
                if !inner.owns(generation) {
                    return Err(io::Error::other(LOCK_LOST));
                }
                let written = inner.disk.write_stage(&mut staged.file, &piece).await;
                let _ = counted.fetch_sub(piece.len() as u64, Ordering::SeqCst);
                written?;
                sha256.update(&piece);
                if let Some(md5) = &mut md5 {
                    md5::Digest::update(md5, &piece);
                }
            }
            let md5 = md5.map(|md5| hex::encode(md5::Digest::finalize(md5)));
            let sha256 = hex::encode(sha256.finalize());
            Ok(Written {
                staged,
                sha256,
                md5,
            })
        });
        Self {
            pieces: Some(pieces),
            queued,
            limit,
            task: Some(task),
        }
    }

    /// Queues a piece without waiting.
    fn send(&self, piece: Bytes) -> Result<(), Refused> {
        let size = piece.len() as u64;
        let before = self.queued.fetch_add(size, Ordering::SeqCst);
        if before != 0 && before + size > self.limit {
            let _ = self.queued.fetch_sub(size, Ordering::SeqCst);
            return Err(Refused::Full);
        }
        let pieces = self.pieces.as_ref().ok_or(Refused::Ended)?;
        pieces.send(piece).map_err(|_| {
            let _ = self.queued.fetch_sub(size, Ordering::SeqCst);
            Refused::Ended
        })
    }

    /// Whether bytes queued are not written yet.
    fn behind(&self) -> bool {
        self.queued.load(Ordering::SeqCst) != 0
    }

    /// Waits for the task to write and hash what was queued.
    async fn finish(&mut self) -> io::Result<Written> {
        drop(self.pieces.take());
        let task = self
            .task
            .take()
            .ok_or_else(|| io::Error::other("finished already"))?;
        task.await.map_err(io::Error::other)?
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

/// Says on the log that the upstream refused a read of `key`: the store's own answer (its code
/// first) is what tells an operator whether the upstream does not know this node's key.
fn denied(key: &str, error: &Error) {
    if let Error::Denied(said) = error {
        tracing::warn!("tierstore: the upstream refused the read of {key}: {said}");
    }
}

/// Whether `tag` has the form of an MD5: S3's `ETag` of an object put in one piece.
fn md5_shaped(tag: &str) -> bool {
    tag.len() == 32 && tag.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// A body of the upstream on its way to the reader.
struct Read {
    inner: Arc<Inner>,
    body: ReadBody,
    /// The bytes of the window the answer said, still to come.
    left: u64,
    /// What is left of the last piece, given in pieces of at most `fill_chunk` bytes.
    rest: Bytes,
    /// The check of the bytes against the name, for a read of all of a key named by its content.
    verify: Option<Verify>,
    copy: Option<Copy>,
    /// The place a read from the start of the object took in case it was all of it, given back
    /// once the range has all arrived.
    release: Option<End>,
    /// The copy of a range into the partial entry of its object.
    range: Option<RangeTee>,
    done: bool,
}

impl Read {
    fn new(inner: &Arc<Inner>, body: ReadBody, left: u64) -> Self {
        Self {
            inner: Arc::clone(inner),
            body,
            left,
            rest: Bytes::new(),
            verify: None,
            copy: None,
            release: None,
            range: None,
            done: false,
        }
    }

    fn into_body(self) -> ReadBody {
        stream::unfold(self, |mut read| async move {
            let item = read.next().await?;
            Some((item, read))
        })
        .boxed()
    }

    /// Drops the copy, for `stop`.
    fn stop(&mut self, stop: Stop) {
        if let Some(copy) = self.copy.take() {
            copy.stop(stop);
        }
    }

    /// Ends the body with `error`, dropping the copy for `stop`. A body with no copy that does not
    /// hash to its name is counted here: with one, the copy's end counts it.
    fn fail(&mut self, stop: Stop, error: Error) -> Option<Result<Bytes, Error>> {
        if self.copy.is_none() && matches!(stop, Stop::Mismatch) {
            self.inner.count(&stop);
        }
        self.stop(stop);
        self.range = None;
        self.done = true;
        self.rest = Bytes::new();
        Some(Err(error))
    }

    async fn next(&mut self) -> Option<Result<Bytes, Error>> {
        loop {
            if !self.rest.is_empty() {
                let chunk =
                    usize::try_from(self.inner.config.fill_chunk.max(1)).unwrap_or(usize::MAX);
                let piece = self.rest.split_to(self.rest.len().min(chunk));
                add(
                    &self.inner.counters.bytes_served_upstream,
                    piece.len() as u64,
                );
                return Some(Ok(piece));
            }
            if self.done {
                return None;
            }
            match self.body.next().await {
                Some(Ok(piece)) => {
                    if let Err((stop, error)) = self.take(&piece) {
                        return self.fail(stop, error);
                    }
                    self.rest = piece;
                }
                Some(Err(error)) => return self.fail(Stop::Upstream(error.clone()), error),
                None if self.left > 0 => {
                    let text = "the upstream's body ended before the length its answer said";
                    return self.fail(Stop::Short, Error::Unavailable(text.to_owned()));
                }
                None => {
                    if let Err((stop, error)) = self.check() {
                        return self.fail(stop, error);
                    }
                    // The body ended where its answer said: the copy is whole.
                    if let Some(copy) = self.copy.take() {
                        copy.complete();
                    }
                    if let Some(range) = self.range.take() {
                        range.complete();
                    }
                    self.done = true;
                }
            }
        }
    }

    /// Takes a piece of the upstream's body: counts it, hashes it and queues it for the copy. The
    /// piece that completes the window is checked before it is given.
    fn take(&mut self, piece: &Bytes) -> Result<(), (Stop, Error)> {
        let len = piece.len() as u64;
        add(&self.inner.counters.upstream_bytes_read, len);
        if len > self.left {
            let text = "the upstream gave more bytes than its answer said";
            return Err((Stop::Short, Error::Unavailable(text.to_owned())));
        }
        self.left -= len;
        if let Some(verify) = &mut self.verify {
            verify.update(piece);
        }
        let refused = self.copy.as_ref().and_then(|copy| {
            let why = copy.writer.send(piece.clone()).err()?;
            Some(match why {
                Refused::Full => Stop::Slow,
                Refused::Ended if self.inner.owns(copy.generation) => Stop::Local,
                Refused::Ended => Stop::Lost,
            })
        });
        if let Some(stop) = refused {
            self.stop(stop);
        }
        // A range whose disk fell behind drops its copy, never the reader.
        if self
            .range
            .as_ref()
            .is_some_and(|range| !range.send(piece.clone()))
        {
            self.range = None;
            bump(&self.inner.counters.fills_skipped);
            bump(&self.inner.counters.fills_skipped_slow);
        }
        if self.left == 0 {
            self.check()?;
        }
        Ok(())
    }

    /// The end of the window, once: checks the hash of a key named by its content, and gives
    /// back the place a range from the start took. The copies are handed on when the body ends,
    /// so that a body that runs past its length is not kept.
    fn check(&mut self) -> Result<(), (Stop, Error)> {
        if let Some(end) = self.release.take() {
            end.send(Outcome::Released);
        }
        if self.verify.take().is_some_and(|verify| !verify.matches()) {
            return Err((Stop::Mismatch, not_its_name()));
        }
        Ok(())
    }
}

impl LocalCache {
    /// The cache's [`Backend::open_read`](crate::Backend::open_read): see the module.
    pub(super) async fn open_through(
        &self,
        key: &str,
        span: Option<Span>,
    ) -> Result<Opened, Error> {
        if let Some(opened) = self.inner.open_large(key, span).await? {
            return Ok(opened);
        }
        self.open_routed(key, span, Route::Engine).await
    }

    /// A read of the whole object `key` that is never the engine's, however large it is: the
    /// GET of the upstream, copied into `obj/` as it passes, or the hit there (module docs). For a
    /// caller that bounds the object's size itself and reads it whole: the mount provider's reads
    /// of a tree's sidecar and list, which share nothing of the large objects' path with the reads
    /// of other trees.
    ///
    /// # Errors
    /// As [`Backend::open_read`](crate::Backend::open_read)'s.
    pub(in crate::server) async fn open_whole(&self, key: &str) -> Result<Opened, Error> {
        self.open_routed(key, None, Route::Whole).await
    }

    /// The read of `span` of `key` through `obj/`, a miss of it the engine's only by `route`.
    async fn open_routed(
        &self,
        key: &str,
        span: Option<Span>,
        route: Route,
    ) -> Result<Opened, Error> {
        let inner = &self.inner;
        refuse_reserved(key)?;
        let Some(name) = inner.served_name(key) else {
            return inner.passed(key, span, None, route).await;
        };
        // A range whose first byte a partial entry holds is served from it (`extents::front`).
        if let Some(span) = span
            && let Some(opened) = inner.open_partial(key, &name, span).await?
        {
            return Ok(opened);
        }
        // A whole object is read as a hit is; so is a whole read of a key with a partial entry,
        // which a range that misses is not: it tees into the entry.
        if inner.holds_entry(&name, span.is_none()) {
            return self.open_hit(key, span).await;
        }
        // One miss for each read of a kept key that the cache does not hold, counted before any
        // call to the upstream, whatever comes of the read.
        bump(&inner.counters.misses);
        if !inner.read_write() {
            return inner.passed(key, span, None, route).await;
        }
        match span {
            None => inner.tee(key, &name, route).await,
            Some(_) => inner.passed(key, span, Some(name), route).await,
        }
    }

    /// A front GET of a key the cache holds: its HEAD ([`Backend::head`](crate::Backend::head),
    /// which checks an old hit against the upstream, module `revalidate`) gives the size the
    /// window is cut from, and the read after it is not checked again, so that a hit costs one
    /// check also where every hit is due (`revalidate_after = "0s"`).
    async fn open_hit(&self, key: &str, span: Option<Span>) -> Result<Opened, Error> {
        let meta = self.head(key).await?;
        let window = Window::of(span, meta.size);
        let body = match window {
            Window::Whole => self.read_kept(key, None, false).await?,
            Window::Part(range) => self.read_kept(key, Some(range), false).await?,
            Window::Unsatisfiable => stream::empty().boxed(),
        };
        Ok(Opened { meta, window, body })
    }

    /// The cache's [`Backend::get_stream`](crate::Backend::get_stream): `check` says whether an
    /// old hit is checked against the upstream first, which a caller that has just checked it with
    /// a HEAD does not ask for.
    pub(super) async fn read_kept(
        &self,
        key: &str,
        range: Option<ByteRange>,
        check: bool,
    ) -> Result<ReadBody, Error> {
        refuse_reserved(key)?;
        let inner = &self.inner;
        let passed = |range: Option<ByteRange>| {
            let offset = range.map_or(0, ByteRange::offset);
            eager(inner.chunked(key, (offset, range.map(ByteRange::size)), None, None))
        };
        let Some(name) = inner.served_name(key) else {
            return passed(range).await;
        };
        // An old hit is checked first, unless the caller has just checked it. An entry that is
        // not the upstream's any more is dropped by the check, and the read below is a miss.
        if check {
            drop(inner.revalidate(key, &name).await);
        }
        if let Some(body) = inner.open_kept(key, &name, range, true).await? {
            return Ok(body);
        }
        // A read of a kept key that the cache does not serve is one miss, counted here, before
        // any call to the upstream, whatever comes of the read.
        bump(&inner.counters.misses);
        if !inner.read_write() {
            // A read-only cache fills nothing: the miss goes straight to the upstream.
            return passed(range).await;
        }
        if let Some(wanted) = range {
            let meta = inner.upstream_head(key).await?;
            if meta.size > inner.config.whole_limit {
                return passed(Some(wanted)).await;
            }
        }
        match inner.join_or_start(key, &name) {
            Ok(pending) => eager(inner.follow(key, range, pending)).await,
            Err(Filled::Kept) => match inner.open_kept(key, &name, range, false).await? {
                Some(body) => Ok(body),
                None => passed(range).await,
            },
            Err(Filled::Skipped | Filled::Changed) => passed(range).await,
        }
    }
}

impl Inner {
    /// Whether the index holds the object, or, if `partial`, ranges of it (an entry by extents).
    fn holds_entry(&self, name: &Name, partial: bool) -> bool {
        let index = locked(&self.index);
        index.get(&name.hex).is_some() || (partial && index.partials.get(&name.hex).is_some())
    }

    /// The upstream's GET of `span` of `key`, given on; with `then`, the name of a kept key whose
    /// range misses, teed into the partial entry of its object (`extents::front`). A range from
    /// the first byte takes the key's place first: if it is all of the object, it is copied as it
    /// passes as a whole read is (see the module). An answer over `whole_fill_limit` is left for
    /// the engine's read only by [`Route::Engine`].
    async fn passed(
        self: &Arc<Self>,
        key: &str,
        span: Option<Span>,
        then: Option<Name>,
        route: Route,
    ) -> Result<Opened, Error> {
        let from_start = matches!(span, Some(Span::From { first: 0, .. }));
        // The writes through the cache before the GET: one after it may be of a version the
        // answer is not, and the range is then not kept.
        let seen = self.forgets();
        let claimed = match &then {
            Some(name) if from_start => self.claim(key, name),
            _ => None,
        };
        let Some(end) = claimed else {
            let opened = self.upstream_open(key, span).await;
            let opened = opened.inspect_err(|error| denied(key, error))?;
            // The answer says the object is large: it is let go before the engine's read.
            if let Some(routed) = self.routed(route, key, opened.meta.size).await {
                drop(opened);
                return routed.read(key, span).await;
            }
            // A range from the start that could not take the place (no permit, a fill running)
            // keeps nothing.
            let then = then.filter(|_| !from_start).map(|name| (name, seen));
            return self.passed_on(key, opened, None, then).await;
        };
        let generation = self.generation();
        let opened = match self.upstream_open(key, span).await {
            Ok(opened) => opened,
            Err(error) => {
                denied(key, &error);
                end.send(Outcome::Stopped(Stop::Upstream(error.clone())));
                return Err(error);
            }
        };
        if let Some(routed) = self.routed(route, key, opened.meta.size).await {
            drop(opened);
            end.send(Outcome::Released);
            return routed.read(key, span).await;
        }
        let Opened { meta, window, .. } = &opened;
        let all = matches!(window, Window::Part(range) if range.size() == meta.size);
        if all {
            return self.copied(key, opened, (end, generation)).await;
        }
        let then = then.map(|name| (name, seen));
        self.passed_on(key, opened, Some(end), then).await
    }

    /// `opened`, the answer of `key`, given on; `release`, the place to give back once the window
    /// has arrived; with `partial`, the name of a kept key whose range is teed into the partial
    /// entry of its object, and the count of writes through the cache before its GET was sent. All
    /// of a key named by its content is checked against its name.
    pub(super) async fn passed_on(
        self: &Arc<Self>,
        key: &str,
        opened: Opened,
        release: Option<End>,
        partial: Option<(Name, u64)>,
    ) -> Result<Opened, Error> {
        let Opened { meta, window, body } = opened;
        let mut read = Read::new(self, body, window.bytes(meta.size));
        let all = match &window {
            Window::Whole => true,
            Window::Part(range) => range.offset() == 0 && range.size() == meta.size,
            Window::Unsatisfiable => false,
        };
        if all {
            read.verify = Verify::of(&self.config.content_addressed, key);
        }
        read.release = release;
        if let (Some((name, seen)), Window::Part(range)) = (partial, &window) {
            read.range = self.begin_range(key, &name, (&meta, seen), *range);
        }
        let body = eager(read.into_body()).await?;
        Ok(Opened { meta, window, body })
    }

    /// A whole read of a kept key that misses: the upstream's GET, given on and copied into the
    /// cache as it passes (or the engine's read of a large object, by [`Route::Engine`]).
    async fn tee(self: &Arc<Self>, key: &str, name: &Name, route: Route) -> Result<Opened, Error> {
        let Some(end) = self.claim(key, name) else {
            return self.passed(key, None, None, route).await;
        };
        // The copy is of the directory the cache owns as the GET is sent; its writer makes its
        // stage file off the reader's way (see the module).
        let generation = self.generation();
        match self.upstream_open(key, None).await {
            Ok(opened) => match self.routed(route, key, opened.meta.size).await {
                None => self.copied(key, opened, (end, generation)).await,
                // The answer says the object is large: the engine's read (or its error), and no
                // copy here. The answer, its connection and the place are let go first: the
                // engine's first cell may be long in coming.
                Some(routed) => {
                    drop(opened);
                    end.send(Outcome::Released);
                    routed.read(key, None).await
                }
            },
            Err(error) => {
                denied(key, &error);
                end.send(Outcome::Stopped(Stop::Upstream(error.clone())));
                Err(error)
            }
        }
    }

    /// The engine's read of `key`, whose GET answered that it has `size` bytes, if `route` lets a
    /// read be the engine's and the engine takes it ([`Self::locate_answered`]); none if not, and
    /// the read goes on with the GET's answer.
    async fn routed(&self, route: Route, key: &str, size: u64) -> Option<super::large::Routed> {
        match route {
            Route::Engine => self.locate_answered(key, size).await,
            Route::Whole => None,
        }
    }

    /// The upstream's answer `opened`, of the whole object, given on and copied into the cache as
    /// it passes; `copy` is the way to the task that keeps the copy and the generation of the lock
    /// it is made under.
    async fn copied(
        self: &Arc<Self>,
        key: &str,
        opened: Opened,
        copy: (End, u64),
    ) -> Result<Opened, Error> {
        let Opened { meta, window, body } = opened;
        let mut read = Read::new(self, body, window.bytes(meta.size));
        read.verify = Verify::of(&self.config.content_addressed, key);
        read.copy = self.begin_copy(key, &meta, copy);
        let body = eager(read.into_body()).await?;
        Ok(Opened { meta, window, body })
    }

    /// Takes the place of the fill of `name` and a permit for it, and starts the task that keeps
    /// the copy it is then sent; none if the cache holds the object, a fill of it runs, or no
    /// permit is free (counted). The permit goes with the way to that task (see [`End`]).
    fn claim(self: &Arc<Self>, key: &str, name: &Name) -> Option<End> {
        let (launch, permit) = {
            let mut flights = locked(&self.flights);
            // An object put in the index since the reader missed is copied again: its link finds
            // the name taken, which costs a GET and changes nothing.
            if flights.contains_key(&name.hex) {
                return None;
            }
            let permit = self.foreground_permit().ok()?;
            let (mut pending, launch) = self.place(key, name);
            pending.streamed = true;
            let _ = flights.insert(name.hex.clone(), pending);
            (launch, permit)
        };
        let (sender, ended) = oneshot::channel();
        self.keep_later(launch, ended);
        Some(End { sender, permit })
    }

    /// Runs the task that waits for the copy and keeps it: it holds the place in the table of the
    /// fills until the copy is kept or dropped, and is what the readers that wait for the fill
    /// (the core's requests) wait for. The permit is not its own: it goes with the copy (see
    /// [`End`]).
    fn keep_later(self: &Arc<Self>, launch: Launch, ended: oneshot::Receiver<Outcome>) {
        // Nobody follows the progress of a copy: `live` is dropped.
        let Launch {
            key, name, sender, ..
        } = launch;
        let inner = Arc::clone(self);
        let flight = Flight {
            inner: Arc::clone(self),
            hex: name.hex.clone(),
            _gate: None,
        };
        let task = tokio::spawn(async move {
            let outcome = ended.await.unwrap_or(Outcome::Stopped(Stop::Cut));
            let (kept, refill) = inner.keep_copy(&key, &name, outcome).await;
            if let Err(stop) = &kept {
                inner.count(stop);
            }
            // The place is given back first: the fill below takes its own, and a permit.
            drop(flight);
            if refill {
                inner.fill_whole(&key, &name);
            }
            kept
        });
        // The receiver is in the place that is in the table: it is there.
        let _ = sender.send(task);
    }

    /// Starts the copy of a read whose answer said `meta`: the room, and the writer that makes the
    /// stage file and writes it. None, with the reason sent on `end`, if the copy cannot be made.
    fn begin_copy(
        self: &Arc<Self>,
        key: &str,
        meta: &Meta,
        (end, generation): (End, u64),
    ) -> Option<Copy> {
        let refused = |end: End, outcome| {
            end.send(outcome);
            None
        };
        if tagged(key, meta).is_err() {
            // A tag is what tells one version from another: an object with none is not kept.
            bump(&self.counters.fills_skipped);
            return refused(end, Outcome::Skipped);
        }
        let Some(reservation) = self.reserve(meta.size) else {
            bump(&self.counters.fills_skipped);
            return refused(end, Outcome::Skipped);
        };
        // An MD5 is worked out only where the tag can be one: the upstream's tags of that form are.
        let md5 = md5_shaped(&meta.tag) && self.upstream.tags_are_md5();
        Some(Copy {
            writer: Writer::start(self, md5, generation),
            reservation,
            meta: meta.clone(),
            generation,
            end,
        })
    }

    /// Keeps the copy `outcome` hands on, as a fill keeps what it read; and whether the object is
    /// to be filled again by a fill of its own (`fill_whole`): a copy whose MD5 is not the tag
    /// that has its form is not kept, and the object, whose tag may be no MD5 at all (S3 with
    /// SSE-KMS), is read again the way a fill holds a read to one version. A copy from an upstream
    /// whose tags are not MD5s has no MD5 to compare (see `begin_copy`).
    async fn keep_copy(
        self: &Arc<Self>,
        key: &str,
        name: &Name,
        outcome: Outcome,
    ) -> (Ended, bool) {
        let copied = match outcome {
            Outcome::Whole(copied) => copied,
            Outcome::Stopped(stop) => return (Err(stop), false),
            Outcome::Skipped => return (Ok(Filled::Skipped), false),
            Outcome::Released => return (Ok(Filled::Skipped), false),
        };
        let Copied {
            mut writer,
            reservation,
            meta,
            generation,
            permit,
        } = *copied;
        let lost = || {
            if self.owns(generation) {
                Stop::Local
            } else {
                Stop::Lost
            }
        };
        let written = writer.finish().await;
        // The bytes are written (or the writer failed): the copy holds no chunk any more.
        drop(permit);
        let Ok(Written {
            mut staged,
            sha256,
            md5,
        }) = written
        else {
            return (Err(lost()), false);
        };
        if staged.finish().await.is_err() {
            return (Err(lost()), false);
        }
        if md5.is_some_and(|md5| md5 != meta.tag) {
            bump(&self.counters.fills_skipped);
            return (Ok(Filled::Skipped), true);
        }
        let sidecar = Sidecar {
            key: key.to_owned(),
            size: meta.size,
            sha256,
            tag: meta.tag,
            modified: meta.modified,
            origin: Origin::Object,
        };
        let kept = self
            .settle(&staged, name, &sidecar, generation, reservation)
            .await;
        (kept, false)
    }

    /// Starts the fill of the whole object of `key` on a task of its own, after a copy whose MD5
    /// is not its tag, unless the cache holds it (a busy pool is counted, see `join_or_start`).
    fn fill_whole(self: &Arc<Self>, key: &str, name: &Name) {
        // The copy's place was given back just before: a fill that took it since is joined, and
        // one in the index is not started again (`join_or_start`). The copy was kept only while
        // the cache owned its directory, and a fill that finds the lock lost makes no file.
        drop(self.join_or_start(key, name));
    }
}

#[cfg(test)]
#[path = "tee_tests.rs"]
mod tests;
