//! A read of the S3 front whose own GET finds the object large lets that GET's answer go before
//! it waits for the engine: the answer holds a connection of the upstream with its body unread,
//! and the engine's first cell may be long in coming (a mount provider's preparations read their
//! trees' sidecars so, eight at a time). A read that `LOCATE` does not route keeps the answer and
//! reads it.
//!
//! The cache here is over [`Answers`], which counts the answers it opened and those dropped since.
//! The engine's own `LOCATE` (the second of the read) is held, so the engine's first cell cannot
//! come while the test looks: the look is made on that progress event, not on time.

use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};

use async_trait::async_trait;
use bytes::Bytes;
use futures::Stream;
use futures::StreamExt as _;
use tierstore_fetch_api::upstream::{Located, NotDefinitive};

use super::super::LocalCache;
use super::testing::{LargeRig, MIB, collect, generation, object, span};
use crate::{Backend, ByteRange, Error, Listed, Opened, ReadBody, Span};

/// A key under the cache's policy, of more than `whole_fill_limit`.
const KEY: &str = "cas/sidecar";

/// The upstream of the front's cache: the rig's, with the answers of `open_read` counted.
struct Answers {
    inner: Arc<dyn Backend>,
    opened: AtomicU64,
    dropped: Arc<AtomicU64>,
}

impl Answers {
    /// The answers opened, and those dropped since.
    fn seen(&self) -> (u64, u64) {
        let opened = self.opened.load(Ordering::SeqCst);
        (opened, self.dropped.load(Ordering::SeqCst))
    }
}

/// A body that counts its drop.
struct Counted {
    body: ReadBody,
    dropped: Arc<AtomicU64>,
}

impl Stream for Counted {
    type Item = Result<Bytes, Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.body.poll_next_unpin(cx)
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        let _ = self.dropped.fetch_add(1, Ordering::SeqCst);
    }
}

#[async_trait]
impl Backend for Answers {
    async fn put(&self, key: &str, body: Bytes) -> Result<(), Error> {
        self.inner.put(key, body).await
    }

    async fn put_if_match(&self, key: &str, body: Bytes, etag: &str) -> Result<String, Error> {
        self.inner.put_if_match(key, body, etag).await
    }

    async fn get(&self, key: &str, range: Option<ByteRange>) -> Result<Bytes, Error> {
        self.inner.get(key, range).await
    }

    async fn open_read(&self, key: &str, span: Option<Span>) -> Result<Opened, Error> {
        let Opened { meta, window, body } = self.inner.open_read(key, span).await?;
        let _ = self.opened.fetch_add(1, Ordering::SeqCst);
        let dropped = Arc::clone(&self.dropped);
        let body = Counted { body, dropped }.boxed();
        Ok(Opened { meta, window, body })
    }

    async fn head(&self, key: &str) -> Result<crate::Meta, Error> {
        self.inner.head(key).await
    }

    async fn delete(&self, key: &str) -> Result<(), Error> {
        self.inner.delete(key).await
    }

    async fn list(&self, prefix: &str) -> Result<Vec<Listed>, Error> {
        self.inner.list(prefix).await
    }
}

/// A large rig called `name` holding [`KEY`] (3 MiB), and a second cache of it, in a directory of
/// its own, over [`Answers`] with the rig's path of large objects attached: the bytes of the
/// object, the answers and the cache.
fn front(name: &str) -> (LargeRig, Bytes, Arc<Answers>, LocalCache) {
    let rig = LargeRig::new(name);
    let bytes = object(3 * MIB, 21);
    rig.stored(KEY, &bytes, generation(21));
    let answers = Arc::new(Answers {
        inner: rig.rig.upstream.clone(),
        opened: AtomicU64::new(0),
        dropped: Arc::new(AtomicU64::new(0)),
    });
    let mut config = rig.rig.config.clone();
    config.path = rig.rig.dir.path().join("front");
    let upstream: Arc<dyn Backend> = answers.clone();
    let (disk, clock) = (rig.rig.disk.clone(), rig.rig.clock.clone());
    let cache = LocalCache::open(config, upstream, disk, clock).expect("a cache");
    assert!(cache.route_large(rig.large.clone()));
    (rig, bytes, answers, cache)
}

/// Reads `span` of [`KEY`] through the front of `name`, the read's own `LOCATE` let through and
/// the engine's held: what the answers were when the engine's `LOCATE` arrived (the read then
/// waits for the engine's first cell), and every byte the read gave once it was let go.
async fn answers_while_the_engine_is_asked(
    name: &str,
    span: Option<Span>,
) -> ((u64, u64), Vec<u8>) {
    let (rig, _, answers, cache) = front(name);
    let gate = rig.upstream.hold_locates();
    gate.add_permits(1);
    let read = async { collect(cache.open_read(KEY, span).await?.body).await };
    let look = async {
        rig.upstream.located(2).await;
        let seen = answers.seen();
        gate.add_permits(1);
        seen
    };
    let (read, seen) = tokio::join!(read, look);
    (seen, read.expect("the engine's read"))
}

/// Asserts that a whole read (the tee) whose GET finds the object large has let that answer go
/// by the time the engine is asked for the object, and then gives every byte from the engine.
/// Catches the answer held, its body unread, across the engine's wait.
#[tokio::test]
async fn a_whole_read_lets_its_answer_go_before_it_waits_for_the_engine() {
    let (seen, read) = answers_while_the_engine_is_asked("tslarge-answer-whole", None).await;
    assert_eq!(seen, (1, 1));
    assert_eq!(read, object(3 * MIB, 21).to_vec());
}

/// Asserts the same of a range from the first byte, which takes the key's place for a copy.
#[tokio::test]
async fn a_range_from_the_start_lets_its_answer_go_before_it_waits_for_the_engine() {
    let first = span(0, MIB - 1);
    let (seen, read) = answers_while_the_engine_is_asked("tslarge-answer-start", first).await;
    assert_eq!(seen, (1, 1));
    assert_eq!(read, object(3 * MIB, 21)[..MIB as usize].to_vec());
}

/// Asserts the same of a range further in, which takes no place.
#[tokio::test]
async fn a_range_further_in_lets_its_answer_go_before_it_waits_for_the_engine() {
    let later = span(MIB, 2 * MIB - 1);
    let (seen, read) = answers_while_the_engine_is_asked("tslarge-answer-later", later).await;
    assert_eq!(seen, (1, 1));
    let bytes = object(3 * MIB, 21);
    assert_eq!(read, bytes[MIB as usize..2 * MIB as usize].to_vec());
}

/// Asserts that a read whose `LOCATE` does not route the object (an answer that is not definitive)
/// keeps its GET's answer and reads the object from it: the answer is alive when the read is
/// opened, dropped once its body has been read, and no part of the engine is asked.
#[tokio::test]
async fn a_read_that_locate_does_not_route_reads_the_answer_it_holds() {
    let (rig, bytes, answers, cache) = front("tslarge-answer-unrouted");
    let unsure = Located::NotDefinitive(NotDefinitive::Indexing);
    rig.upstream.script_locate(Ok(unsure));
    let opened = cache.open_read(KEY, None).await.expect("the read");
    assert_eq!(answers.seen(), (1, 0));
    assert_eq!(
        collect(opened.body).await.expect("the body"),
        bytes.to_vec()
    );
    assert_eq!(answers.seen(), (1, 1));
    assert_eq!(rig.gets().len(), 0);
}
