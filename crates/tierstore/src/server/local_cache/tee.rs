//! The read of the S3 front ([`Backend::open_read`](crate::Backend::open_read)) of a key the
//! cache does not hold: one GET of the upstream, whose answer is the reader's, given on as it
//! arrives. A whole read of a kept key copies the bytes into the cache as they pass (a tee).
//!
//! What happens before the reader's first byte is the upstream's GET and nothing else: no HEAD
//! (the answer has the size, the tag and the time), no fill to wait for, no write, sync, link or
//! lock of the directory. The front's headers are made from the answer's meta.
//!
//! - **A hit** is read as before: the index's meta, then the file (`open_kept`).
//! - **A whole read that misses** takes a permit of `max_concurrent_fills` (not waited for: with
//!   none free, the read only passes through, counted in `fills_skipped_busy`) and the key's place
//!   in the table of the fills, sends the GET, reserves the object's size, and gives the body to
//!   the reader while each piece is also queued for a task that writes it to a file of `.stage/`.
//!   The queue holds at most `fill_chunk` bytes: a piece that finds it full drops the copy, never
//!   the reader (counted in `fills_skipped_slow`), so a slow disk costs the node the copy and the
//!   reader nothing. The copy is kept only if it is whole and checked, by a task of its own once
//!   the last byte has passed:
//!   - the body gave exactly the bytes its answer said, and then ended (a body that ends short,
//!     or runs long, is the reader's error and keeps nothing);
//!   - a key named by its content (`cas/l/<sha256>`) hashes to its name: the check is made when the
//!     last byte has arrived and before it is given, so a body that does not hash ends with an
//!     error, never cleanly, and nothing is kept;
//!   - a tag that has the form of an MD5 (32 hex digits: S3's `ETag` of an object put in one
//!     piece) is the MD5 of the bytes, or the copy is not kept (counted as `hash_mismatch`; the
//!     reader, whose bytes are the upstream's answer, is not failed for it). The file is hashed
//!     (its SHA-256 for the sidecar and the scrub, and that MD5) by the task, from the disk, so
//!     only a key named by its content is hashed on the reader's way;
//!   - then the steps of every fill (`settle`): the link, the index, the mark of a delete or
//!     write that came meanwhile (see `forget`), the lock of the directory.
//!
//!   One GET is one version of the object, so no HEAD holds the read to a version. A reader that
//!   goes away before the last byte drops the copy (counted in `fills_skipped_cut`); so does an
//!   error of the upstream's body. Nothing of a copy that is not kept is left: its stage file is
//!   removed and its permit, room and place in the table are given back.
//! - **A ranged read that misses** is the GET of its range alone, given on as it arrives (a range
//!   that is the whole object is copied as a whole read is). When the
//!   upstream has given the last byte of the range, a fill of the whole object starts on its own
//!   task (the fill of `fill`, off the reader's path) if the object is at most `whole_limit` bytes
//!   and a permit is free; else nothing is kept. A range of a larger object keeps nothing, as
//!   before.
//! - **A read that finds a fill of the key running** does not wait for it: it is a GET of its own,
//!   and keeps nothing.
//! - A key the cache does not keep, and every read of a read-only cache, is the upstream's GET
//!   given on as it is.
//!
//! Every body is given in pieces of at most `fill_chunk` bytes, and a body whose first piece is an
//! error is the error of the call (see `eager`).

use std::io::{self, Read as _};
use std::path::Path;
use std::sync::Arc;

use bytes::Bytes;
use futures::{StreamExt as _, stream};
use md5::Md5;
use sha2::{Digest as _, Sha256};
use tokio::sync::{OwnedSemaphorePermit, oneshot};

use crate::{Error, Meta, Opened, ReadBody, Span, Window};

use super::fill::{Class, Ended, Filled, Flight, Launch, Plan, Reserved, Staged, Stop, tagged};
use super::keep::Writer;
use super::layout::{Name, Origin, Sidecar};
use super::metrics::{SkippedKeep, add, bump};
use super::stream::eager;
use super::{Inner, LocalCache, locked, refuse_reserved};

/// How the copy of a read ended, as the task that keeps it is told.
enum Outcome {
    /// The bytes are all in the queue of the writer, and checked.
    Whole(Box<Copied>),
    /// The copy is not kept, for this reason.
    Stopped(Stop),
    /// The copy is not kept, and nothing went wrong (no room, a tag that cannot tell versions
    /// apart): counted in `fills_skipped` where it was decided.
    Skipped,
}

/// A whole, checked copy, handed to the task that keeps it.
struct Copied {
    writer: Writer,
    reservation: Reserved,
    meta: Meta,
    generation: u64,
}

/// The copy of a read that is being made.
struct Copy {
    writer: Writer,
    reservation: Reserved,
    meta: Meta,
    generation: u64,
    /// The way to the task that keeps the copy. Dropped unsent (the reader went away), the task
    /// takes the copy as cut.
    end: oneshot::Sender<Outcome>,
}

impl Copy {
    fn stop(self, stop: Stop) {
        let _ = self.end.send(Outcome::Stopped(stop));
    }

    /// Hands the whole copy on, to be checked and kept.
    fn complete(self) {
        let copied = Copied {
            writer: self.writer,
            reservation: self.reservation,
            meta: self.meta,
            generation: self.generation,
        };
        let _ = self.end.send(Outcome::Whole(Box::new(copied)));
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
    /// The SHA-256 of the bytes so far, for a key named by its content.
    hasher: Option<Sha256>,
    /// The SHA-256 the bytes must have, for a key named by its content.
    wanted: Option<String>,
    copy: Option<Copy>,
    /// The key and name of the object to fill whole once the range has all arrived.
    then: Option<(String, Name)>,
    done: bool,
}

impl Read {
    fn new(inner: &Arc<Inner>, body: ReadBody, left: u64) -> Self {
        Self {
            inner: Arc::clone(inner),
            body,
            left,
            rest: Bytes::new(),
            hasher: None,
            wanted: None,
            copy: None,
            then: None,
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

    /// Ends the body with `error`, dropping the copy for `stop`.
    fn fail(&mut self, stop: Stop, error: Error) -> Option<Result<Bytes, Error>> {
        self.stop(stop);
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
        if let Some(hasher) = &mut self.hasher {
            hasher.update(piece);
        }
        let refused = self.copy.as_ref().and_then(|copy| {
            let why = copy.writer.send(piece.clone()).err()?;
            Some(match why {
                SkippedKeep::Slow => Stop::Slow,
                _ if self.inner.owns(copy.generation) => Stop::Local,
                _ => Stop::Lost,
            })
        });
        if let Some(stop) = refused {
            self.stop(stop);
        }
        if self.left == 0 {
            self.check()?;
        }
        Ok(())
    }

    /// The end of the window, once: checks the hash of a key named by its content, and starts the
    /// whole fill a range asks for. The copy is handed on when the body ends, so that a body that
    /// runs past its length is not kept.
    fn check(&mut self) -> Result<(), (Stop, Error)> {
        if let Some((key, name)) = self.then.take() {
            self.inner.fill_whole(&key, &name);
        }
        let Some(hasher) = self.hasher.take() else {
            return Ok(());
        };
        let sha256 = hex::encode(hasher.finalize());
        if self.wanted.as_ref().is_some_and(|wanted| *wanted != sha256) {
            let text = "the upstream's bytes do not hash to the name of the object";
            return Err((Stop::Mismatch, Error::Unavailable(text.to_owned())));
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
        let inner = &self.inner;
        if let Some(opened) = inner.open_large(key, span).await? {
            return Ok(opened);
        }
        refuse_reserved(key)?;
        let Some(name) = inner.served_name(key) else {
            return inner.passed(key, span, None).await;
        };
        if inner.holds(&name) {
            return crate::backend::open_by_head(self, key, span).await;
        }
        // One miss for each read of a kept key that the cache does not hold, counted before any
        // call to the upstream, whatever comes of the read.
        bump(&inner.counters.misses);
        if !inner.read_write() {
            return inner.passed(key, span, None).await;
        }
        match span {
            None => inner.tee(key, &name).await,
            Some(_) => inner.passed(key, span, Some(name)).await,
        }
    }
}

impl Inner {
    /// Whether the index holds the object, or ranges of it (an entry by extents).
    fn holds(&self, name: &Name) -> bool {
        let index = locked(&self.index);
        index.get(&name.hex).is_some() || index.partials.get(&name.hex).is_some()
    }

    /// The upstream's GET of `span` of `key`, given on and keeping nothing; with `then`, a range
    /// whose object is filled whole once the range has arrived, or copied as it passes if the
    /// range is the whole object (see the module).
    async fn passed(
        self: &Arc<Self>,
        key: &str,
        span: Option<Span>,
        then: Option<Name>,
    ) -> Result<Opened, Error> {
        let opened = self.upstream_open(key, span).await?;
        let Opened { meta, window, .. } = &opened;
        let all = matches!(window, Window::Part(range) if range.offset() == 0 && range.size() == meta.size);
        if let Some(name) = then.as_ref().filter(|_| all) {
            // A range that is the whole object is a whole read: copied as it passes, or (no permit,
            // a fill running) given on alone.
            let Some(end) = self.claim(key, name) else {
                return self.passed_on(opened, None).await;
            };
            return self.copied(key, name, opened, end).await;
        }
        let then = then.map(|name| (key.to_owned(), name));
        self.passed_on(opened, then).await
    }

    /// `opened`, given on and keeping nothing; with `then`, the object to fill whole once a range
    /// of at most `whole_limit` bytes has arrived.
    async fn passed_on(
        self: &Arc<Self>,
        opened: Opened,
        then: Option<(String, Name)>,
    ) -> Result<Opened, Error> {
        let Opened { meta, window, body } = opened;
        let mut read = Read::new(self, body, window.bytes(meta.size));
        let ranged = matches!(window, Window::Part(_));
        if ranged && meta.size <= self.config.whole_limit {
            read.then = then;
        }
        let body = eager(read.into_body()).await?;
        Ok(Opened { meta, window, body })
    }

    /// A whole read of a kept key that misses: the upstream's GET, given on and copied into the
    /// cache as it passes.
    async fn tee(self: &Arc<Self>, key: &str, name: &Name) -> Result<Opened, Error> {
        let Some(end) = self.claim(key, name) else {
            return self.passed(key, None, None).await;
        };
        match self.upstream_open(key, None).await {
            Ok(opened) => self.copied(key, name, opened, end).await,
            Err(error) => {
                let _ = end.send(Outcome::Stopped(Stop::Upstream(error.clone())));
                Err(error)
            }
        }
    }

    /// The upstream's answer `opened`, of the whole object, given on and copied into the cache as
    /// it passes; `end` is the way to the task that keeps the copy.
    async fn copied(
        self: &Arc<Self>,
        key: &str,
        name: &Name,
        opened: Opened,
        end: oneshot::Sender<Outcome>,
    ) -> Result<Opened, Error> {
        let Opened { meta, window, body } = opened;
        let mut read = Read::new(self, body, window.bytes(meta.size));
        read.wanted.clone_from(&name.content);
        read.copy = self.begin_copy(key, &meta, end).await;
        if read.wanted.is_some() {
            read.hasher = Some(Sha256::new());
        }
        let body = eager(read.into_body()).await?;
        Ok(Opened { meta, window, body })
    }

    /// Takes the place of the fill of `name` and a permit for it, and starts the task that keeps
    /// the copy it is then sent; none if the cache holds the object, a fill of it runs, or no
    /// permit is free (counted).
    fn claim(self: &Arc<Self>, key: &str, name: &Name) -> Option<oneshot::Sender<Outcome>> {
        let (launch, permit) = {
            let mut flights = locked(&self.flights);
            if locked(&self.index).get(&name.hex).is_some() || flights.contains_key(&name.hex) {
                return None;
            }
            let permit = self.foreground_permit(Class::S3).ok()?;
            let (mut pending, launch) = self.place(key, name, Plan::Object);
            pending.streamed = true;
            let _ = flights.insert(name.hex.clone(), pending);
            (launch, permit)
        };
        let (end, ended) = oneshot::channel();
        self.keep_later(launch, permit, ended);
        Some(end)
    }

    /// Runs the task that waits for the copy and keeps it: it holds the place in the table of the
    /// fills and the permit until the copy is kept or dropped, and is what the readers that wait
    /// for the fill (the core's requests) wait for.
    fn keep_later(
        self: &Arc<Self>,
        launch: Launch,
        permit: OwnedSemaphorePermit,
        ended: oneshot::Receiver<Outcome>,
    ) {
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
            let _flight = flight;
            let _permit = permit;
            let outcome = ended.await.unwrap_or(Outcome::Stopped(Stop::Cut));
            let kept = inner.keep_copy(&key, &name, outcome).await;
            if let Err(stop) = &kept {
                inner.count(stop);
            }
            kept
        });
        // The receiver is in the place that is in the table: it is there.
        let _ = sender.send(task);
    }

    /// Starts the copy of a read whose answer said `meta`: the room, the stage file and its
    /// writer. None, with the reason sent on `end`, if the copy cannot be made.
    async fn begin_copy(
        self: &Arc<Self>,
        key: &str,
        meta: &Meta,
        end: oneshot::Sender<Outcome>,
    ) -> Option<Copy> {
        let generation = self.generation();
        let refused = |end: oneshot::Sender<Outcome>, outcome| {
            let _ = end.send(outcome);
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
        if !self.owns(generation) {
            return refused(end, Outcome::Stopped(Stop::Lost));
        }
        let Ok(staged) = Staged::create(self).await else {
            return refused(end, Outcome::Stopped(Stop::Local));
        };
        Some(Copy {
            writer: Writer::bounded(self, staged, self.config.fill_chunk.max(1)),
            reservation,
            meta: meta.clone(),
            generation,
            end,
        })
    }

    /// Keeps the copy `outcome` hands on, as a fill keeps what it read.
    async fn keep_copy(self: &Arc<Self>, key: &str, name: &Name, outcome: Outcome) -> Ended {
        let copied = match outcome {
            Outcome::Whole(copied) => copied,
            Outcome::Stopped(stop) => return Err(stop),
            Outcome::Skipped => return Ok(Filled::Skipped),
        };
        let Copied {
            mut writer,
            reservation,
            meta,
            generation,
        } = *copied;
        let written = match writer.finish().await {
            Ok(mut staged) => staged.finish().await.map(|()| staged),
            Err(error) => Err(error),
        };
        let Ok(staged) = written else {
            return Err(if self.owns(generation) {
                Stop::Local
            } else {
                Stop::Lost
            });
        };
        // The bytes are hashed here, from the file, off the reader's way: the file is what is kept.
        let Ok((sha256, md5)) = sums(staged.path(), md5_shaped(&meta.tag)).await else {
            return Err(Stop::Local);
        };
        let named = name.content.as_ref().is_none_or(|wanted| *wanted == sha256);
        if !named || md5.is_some_and(|md5| md5 != meta.tag) {
            return Err(Stop::Mismatch);
        }
        let sidecar = Sidecar {
            key: key.to_owned(),
            size: meta.size,
            sha256,
            tag: meta.tag,
            modified: meta.modified,
            origin: Origin::Object,
        };
        self.settle(&staged, name, &sidecar, generation, reservation)
            .await
    }

    /// Starts the fill of the whole object of `key` on a task of its own, after a ranged read of
    /// it, unless the cache holds it or a fill of it runs (a busy pool is counted, see
    /// `join_or_start`).
    fn fill_whole(self: &Arc<Self>, key: &str, name: &Name) {
        if !self.read_write() || self.holds(name) || locked(&self.flights).contains_key(&name.hex) {
            return;
        }
        drop(self.join_or_start(key, name, Plan::Object, Class::S3));
    }
}

/// The hex SHA-256 of the file at `path`, and its hex MD5 if `md5`, read on a thread that may
/// block.
#[expect(
    clippy::expect_used,
    reason = "a blocking task's panic is a bug, passed on"
)]
async fn sums(path: &Path, md5: bool) -> io::Result<(String, Option<String>)> {
    let path = path.to_owned();
    let hashing = tokio::task::spawn_blocking(move || {
        let mut file = std::fs::File::open(path)?;
        let (mut sha256, mut md5) = (Sha256::new(), md5.then(<Md5 as md5::Digest>::new));
        let mut buffer = vec![0; 1 << 20];
        loop {
            let read = file.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            sha256.update(&buffer[..read]);
            if let Some(md5) = &mut md5 {
                md5::Digest::update(md5, &buffer[..read]);
            }
        }
        let md5 = md5.map(|md5| hex::encode(md5::Digest::finalize(md5)));
        Ok((hex::encode(sha256.finalize()), md5))
    });
    hashing.await.expect("a hash does not panic")
}

#[cfg(test)]
#[path = "tee_tests.rs"]
mod tests;
