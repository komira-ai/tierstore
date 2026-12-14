//! The put of a cache that writes through (create-only or plain), and the copy of the object it
//! keeps.
//!
//! A put under a `cache = true` policy is copied into `<path>/.stage/` as its body streams to
//! the upstream (the stage file is made by the task that writes it, so the upstream's put does
//! not wait for the disk to begin), and once the upstream has it the copy is put in the cache:
//!
//! 1. the upstream's put acknowledges the object (a plain put is sent with no HEAD before it, and
//!    the cache forgets the key before it and when the upstream has answered, see `put_through`),
//!    and the put is answered;
//! 2. the tag and the time of the object are the upstream's answer to the put, if it gives a tag
//!    (S3's answer to a PUT, or to the completion of a multipart upload, has the `ETag`, which is
//!    what a HEAD gives; it has no `Last-Modified`, so the time is that of the cache's clock when
//!    the answer arrived, within the length of the put of the time the store gives). An upstream
//!    whose answer carries no tag is asked with a HEAD of the key, as before (the tag of an
//!    object made of parts is not the MD5 of its bytes, so it cannot be worked out here);
//! 3. the sidecar is renamed into place, the data file is linked, and the object is put in the
//!    index (the steps of a fill, shared with it: `reserve`, `Staged` and `publish`).
//!
//! Steps 2 and 3 run on a task of their own, so a request that is dropped after the
//! acknowledgement (a client that goes away) does not stop the keep half way: the task ends with
//! the object in the index and its files in place, or with no file.
//!
//! The put does not wait for the task unless `keep_wait` is set (it is zero unless set), and then
//! for that long and no longer. Past it the put is answered 200, counted in
//! `keeps_expired_total`, and the task goes on alone: it ends with the object kept or abandoned,
//! and in either case no file, permit or reservation is left. This is safe because the upstream
//! holds the object before the answer: a read that misses before the keep ends is a fill or a
//! read through, which costs the trip to the upstream and nothing else, and a keep that fails is
//! a copy the cache does not have. What is given up is the promise that the node reads what it
//! wrote without the trip, which was best effort already. The eviction pass a kept object may
//! call for runs on a task of its own, after the keep, and the put never waits for it.
//!
//! A cache opened with [`open_observed`](super::LocalCache::open_observed) calls its observer
//! after each keep that has put its object in the index, so a caller that reads what it wrote
//! waits for that event, whether the put waited for the keep or not.
//!
//! The copy is best effort. A put that finds every keep running, no room in the budget, a stage
//! directory that cannot be written, a disk that falls behind the body, a HEAD that fails (when
//! the answer to the put gave no tag), or a key that a fill is running for, is answered as if the
//! cache kept nothing: the stage file is removed, the skip is counted in
//! `write_keep_skipped_total{reason}` and the put succeeds. The
//! keeps have a limit of their own (`max_concurrent_keeps`), apart from the fills.
//!
//! - The body is written to the stage file by a task of its own, through a queue of at most
//!   [`KEEP_QUEUE`] chunks and [`KEEP_QUEUE_BYTES`] bytes (the bytes bound the memory, whatever
//!   the size of the chunks the front delivers). The body never waits for the disk: a chunk that
//!   finds the queue full drops the copy (`slow`), so a hung disk costs the node the copy and
//!   the upstream nothing.
//! - The keep as a whole has `keep_deadline` (60 s unless set; not below `keep_wait`) from the
//!   acknowledgement. A disk that hangs under a body too small to fill the queue, or an upstream
//!   that does not answer the HEAD, would otherwise hold the keep for ever; at the deadline the
//!   keep is abandoned: its stage file is removed, its permit and room are given back, its
//!   place in the table of the fills is freed, and it is counted as `deadline`. A link that is
//!   under way at the deadline cannot be called back; it is undone as soon as it ends. Two
//!   residuals of that: a link whose thread never returns (a disk that hangs for good) leaks the
//!   staged file and the `Arc` of the cache that the cleanup holds, until the process ends; and
//!   the cleanup's `drop_entry` may remove the entry of a fill of the same key that a reader
//!   started and finished after the abandonment, which costs that reader's next read a trip to
//!   the upstream (a lost entry, never stale data: the cleanup removes files, it adds none).
//! - A key named by its content (`<prefix>l/<sha256>`) is hashed as the body passes, whether or not
//!   it is copied. The check is made when the declared length has passed, in place of the chunk
//!   that completes the body, or when the body ends: a body that does not hash to the name ends
//!   the stream with [`Error::BadDigest`], so that the upstream, which stores nothing of a body
//!   that fails, has no object, and nothing is kept. An upstream that acknowledges a put without
//!   having read the body to its end is not trusted: a put of such a key is [`Error::BadDigest`]
//!   (the object is at the upstream, unchecked, which only an upstream that breaks the contract
//!   of [`put_stream`](crate::Backend::put_stream) can cause), and any other put is not kept.
//! - A body that is cut ends the put with its error and leaves nothing in either place.
//! - A body of no declared length cannot be reserved for and is not kept (counted as `budget`).
//!   The front asks for the length whenever the upstream does.
//! - A delete that comes while the object is being kept leaves nothing. The keep takes the key's
//!   place in the table of the fills that run before it asks for the HEAD, so a delete that
//!   finishes after the HEAD marks it (see [`forget`](Inner::forget)) and the keep removes its
//!   own entry, whenever the delete comes before the check that follows the insert; a delete
//!   that finishes before the HEAD makes the HEAD fail. Readers of the key never wait for the
//!   keep (unlike a fill, which they share): they are answered from the upstream, at once.
//! - Two puts of one object that run at once, one of them a plain put, keep no copy (counted as
//!   `deleted`, as a delete is): the order in which the upstream took them is not known here, and
//!   the first read of the object fills it (see `Writing`, in `write`).
//! - A multipart upload is not kept: the first read of the object fills it.
//! - A put that names the SHA-256 of its body (the `put` of the core) is sent with
//!   [`put_stream_sha256`](crate::Backend::put_stream_sha256), with no HEAD before it (a key that
//!   exists is compared, not refused, by that call), and its copy hashes nothing: that call checks
//!   the body against the digest, which the sidecar then records. One that finds the object there
//!   already ([`PutOutcome::Existed`]) wrote nothing and keeps nothing: the first read of the
//!   object fills it.
//! - The put of a staged file of the put directory (`put_staged_sha256`) copies nothing when the
//!   cache's stage directory is on the file system of the file: once the upstream has the object,
//!   and before the put is answered (the put directory removes its name of the file once it is),
//!   the file itself is linked into the stage directory, checked to be the file the put read, and
//!   kept from there as a copy is. A file elsewhere is copied as the body passes.

use std::future::Future;
use std::io;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use bytes::Bytes;
use futures::{StreamExt as _, stream};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{OwnedSemaphorePermit, mpsc};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::{
    BodyDigests, Error, Meta, PartBody, PutAnswer, PutClaim, PutKind, PutOutcome, Sha256Put,
    TreeDigest,
};

use super::calls::counting;
use super::fill::{Flight, Pending, Published, Reserved, Staged};
use super::layout::{Name, Origin, Sidecar, stage_dir};
use super::metrics::{SkippedKeep, add, bump};
use super::write::Writing;
use super::{Inner, locked};

/// The chunks of a body that may wait for the disk.
pub(super) const KEEP_QUEUE: usize = 16;

/// The bytes of a body that may wait for the disk, unless `keep_queue_bytes` says otherwise. A
/// chunk that would take the queue past it (the first one is always taken) drops the copy. This,
/// and not the number of chunks, bounds the memory of the copy of one put, whatever the size of
/// the chunks the front delivers; the keeps that run at once hold at most `max_concurrent_keeps`
/// times this, 32 MiB by default.
pub(super) const KEEP_QUEUE_BYTES: u64 = 4 << 20;

/// How a put is sent to the upstream.
#[derive(Clone, Copy)]
pub(super) enum Sent<'a> {
    /// Create-only (`If-None-Match: *`), for a backend with two tiers to both of them.
    Creates,
    /// Create-only, the put that a backend with two tiers writes to its first tier only (see
    /// [`put_stream_hot_only`](crate::Backend::put_stream_hot_only)).
    CreatesHotOnly,
    /// A plain put: the key is replaced where the upstream replaces (see
    /// [`put_stream_replacing`](crate::Backend::put_stream_replacing)).
    Replaces(&'a PutClaim),
    /// Create-only, of a body of this length that is to hash to this digest (see
    /// [`put_stream_sha256`](crate::Backend::put_stream_sha256)), and the file it is read from
    /// when the cache keeps that file by a link and not a copy.
    Checked(u64, TreeDigest, Option<StagedFile<'a>>),
}

/// A file the put directory staged, whose bytes a put that names its SHA-256 reads: where it is,
/// and the device and inode of the file the put opened.
#[derive(Clone, Copy, Debug)]
pub(super) struct StagedFile<'a> {
    path: &'a Path,
    id: (u64, u64),
}

impl super::LocalCache {
    /// [`put_stream_sha256`](crate::Backend::put_stream_sha256) of `body`, the bytes of the file
    /// at `path` whose device and inode are `id` (the file the caller opened). The copy the cache
    /// keeps is that file itself, linked into its stage directory once the upstream has the
    /// object, when that directory is on the file system of the file (no byte is written twice);
    /// else it is a copy of the body, as for any put.
    pub(in crate::server) async fn put_staged_sha256(
        &self,
        (key, len, sha256): (&str, u64, TreeDigest),
        body: PartBody<'_>,
        (path, id): (&Path, (u64, u64)),
    ) -> Result<PutOutcome, Error> {
        let file = StagedFile { path, id };
        let stage = std::fs::metadata(stage_dir(&self.inner.config.path));
        let same = stage.is_ok_and(|dir| dir.dev() == id.0);
        let sent = Sent::Checked(len, sha256, same.then_some(file));
        let put = self.inner.put_through(key, Some(len), body, sent);
        put.await.map(|(outcome, _)| outcome)
    }
}

/// A second name in the stage directory for `file`, which must still be the file the put read:
/// the copy of a staged file of the put directory, made with no byte written (`Disk::link`, so on
/// the same file system) and opened to be read. A name that is another file now is not kept.
async fn link_stage(inner: &Arc<Inner>, file: StagedFile<'_>) -> io::Result<Staged> {
    let (path, sidecar) = Staged::names(inner);
    let (disk, from, to, id) = (
        Arc::clone(&inner.disk),
        file.path.to_owned(),
        path.clone(),
        file.id,
    );
    let linked = crate::blocking::work(move || {
        disk.link(&from, &to)?;
        let opened = std::fs::File::open(&to).and_then(|opened| {
            let meta = opened.metadata()?;
            if (meta.dev(), meta.ino()) == id {
                Ok(opened)
            } else {
                Err(io::Error::other("the staged file is another file now"))
            }
        });
        if opened.is_err() {
            let _ = std::fs::remove_file(&to);
        }
        opened
    });
    let opened = linked.await.map_err(io::Error::other)??;
    let _ = inner.counters.staging_files.fetch_add(1, Ordering::Relaxed);
    let file = tokio::fs::File::from_std(opened);
    let inner = Arc::clone(inner);
    Ok(Staged {
        inner,
        file,
        path,
        sidecar,
    })
}

impl<'a> Sent<'a> {
    /// How a put of `kind` is sent.
    pub(super) fn of(kind: PutKind<'a>) -> Self {
        match kind {
            PutKind::Creates => Self::Creates,
            PutKind::CreatesHotOnly => Self::CreatesHotOnly,
            PutKind::Replaces(claim) => Self::Replaces(claim),
        }
    }
}

/// The stage file a writer wrote, and the hex SHA-256 of what it wrote if it hashed it.
type Wrote = (Staged, Option<String>);

/// The task that writes the chunks of a body to the stage file, hashing them as it writes them when
/// it was started to (the put then does no hashing of its own on the way to the upstream), and the
/// way to it.
pub(super) struct Writer {
    /// The way to the task; none once the body has ended.
    chunks: Option<mpsc::Sender<Bytes>>,
    /// The bytes sent to the task and not yet written.
    queued: Arc<AtomicU64>,
    /// The most bytes that may be queued (`keep_queue_bytes`).
    limit: u64,
    /// The task, which ends with the stage file, and the hex SHA-256 of what it wrote if it hashed,
    /// when the way to it is closed. Aborted if the copy is dropped before that, which removes the
    /// stage file with it.
    task: Option<JoinHandle<io::Result<Wrote>>>,
}

impl Writer {
    /// Starts the task that makes a stage file and writes what it is sent to it, and with `hashing`
    /// works out the SHA-256 of it. A stage file that cannot be made ends the task with the error,
    /// as a write that fails does.
    pub(super) fn start(inner: &Arc<Inner>, hashing: bool) -> Self {
        let (chunks, queue) = mpsc::channel(KEEP_QUEUE);
        let queued = Arc::new(AtomicU64::new(0));
        let (owner, counted, generation) =
            (Arc::clone(inner), Arc::clone(&queued), inner.generation());
        let task = tokio::spawn(async move {
            // Made on a task of its own, which the abort of this one does not stop: a stage file
            // made after the copy was dropped is dropped, and so removed, with that task's output.
            let making = tokio::spawn({
                let owner = Arc::clone(&owner);
                async move { Staged::create(&owner).await }
            });
            let staged = making.await.map_err(io::Error::other)??;
            let hasher = hashing.then(Sha256::new);
            write_chunks(owner, (staged, hasher), queue, counted, generation).await
        });
        Self {
            chunks: Some(chunks),
            queued,
            limit: inner.config.keep_queue_bytes,
            task: Some(task),
        }
    }

    /// A writer with nothing to write: `staged` is whole already (a file the keep linked).
    fn ready(staged: Staged) -> Self {
        Self {
            chunks: None,
            queued: Arc::new(AtomicU64::new(0)),
            limit: 0,
            task: Some(tokio::spawn(async move { Ok((staged, None)) })),
        }
    }

    /// Queues a chunk without waiting.
    pub(super) fn send(&self, chunk: Bytes) -> Result<(), SkippedKeep> {
        let Some(chunks) = &self.chunks else {
            return Err(SkippedKeep::Io);
        };
        let size = chunk.len() as u64;
        let before = self.queued.fetch_add(size, Ordering::SeqCst);
        if before != 0 && before + size > self.limit {
            let _ = self.queued.fetch_sub(size, Ordering::SeqCst);
            return Err(SkippedKeep::Slow);
        }
        chunks.try_send(chunk).map_err(|error| {
            let _ = self.queued.fetch_sub(size, Ordering::SeqCst);
            match error {
                TrySendError::Full(_) => SkippedKeep::Slow,
                TrySendError::Closed(_) => SkippedKeep::Io,
            }
        })
    }

    /// Waits for the task to write what was queued, and gives the stage file and the hex SHA-256
    /// of its bytes if the writer hashed them. If this future is dropped before it ends, the task
    /// is still the writer's and is aborted with it.
    pub(super) async fn finish(&mut self) -> io::Result<Wrote> {
        drop(self.chunks.take());
        let Some(task) = self.task.as_mut() else {
            return Err(io::Error::other("the writer was finished already"));
        };
        let ended = task.await;
        self.task = None;
        ended.map_err(io::Error::other)?
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

/// Writes the chunks of `queue` to `staged` until the queue is closed, each to the hasher too if
/// there is one. A write that fails ends the task with its error, and the stage file with it. So
/// does a cache that does not own its directory any more (`generation` is the one the writer
/// started under, see `Inner::owns`): it writes no chunk more.
async fn write_chunks(
    inner: Arc<Inner>,
    (mut staged, mut hasher): (Staged, Option<Sha256>),
    mut queue: mpsc::Receiver<Bytes>,
    queued: Arc<AtomicU64>,
    generation: u64,
) -> io::Result<Wrote> {
    while let Some(chunk) = queue.recv().await {
        if !inner.owns(generation) {
            return Err(io::Error::other("the cache lost the lock of its directory"));
        }
        let written = inner.disk.write_stage(&mut staged.file, &chunk).await;
        let _ = queued.fetch_sub(chunk.len() as u64, Ordering::SeqCst);
        written?;
        if let Some(hasher) = &mut hasher {
            hasher.update(&chunk);
        }
    }
    Ok((staged, hasher.map(|hasher| hex::encode(hasher.finalize()))))
}

/// The copy of a body that is being made: the writer of the stage file, the room reserved for
/// it and the keep permit, all given back when it is dropped.
pub(super) struct Stage {
    writer: Writer,
    _reservation: Reserved,
    _permit: OwnedSemaphorePermit,
    /// The number of times the cache had lost the lock when the copy began: the keep gives up
    /// when it is not the number now (see `Inner::owns`).
    generation: u64,
}

/// What a put knows of its body while the body passes.
pub(super) struct Keeping {
    /// The copy, while it is being made and whole so far.
    stage: Option<Stage>,
    /// Why there is no copy, if there is none.
    lost: Option<SkippedKeep>,
    /// The hash of the bytes so far, worked out as they pass only for a key named by its content,
    /// whose bytes are checked before the upstream has the last of them; none for any other key
    /// (the copy's writer hashes what it writes, off the way to the upstream), or once it is
    /// worked out.
    hasher: Option<Sha256>,
    /// The SHA-256 the bytes must have, for a key named by its content.
    wanted: Option<String>,
    /// The bytes that have passed.
    seen: u64,
    /// The length the put declared.
    len: Option<u64>,
    /// Whether the body has been read to its end and checked.
    finished: bool,
    /// The hex SHA-256 of the whole body, once it is finished, for a key named by its content (or
    /// from the start, when it is [`known`](Self::known)); empty when the copy's writer works it
    /// out.
    digest: String,
    /// What the upstream's answer to the put said of the object, and the time of the cache's
    /// clock when it arrived; none if the answer gave no tag.
    answer: Option<(PutAnswer, u64)>,
    /// The put as the cache registered it, while the keep may still be wanted (see
    /// [`Writing`]).
    writing: Option<Writing>,
}

impl Keeping {
    pub(super) fn new(
        wanted: Option<String>,
        len: Option<u64>,
        stage: Result<Stage, SkippedKeep>,
    ) -> Self {
        let (stage, lost) = match stage {
            Ok(stage) => (Some(stage), None),
            Err(why) => (None, Some(why)),
        };
        Self {
            stage,
            lost,
            hasher: wanted.is_some().then(Sha256::new),
            wanted,
            seen: 0,
            len,
            finished: false,
            digest: String::new(),
            answer: None,
            writing: None,
        }
    }

    /// The keeping of a put that names the SHA-256 of its body ([`Sent::Checked`]): the upstream's
    /// call checks the bytes against it and stores nothing of a body that is not it, so the copy
    /// takes that digest for its sidecar and hashes nothing. A key named by other content is still
    /// hashed, so that its body is refused as it would be.
    pub(super) fn known(mut self, sha256: TreeDigest) -> Self {
        let hex = sha256.to_string();
        if self.wanted.as_ref().is_none_or(|wanted| *wanted == hex) {
            self.hasher = None;
            self.digest = hex;
        }
        self
    }

    /// Takes a chunk of the body: hashes it if the key is named by its content, and queues it for
    /// the stage file without waiting.
    /// A copy that cannot be queued is dropped, not the put. The chunk that completes the
    /// declared length finishes the body (see [`finish`](Self::finish)), so that the check
    /// is made before the upstream has the last byte.
    fn take(&mut self, key: &str, chunk: &Bytes) -> Result<(), Error> {
        self.seen += chunk.len() as u64;
        if let Some(hasher) = &mut self.hasher {
            hasher.update(chunk);
        }
        if let Some(stage) = &self.stage
            && let Err(why) = stage.writer.send(chunk.clone())
        {
            self.stage = None;
            self.lost = Some(why);
        }
        if self.len.is_some_and(|len| self.seen >= len) {
            return self.finish(key);
        }
        Ok(())
    }

    /// The end of the body, once: works out the hash. A key named by its content whose bytes
    /// hash to another name is an error, and nothing is kept.
    fn finish(&mut self, key: &str) -> Result<(), Error> {
        if self.finished {
            return Ok(());
        }
        self.finished = true;
        let Some(hasher) = self.hasher.take() else {
            return Ok(());
        };
        self.digest = hex::encode(hasher.finalize());
        if self
            .wanted
            .as_ref()
            .is_some_and(|wanted| *wanted != self.digest)
        {
            self.stage = None;
            return Err(Error::BadDigest(key.to_owned()));
        }
        Ok(())
    }
}

/// The body, passed on as it is, with each chunk given to `keeping` on the way.
pub(super) fn tee<'a>(key: &'a str, body: PartBody<'a>, keeping: &'a mut Keeping) -> PartBody<'a> {
    let state = (body, keeping, false);
    stream::unfold(state, move |(mut body, keeping, done)| async move {
        if done {
            return None;
        }
        match body.next().await {
            Some(Ok(chunk)) => match keeping.take(key, &chunk) {
                Ok(()) => Some((Ok(chunk), (body, keeping, false))),
                Err(error) => Some((Err(error), (body, keeping, true))),
            },
            Some(Err(error)) => Some((Err(error), (body, keeping, true))),
            None => match keeping.finish(key) {
                Ok(()) => None,
                Err(error) => Some((Err(error), (body, keeping, true))),
            },
        }
    })
    // `unfold` panics if it is polled after its end; a backend that polls a body again after
    // the end must get the end again, not a panic in the task of a request.
    .fuse()
    .boxed()
}

impl Inner {
    /// Sends a body to the upstream as `sent` says. Gives what the upstream did, and what its
    /// answer said of the object with the time of the cache's clock when it arrived (none if it
    /// gave no tag).
    async fn send_put(
        &self,
        key: &str,
        len: Option<u64>,
        body: PartBody<'_>,
        (sent, digests): (Sent<'_>, BodyDigests),
    ) -> Result<(PutOutcome, Option<(PutAnswer, u64)>), Error> {
        let kind = match sent {
            Sent::Checked(len, sha256, _) => {
                let put = self.upstream.put_stream_sha256(key, len, body, sha256);
                let put = put.await?;
                let answered = put.answer.map(|answer| (answer, self.clock.now()));
                return Ok((put.outcome, answered));
            }
            Sent::Creates => PutKind::Creates,
            Sent::CreatesHotOnly => PutKind::CreatesHotOnly,
            Sent::Replaces(claim) => PutKind::Replaces(claim),
        };
        let put = self
            .upstream
            .put_stream_digested(key, len, body, kind, digests);
        let answer = put.await?;
        let answered = answer.map(|answer| (answer, self.clock.now()));
        Ok((PutOutcome::Created, answered))
    }

    /// A put of a body that arrives as chunks, sent as `sent` says.
    ///
    /// A plain put goes to the upstream as it is, with no HEAD before it (an overwrite is what it
    /// is for). The key is forgotten before it is sent and when the upstream has answered, also
    /// with an error (a timeout, or a 5xx after the commit, may have replaced the object): a
    /// read that fills between the two reads the old object, and its entry, or the one the cache
    /// had, goes with the second (see [`forget`](Inner::forget)). Then the new copy is kept like
    /// that of a create-only put, under the tag of the answer.
    ///
    /// Gives what the upstream did: [`PutOutcome::Existed`] only for a put that names its digest
    /// and found the object there; and what the upstream's answer said of the object it made, for
    /// a put whatever the key (none for one that names its digest, or an answer with no tag).
    pub(super) async fn put_through(
        self: &Arc<Self>,
        key: &str,
        len: Option<u64>,
        body: PartBody<'_>,
        sent: Sent<'_>,
    ) -> Result<(PutOutcome, Option<PutAnswer>), Error> {
        let none = BodyDigests::default();
        self.put_through_digested(key, len, body, (sent, none))
            .await
    }

    /// [`put_through`](Self::put_through) of a body that names its SHA-256 ([`Sent::Checked`]):
    /// what the upstream did, and what its answer said of the object it made.
    pub(super) async fn put_through_checked(
        self: &Arc<Self>,
        key: &str,
        len: u64,
        body: PartBody<'_>,
        sha256: TreeDigest,
    ) -> Result<Sha256Put, Error> {
        let sent = Sent::Checked(len, sha256, None);
        let put = self.put_through(key, Some(len), body, sent);
        put.await
            .map(|(outcome, answer)| Sha256Put { outcome, answer })
    }

    /// [`put_through`](Self::put_through) of a body whose request named `digests` of it, which go
    /// to the upstream's [`Backend::put_stream_digested`](crate::Backend::put_stream_digested)
    /// with the put (a put that names its SHA-256 sends that digest its own way).
    pub(super) async fn put_through_digested(
        self: &Arc<Self>,
        key: &str,
        len: Option<u64>,
        body: PartBody<'_>,
        (sent, digests): (Sent<'_>, BodyDigests),
    ) -> Result<(PutOutcome, Option<PutAnswer>), Error> {
        self.writable(key)?;
        let replaces = matches!(sent, Sent::Replaces(_));
        let checked = matches!(sent, Sent::Checked(..));
        let linked = match sent {
            Sent::Checked(_, _, file) => file,
            _ => None,
        };
        // One HEAD before the body is read (`head_before_put`), by default only for an upstream
        // that refuses a key it holds after the whole body: a key that only the first tier of a
        // proxy holds is refused by the proxy's own put, under the entry protocol, only after the
        // whole body has been written to that tier, so the HEAD is what spares the bandwidth and
        // room. An S3 store refuses by the put's own `If-None-Match: *`, which decides a race of
        // two puts whatever a HEAD saw, so the HEAD would be a round trip before every put. A
        // proxy that runs on markers answers a create-only put of a key it holds before it reads
        // the body; set `false` for it, the HEAD is then a read the put repeats.
        let head = (self.config.head_before_put)
            .unwrap_or_else(|| self.upstream.refuses_held_key_after_body());
        if head && !replaces && !checked {
            match self.upstream_head(key).await {
                Ok(_) => {
                    bump(&self.counters.write_exists);
                    return Err(Error::AlreadyExists(key.to_owned()));
                }
                Err(Error::NotFound(_)) => {}
                Err(other) => {
                    // No put was sent, and the client is told the put failed: it is a failed
                    // put, under the reason the error of the HEAD maps to.
                    self.counters.put_failed(&other);
                    return Err(other);
                }
            }
        }
        let name = self.cacheable(key);
        let writing = name
            .as_ref()
            .map(|name| self.begin_write(&name.hex, replaces));
        if replaces {
            self.forget(key);
        }
        let name = self.cacheable(key);
        let mut keeping = match &name {
            Some(name) => {
                // A staged file is linked once the upstream has it (below): nothing is copied.
                // The writer hashes the copy unless the bytes are hashed on the way (a key named
                // by its content) or their digest is known (a checked put).
                let hashing = name.content.is_none() && !checked;
                let stage = match linked {
                    Some(_) => Err(SkippedKeep::Io),
                    None => self.open_stage(len, hashing),
                };
                let keeping = Keeping::new(name.content.clone(), len, stage);
                Some(match sent {
                    Sent::Checked(_, sha256, _) => keeping.known(sha256),
                    _ => keeping,
                })
            }
            None => None,
        };
        let passed = AtomicU64::new(0);
        let sent = match &mut keeping {
            Some(keeping) => {
                let teed = counting(tee(key, body, keeping), &passed);
                self.send_put(key, len, teed, (sent, digests)).await
            }
            None => {
                let counted = counting(body, &passed);
                self.send_put(key, len, counted, (sent, digests)).await
            }
        };
        if replaces {
            self.forget(key);
        }
        let told = match sent {
            // Nothing was written, and the body may not have been read to its end: nothing to
            // keep or count as a write.
            Ok((PutOutcome::Existed, _)) => return Ok((PutOutcome::Existed, None)),
            Ok((PutOutcome::Created, answer)) => {
                let told = answer.as_ref().map(|(answer, _)| answer.clone());
                if let Some(keeping) = &mut keeping {
                    keeping.answer = answer;
                    keeping.writing = writing;
                }
                told
            }
            Err(error) => {
                // The put reached the upstream (the HEAD before it, if any, was another call)
                // and failed.
                self.counters.put_failed(&error);
                if matches!(error, Error::AlreadyExists(_)) {
                    bump(&self.counters.write_exists);
                }
                return Err(error);
            }
        };
        bump(&self.counters.upstream_puts);
        add(&self.counters.upstream_put_bytes, passed.into_inner());
        bump(&self.counters.writes_through);
        if let (Some(name), Some(mut keeping)) = (name, keeping) {
            if !keeping.finished {
                // The upstream took the put without reading the body to its end.
                if keeping.wanted.is_some() {
                    // The upstream took it, so it is a put (above); the client is told it
                    // failed, so it is a failure of reason `bad_digest` too.
                    let error = Error::BadDigest(key.to_owned());
                    self.counters.put_failed(&error);
                    return Err(error);
                }
                keeping.stage = None;
                keeping.lost = Some(SkippedKeep::Head);
            } else if let Some(file) = linked {
                // Now, before the put is answered: the put directory removes its name of the file
                // once it is. On a task of its own, so that a request dropped during the link
                // leaves the stage, its permit and its room to that task's output, which is
                // dropped (and the linked name removed) when nobody takes it.
                let (inner, from, id) = (Arc::clone(self), file.path.to_owned(), file.id);
                let linking = tokio::spawn(async move {
                    let file = StagedFile { path: &from, id };
                    inner.open_linked(len, file).await
                });
                match linking.await {
                    Ok(Ok(stage)) => (keeping.stage, keeping.lost) = (Some(stage), None),
                    Ok(Err(why)) => keeping.lost = Some(why),
                    Err(_) => keeping.lost = Some(SkippedKeep::Io),
                }
            }
            // On a task of its own, so that a request that is dropped from here on does not stop
            // the keep half way (a blocking publish would go on with nobody to index it).
            let (inner, owned) = (Arc::clone(self), key.to_owned());
            let mut kept = tokio::spawn(async move { inner.keep(&owned, &name, keeping).await });
            // The object is at the upstream, so the put is answered now and the keep goes on
            // alone: a read that misses before the keep ends costs the trip and nothing else, and
            // a keep that fails, or panics, is a keep that did not happen; the put has succeeded.
            // A cache that sets `keep_wait` waits that long for it, and no longer.
            let wait = self.config.keep_wait;
            if !wait.is_zero() && tokio::time::timeout(wait, &mut kept).await.is_err() {
                bump(&self.counters.keeps_expired);
            }
        }
        Ok((PutOutcome::Created, told))
    }

    /// The copy of a put of a staged file of `len` bytes: a keep permit, room for the bytes and
    /// the file itself, linked into the stage directory (see [`link_stage`]).
    async fn open_linked(
        self: &Arc<Self>,
        len: Option<u64>,
        file: StagedFile<'_>,
    ) -> Result<Stage, SkippedKeep> {
        let (permit, reservation, generation) = self.admit(len)?;
        let staged = link_stage(self, file).await.map_err(|_| SkippedKeep::Io)?;
        Ok(Stage {
            writer: Writer::ready(staged),
            _reservation: reservation,
            _permit: permit,
            generation,
        })
    }

    /// The copy for a body of `len` bytes: a keep permit, room for the bytes and the writer, which
    /// makes the stage file on its own task, so that the put does not wait for the disk to begin,
    /// and with `hashing` works out the SHA-256 of what it writes.
    fn open_stage(self: &Arc<Self>, len: Option<u64>, hashing: bool) -> Result<Stage, SkippedKeep> {
        let (permit, reservation, generation) = self.admit(len)?;
        Ok(Stage {
            writer: Writer::start(self, hashing),
            _reservation: reservation,
            _permit: permit,
            generation,
        })
    }

    /// What a copy of `len` bytes needs before it begins: a keep permit and room for the bytes,
    /// and the number of the cache's ownership of its directory (see `Inner::owns`).
    fn admit(
        self: &Arc<Self>,
        len: Option<u64>,
    ) -> Result<(OwnedSemaphorePermit, Reserved, u64), SkippedKeep> {
        // A read-only cache keeps nothing: the stage directory is the holder's too. The keep
        // asks again, with the number, before each chunk the writer writes, after the writer
        // ends, inside the publish and after it. Nothing in between waits, so a look between
        // the permit and the stage file would see what this one saw.
        let generation = self.generation();
        if !self.owns(generation) {
            return Err(SkippedKeep::ReadOnly);
        }
        let Ok(permit) = Arc::clone(&self.keeps).try_acquire_owned() else {
            return Err(SkippedKeep::Busy);
        };
        let size = len.ok_or(SkippedKeep::Budget)?;
        let reservation = self.reserve(size).ok_or(SkippedKeep::Budget)?;
        Ok((permit, reservation, generation))
    }

    /// Puts the copy of an object the upstream has taken in the cache, or counts why not. Never
    /// an error: the put has succeeded.
    async fn keep(self: &Arc<Self>, key: &str, name: &Name, mut keeping: Keeping) {
        let Some(stage) = keeping.stage.take() else {
            self.counters
                .keep_skipped(keeping.lost.unwrap_or(SkippedKeep::Io));
            // The key was not there, so an entry for it is of an object that was deleted behind
            // the cache's back.
            self.forget(key);
            return;
        };
        let Some(flight) = self.enter(name) else {
            self.counters.keep_skipped(SkippedKeep::Busy);
            self.forget(key);
            return;
        };
        let written = (keeping.seen, keeping.digest);
        let published = self
            .publish_put(
                key,
                name,
                stage,
                written,
                keeping.answer,
                keeping.writing.as_ref(),
            )
            .await;
        if let Err(why) = published {
            self.counters.keep_skipped(why);
            self.forget(key);
        }
        drop(flight);
    }

    /// Takes the place of a fill of the key in the table of the fills that run, so that a
    /// delete marks the keep. None if a fill is running for the key.
    ///
    /// A reader of the S3 front that finds the place taken does not wait: the entry stands for a
    /// keep, which such a reader has no reason to wait for (the keep may be held up by a disk that
    /// hangs, and the object is at the upstream), so it is a fill that is already over, with no
    /// object: that reader is answered from the upstream and starts no fill. A request of the fill
    /// socket waits for the place to leave the table (the keep ends within its deadline) and then
    /// looks again (see [`Pending::keeping`]).
    fn enter(self: &Arc<Self>, name: &Name) -> Option<Flight> {
        let (pending, gate) = Pending::keeping();
        {
            let mut flights = locked(&self.flights);
            if flights.contains_key(&name.hex) {
                return None;
            }
            drop(flights.insert(name.hex.clone(), pending));
        }
        Some(Flight {
            inner: Arc::clone(self),
            hex: name.hex.clone(),
            _gate: Some(gate),
        })
    }

    /// `step`, if it ends before `deadline`; else [`SkippedKeep::Deadline`], with `step` dropped.
    async fn before<T>(deadline: Instant, step: impl Future<Output = T>) -> Result<T, SkippedKeep> {
        tokio::time::timeout_at(deadline, step)
            .await
            .map_err(|_| SkippedKeep::Deadline)
    }

    /// Runs the hook a test set to act just before a kept object is put in the index.
    #[cfg(test)]
    pub(super) fn run_before_insert(&self) {
        if let Some(hook) = locked(&self.before_insert).as_ref() {
            hook();
        }
    }

    /// Steps 2 and 3: asks the upstream what it gave the object, and puts the copy in the cache.
    #[expect(
        clippy::expect_used,
        reason = "a blocking task's panic is a bug, passed on"
    )]
    async fn publish_put(
        self: &Arc<Self>,
        key: &str,
        name: &Name,
        mut stage: Stage,
        written: (u64, String),
        answer: Option<(PutAnswer, u64)>,
        writing: Option<&Writing>,
    ) -> Result<(), SkippedKeep> {
        let (size, digest) = written;
        let deadline = Instant::now() + self.config.keep_deadline;
        let meta = match answer {
            // The put was create-only and the upstream's answer names the object it made: no
            // second trip. The time is the store's if the answer gave one, else the arrival.
            Some((answer, arrived)) => Meta {
                size,
                tag: answer.tag,
                modified: answer.modified.unwrap_or(arrived),
                write_token: None,
                stub: None,
                generation: None,
            },
            None => match Self::before(deadline, self.upstream_head(key)).await? {
                Ok(meta) if meta.size == size => meta,
                _ => return Err(SkippedKeep::Head),
            },
        };
        let generation = stage.generation;
        let ended = Self::before(deadline, stage.writer.finish()).await?;
        // Before the error of the writer is looked at: a writer that stopped because the cache
        // lost the lock is not an I/O error.
        if !self.owns(generation) {
            return Err(SkippedKeep::ReadOnly);
        }
        let (mut staged, hashed) = ended.map_err(|_| SkippedKeep::Io)?;
        let digest = hashed.unwrap_or(digest);
        let synced = Self::before(deadline, staged.finish()).await?;
        synced.map_err(|_| SkippedKeep::Io)?;
        // An entry for the key is of an object that is gone: it must not keep the new file's
        // place. It is not gated by a look at the lock (the publish looks first thing, and a
        // keep that lost the lock ends below, with nothing linked, `Lost` included: a lost
        // lock stays lost for this keep, the generation having changed): if the lock is lost
        // and taken again before this runs, it removes an entry and files of the new
        // ownership, which costs a refill of a whole object and never gives wrong bytes: what
        // is removed is a valid object or nothing, and a read that misses goes to the upstream.
        //
        // The entry may be a blob a mount pinned (a `span` of the same digest: the bytes are
        // the same by their hash), whose owners keep their pins on the object that replaces it.
        let owners = locked(&self.index).pins.owners_of(&name.hex);
        self.drop_entry(&name.hex);
        let sidecar = Sidecar {
            key: key.to_owned(),
            size,
            sha256: digest,
            tag: meta.tag.clone(),
            modified: meta.modified,
            origin: Origin::Object,
        };
        let mut publishing = self.begin_commit(&staged, name, &sidecar, generation);
        let published = match tokio::time::timeout_at(deadline, &mut publishing).await {
            Ok(joined) => joined
                .expect("a publish does not panic")
                .map_err(|_| SkippedKeep::Io)?,
            Err(_) => {
                // The link cannot be called back: it is left to end on its own, and then undone,
                // so that it leaves no file that nothing indexes. A cache that does not own the
                // directory then removes only what it linked (see `remove_linked`).
                let inner = Arc::clone(self);
                let hex = name.hex.clone();
                drop(tokio::spawn(async move {
                    let ended = publishing.await;
                    let linked = matches!(ended, Ok(Ok(Published::New)));
                    // Under the ownership the keep began in, the link is undone as it was. Past
                    // it (the cache lost the lock, and may have taken it again, which is a
                    // read-write cache with another generation) the name may be the new
                    // ownership's: nothing is touched unless this keep linked it.
                    if inner.owns(generation) {
                        inner.drop_entry(&hex);
                    } else if linked {
                        inner.remove_linked(&hex);
                    }
                    drop(staged);
                }));
                return Err(SkippedKeep::Deadline);
            }
        };
        #[cfg(test)]
        self.run_before_insert();
        if !self.owns(generation) {
            if published == Published::New {
                self.remove_linked(&name.hex);
            }
            return Err(SkippedKeep::ReadOnly);
        }
        let checked = Some(self.clock.now());
        {
            let mut index = locked(&self.index);
            index.insert(&name.hex, (size, meta.tag, meta.modified), checked);
            for owner in &owners {
                let _ = index.pins.pin(owner, &name.hex, Some(size), u64::MAX);
            }
        }
        self.retire_partial(&name.hex);
        // A delete that finished after the HEAD marked this keep (see `forget`), and may have
        // dropped nothing because the entry was not in yet: the object is gone from the
        // upstream. The mark is looked for after the entry is in the index.
        //
        // So is another put of the object that ran at the same time as a plain put, which the
        // upstream may have taken after this one (see `Writing`).
        if self.is_invalidated(&name.hex) || writing.is_some_and(Writing::overlapped) {
            self.drop_entry(&name.hex);
            return Err(SkippedKeep::Deleted);
        }
        drop(stage);
        if let Some(observer) = &self.observer {
            observer();
        }
        // The pass is not the put's to wait for. A pass that is running makes another return
        // at once (see `evict_pass`), so passes started here cannot run twice at the same time.
        let inner = Arc::clone(self);
        drop(tokio::spawn(async move { inner.relieve().await }));
        Ok(())
    }
}

#[cfg(test)]
#[path = "keep_answer_tests.rs"]
mod answer_tests;

#[cfg(test)]
#[path = "keep_hash_tests.rs"]
mod hash_tests;
