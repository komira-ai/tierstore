//! The S3 front's read of a key the cache does not hold (`tee`): one GET of the upstream, given
//! to the reader as it arrives, and copied into the cache off the reader's way.
//!
//! The upstream here ([`Paced`]) gives a body in pieces of 100 bytes, each let through by a permit
//! of a gate the test opens, so a test sees what the reader has, and what the cache has kept, at
//! any piece of the read without a clock.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt as _;
use md5::{Digest as _, Md5};
use tokio::sync::Semaphore;

use crate::server::local_cache::layout::{data_path, name_of};
use crate::server::local_cache::metrics::{FailedFill, read};
use crate::server::local_cache::source::Blob;
use crate::server::local_cache::stream::whole;
use crate::server::local_cache::testing::{BlockingGate, Rig, digest, pattern, until};
use crate::server::local_cache::{CacheConfig, Counters, LocalCache, Tick, locked};
use crate::{
    Backend, ByteRange, Error, FaultyBackend, Listed, MemoryBackend, Meta, Op, Opened, ReadBody,
    Span, Window,
};

/// The bytes of each piece of a body [`Paced`] gives.
const PIECE: usize = 100;

/// An upstream over a [`MemoryBackend`] whose bodies come in pieces of [`PIECE`] bytes.
#[derive(Default)]
struct Paced {
    memory: MemoryBackend,
    /// Lets each piece of a body through, when set.
    pieces: Mutex<Option<Arc<Semaphore>>>,
    /// Holds every `open_read` after the first, when set; `waiting` counts the ones that wait.
    later_opens: Mutex<Option<Arc<Semaphore>>>,
    opens: AtomicU64,
    waiting: AtomicU64,
    /// The tag every answer says, when set.
    tag: Mutex<Option<String>>,
    /// Tags of the form of an MD5 that are no MD5s ([`Backend::tags_are_md5`] is `false`).
    not_md5: AtomicBool,
    /// A body one byte short of the size its answer says.
    short: AtomicBool,
    /// A body one byte longer than the size its answer says.
    long: AtomicBool,
    /// A body that fails after this many pieces.
    fail_after: Mutex<Option<usize>>,
    /// The bytes the bodies of `open_read` gave.
    given: Arc<AtomicU64>,
}

fn held<T: Clone>(slot: &Mutex<Option<T>>) -> Option<T> {
    slot.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

fn set<T>(slot: &Mutex<Option<T>>, value: T) {
    *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(value);
}

impl Paced {
    /// Holds every piece of a body from now on; a permit lets one through.
    fn hold_pieces(&self) -> Arc<Semaphore> {
        let gate = Arc::new(Semaphore::new(0));
        set(&self.pieces, Arc::clone(&gate));
        gate
    }

    /// Holds every `open_read` after the first from now on (the fill after a range); a permit
    /// lets one through.
    fn hold_later_opens(&self) -> Arc<Semaphore> {
        let gate = Arc::new(Semaphore::new(0));
        self.opens.store(0, Ordering::SeqCst);
        set(&self.later_opens, Arc::clone(&gate));
        gate
    }

    fn retagged(&self, mut meta: Meta) -> Meta {
        if let Some(tag) = held(&self.tag) {
            meta.tag = tag;
        }
        meta
    }
}

#[async_trait]
impl Backend for Paced {
    fn tags_are_md5(&self) -> bool {
        !self.not_md5.load(Ordering::SeqCst)
    }

    async fn put(&self, key: &str, body: Bytes) -> Result<(), Error> {
        self.memory.put(key, body).await
    }

    async fn put_if_match(&self, key: &str, body: Bytes, etag: &str) -> Result<String, Error> {
        self.memory.put_if_match(key, body, etag).await
    }

    async fn get(&self, key: &str, range: Option<ByteRange>) -> Result<Bytes, Error> {
        self.memory.get(key, range).await
    }

    async fn open_read(&self, key: &str, span: Option<Span>) -> Result<Opened, Error> {
        let later = self.opens.fetch_add(1, Ordering::SeqCst) > 0;
        if let Some(gate) = held(&self.later_opens).filter(|_| later) {
            let _ = self.waiting.fetch_add(1, Ordering::SeqCst);
            gate.acquire().await.expect("the gate stays open").forget();
        }
        let Opened { meta, window, body } = self.memory.open_read(key, span).await?;
        let mut bytes = whole(body).await?.to_vec();
        if self.short.load(Ordering::SeqCst) {
            let _ = bytes.pop();
        }
        if self.long.load(Ordering::SeqCst) {
            bytes.push(0);
        }
        let pieces: Vec<Bytes> = bytes.chunks(PIECE).map(Bytes::copy_from_slice).collect();
        let (gate, given) = (held(&self.pieces), Arc::clone(&self.given));
        let fail_after = held(&self.fail_after);
        let body = futures::stream::iter(pieces.into_iter().enumerate()).then(move |(i, piece)| {
            let (gate, given) = (gate.clone(), Arc::clone(&given));
            async move {
                if let Some(gate) = gate {
                    gate.acquire().await.expect("the gate stays open").forget();
                }
                if fail_after.is_some_and(|after| i >= after) {
                    return Err(Error::Unavailable("the connection was cut".to_owned()));
                }
                let _ = given.fetch_add(piece.len() as u64, Ordering::SeqCst);
                Ok(piece)
            }
        });
        let meta = self.retagged(meta);
        Ok(Opened {
            meta,
            window,
            body: body.boxed(),
        })
    }

    async fn head(&self, key: &str) -> Result<Meta, Error> {
        Ok(self.retagged(self.memory.head(key).await?))
    }

    async fn delete(&self, key: &str) -> Result<(), Error> {
        self.memory.delete(key).await
    }

    async fn list(&self, prefix: &str) -> Result<Vec<Listed>, Error> {
        self.memory.list(prefix).await
    }
}

/// A cache over a [`Paced`] upstream.
struct Tee {
    rig: Rig,
    paced: Arc<Paced>,
    upstream: Arc<FaultyBackend>,
    cache: LocalCache,
}

impl Tee {
    fn new(name: &str) -> Self {
        Self::with(name, |_| {})
    }

    fn with(name: &str, change: impl FnOnce(&mut CacheConfig)) -> Self {
        Self::on(name, change, None, false)
    }

    /// The same over a cache that holds the lock of its directory, which a test can take away.
    fn locked(name: &str, change: impl FnOnce(&mut CacheConfig)) -> Self {
        Self::on(name, change, None, true)
    }

    /// The same, on `disk` if given, else the rig's; holding the lock of the directory if
    /// `locked`.
    fn on(
        name: &str,
        change: impl FnOnce(&mut CacheConfig),
        disk: Option<Arc<dyn super::super::Disk>>,
        locked: bool,
    ) -> Self {
        let rig = Rig::new(name);
        let mut config = rig.config.clone();
        config.path = rig.dir.path().join("tee");
        // A chunk larger than the pieces: the copy's queue (`fill_chunk` bytes) holds several, as
        // it does in the binary, where the writer runs on another thread.
        config.fill_chunk = 1 << 20;
        change(&mut config);
        let paced = Arc::new(Paced::default());
        let upstream = Arc::new(FaultyBackend::new(paced.clone()));
        let open = if locked {
            LocalCache::open_locked
        } else {
            LocalCache::open
        };
        let cache = open(
            config,
            upstream.clone(),
            disk.unwrap_or_else(|| rig.disk.clone()),
            rig.clock.clone(),
        )
        .expect("a cache");
        Self {
            rig,
            paced,
            upstream,
            cache,
        }
    }

    async fn put(&self, key: &str, bytes: &[u8]) {
        self.paced
            .memory
            .put(key, Bytes::copy_from_slice(bytes))
            .await
            .unwrap();
    }

    fn counters(&self) -> &Counters {
        self.cache.counters()
    }

    fn staged(&self) -> usize {
        std::fs::read_dir(self.cache.path().join(".stage"))
            .unwrap()
            .count()
    }

    fn flights(&self) -> usize {
        locked(&self.cache.inner.flights).len()
    }

    /// Waits until the copy of a read has ended, kept or not: its place is out of the table of
    /// the fills, and its stage file is gone.
    async fn settled(&self) {
        until("the copy ended", || {
            self.flights() == 0 && self.staged() == 0
        })
        .await;
    }

    /// The whole read of `key` through the front's call, collected.
    async fn read(&self, key: &str) -> Result<Vec<u8>, Error> {
        let opened = self.cache.open_read(key, None).await?;
        Ok(drain(opened.body).await?.concat())
    }
}

/// The pieces of `body` to its end, or the error that ended it.
async fn drain(mut body: ReadBody) -> Result<Vec<Bytes>, Error> {
    let mut pieces = Vec::new();
    while let Some(piece) = body.next().await {
        pieces.push(piece?);
    }
    Ok(pieces)
}

/// The pieces of `body` to its end, and the error that ended it, if one did.
async fn drain_all(mut body: ReadBody) -> (Vec<Bytes>, Option<Error>) {
    let mut pieces = Vec::new();
    while let Some(piece) = body.next().await {
        match piece {
            Ok(piece) => pieces.push(piece),
            Err(error) => return (pieces, Some(error)),
        }
    }
    (pieces, None)
}

/// The hex MD5 of `bytes`.
fn md5_of(bytes: &[u8]) -> String {
    hex::encode(Md5::digest(bytes))
}

// Catches: a miss that answers only once the whole object is in the cache (a fill to wait for
// before the first byte).
#[tokio::test]
async fn a_miss_gives_its_first_byte_before_the_copy_is_kept() {
    let tee = Tee::new("tee-first-byte");
    let bytes = pattern(1000);
    tee.put("cas/b/obj", &bytes).await;
    let gate = tee.paced.hold_pieces();
    gate.add_permits(1);
    let cache = tee.cache.clone();
    let reading = tokio::spawn(async move {
        let mut body = cache.open_read("cas/b/obj", None).await.unwrap().body;
        let first = body.next().await.unwrap().unwrap();
        (first, body)
    });
    until("the first piece reached the reader", || {
        reading.is_finished()
    })
    .await;
    let (first, body) = reading.await.unwrap();
    assert_eq!(&first[..], &bytes[..PIECE]);
    // The reader has its first byte, and nothing is kept yet: the copy is still being made.
    assert_eq!(read(&tee.counters().fills), 0);
    assert_eq!(tee.cache.held(), (0, 0));
    assert_eq!(tee.flights(), 1);
    // One GET, no HEAD, before the first byte.
    assert_eq!(tee.upstream.calls(Op::Get), 1);
    assert_eq!(tee.upstream.calls(Op::Head), 0);
    gate.add_permits(9);
    let rest = drain(body).await.unwrap().concat();
    assert_eq!([&first[..], &rest[..]].concat(), bytes);
    until("the copy was kept", || read(&tee.counters().fills) == 1).await;
    assert_eq!(tee.cache.held(), (1000, 1));
    assert_eq!(read(&tee.counters().misses), 1);
    assert_eq!(read(&tee.counters().upstream_bytes_read), 1000);
}

// Catches: a ranged miss that reads the whole object from the upstream before it answers (the
// 32 times amplification of a 256 KiB range of an 8 MiB segment).
#[tokio::test]
async fn a_ranged_miss_reads_only_its_range_before_answering() {
    let tee = Tee::new("tee-range");
    let bytes = pattern(8000);
    tee.put("cas/b/segment", &bytes).await;
    let opens = tee.paced.hold_later_opens();
    let span = Span::From {
        first: 4096,
        last: Some(4096 + 255),
    };
    let cache = tee.cache.clone();
    let reading = tokio::spawn(async move {
        let Opened { meta, window, body } = cache.open_read("cas/b/segment", Some(span)).await?;
        Ok::<_, Error>((meta, window, drain(body).await?.concat()))
    });
    until("the range was read", || reading.is_finished()).await;
    let (meta, window, got) = reading.await.unwrap().unwrap();
    assert_eq!(meta.size, 8000);
    assert_eq!(window, Window::Part(ByteRange::new(4096, 256)));
    assert_eq!(got, &bytes[4096..4096 + 256]);
    // The upstream gave the range and no more before the reader had all of it.
    assert_eq!(tee.paced.given.load(Ordering::SeqCst), 256);
    assert_eq!(read(&tee.counters().upstream_bytes_read), 256);
    // Then the rest of the object is filled, off the reader's way: the bytes before the range
    // and the bytes after it, each by a GET of its own, and the object kept whole.
    until("the fill reached its read", || {
        tee.paced.waiting.load(Ordering::SeqCst) == 1
    })
    .await;
    assert_eq!(tee.paced.given.load(Ordering::SeqCst), 256);
    opens.add_permits(1000);
    until("the object was kept", || tee.cache.held() == (8000, 1)).await;
    assert_eq!(tee.paced.given.load(Ordering::SeqCst), 8000);
    assert_eq!(read(&tee.counters().upstream_bytes_read), 8000);
    assert_eq!(tee.upstream.calls(Op::Get), 3);
    assert_eq!(tee.upstream.calls(Op::Head), 0);
    let calls = tee.upstream.calls(Op::Get);
    let again = tee
        .cache
        .open_read("cas/b/segment", Some(span))
        .await
        .unwrap();
    assert_eq!(
        drain(again.body).await.unwrap().concat(),
        &bytes[4096..4352]
    );
    assert_eq!(tee.upstream.calls(Op::Get), calls);
    assert_eq!(read(&tee.counters().hits), 1);
}

// Catches: a reader that goes away half way leaving a copy the cache trusts (a partial object, or
// one the reader never had whole).
#[tokio::test]
async fn a_reader_that_goes_away_mid_body_leaves_no_entry() {
    let tee = Tee::new("tee-cut");
    let bytes = pattern(1000);
    tee.put("cas/b/obj", &bytes).await;
    let gate = tee.paced.hold_pieces();
    gate.add_permits(3);
    let mut body = tee.cache.open_read("cas/b/obj", None).await.unwrap().body;
    for _ in 0..3 {
        let _ = body.next().await.unwrap().unwrap();
    }
    // The copy's writer makes its stage file off the reader's way.
    until("the copy has its stage file", || tee.staged() == 1).await;
    drop(body);
    tee.settled().await;
    assert_eq!(tee.cache.held(), (0, 0));
    assert!(!data_path(tee.cache.path(), &name_of("cas/b/obj").hex).exists());
    assert_eq!(read(&tee.counters().fills), 0);
    assert_eq!(read(&tee.counters().fills_skipped), 1);
    assert_eq!(read(&tee.counters().fills_skipped_cut), 1);
    assert_eq!(
        tee.cache.inner.permits.available_permits(),
        tee.cache.config().max_concurrent_fills
    );
    // The next read is a miss again, and gives the whole object.
    gate.add_permits(10);
    assert_eq!(tee.read("cas/b/obj").await.unwrap(), bytes);
    assert_eq!(read(&tee.counters().misses), 2);
    until("the second copy was kept", || {
        read(&tee.counters().fills) == 1
    })
    .await;
}

// Catches: a copy that is never kept, so every read goes to the upstream.
#[tokio::test]
async fn a_second_read_after_the_copy_is_kept_is_a_hit() {
    let tee = Tee::new("tee-hit");
    let bytes = pattern(1000);
    tee.put("cas/b/obj", &bytes).await;
    assert_eq!(tee.read("cas/b/obj").await.unwrap(), bytes);
    until("the copy was kept", || read(&tee.counters().fills) == 1).await;
    assert_eq!(tee.read("cas/b/obj").await.unwrap(), bytes);
    assert_eq!(tee.upstream.calls(Op::Get), 1);
    assert_eq!(read(&tee.counters().hits), 1);
    assert_eq!(read(&tee.counters().misses), 1);
    assert_eq!(read(&tee.counters().bytes_served_upstream), 1000);
    assert_eq!(read(&tee.counters().bytes_served_local), 1000);
}

// Catches: a body handed on in pieces larger than the chunk a read may hold.
#[tokio::test]
async fn a_miss_is_given_in_pieces_no_larger_than_the_chunk() {
    let tee = Tee::with("tee-pieces", |config| config.fill_chunk = 30);
    let bytes = pattern(1000);
    tee.put("cas/b/obj", &bytes).await;
    let opened = tee.cache.open_read("cas/b/obj", None).await.unwrap();
    let pieces = drain(opened.body).await.unwrap();
    assert!(pieces.iter().all(|piece| piece.len() <= 30));
    assert_eq!(pieces.concat(), bytes);
    tee.settled().await;
}

// Catches: a key named by its content whose bytes do not hash to the name ending cleanly, or
// being kept.
#[tokio::test]
async fn a_body_that_does_not_hash_to_its_name_ends_with_an_error_and_is_not_kept() {
    let tee = Tee::new("tee-mismatch");
    let key = format!("cas/l/{}", digest(b"what the name says"));
    tee.put(&key, &pattern(1000)).await;
    let opened = tee.cache.open_read(&key, None).await.unwrap();
    let (pieces, error) = drain_all(opened.body).await;
    // The piece that completes the body is the error in its place.
    assert_eq!(pieces.concat(), &pattern(1000)[..900]);
    assert!(matches!(error, Some(Error::Unavailable(_))), "{error:?}");
    tee.settled().await;
    assert_eq!(tee.cache.held(), (0, 0));
    assert_eq!(tee.counters().failures(FailedFill::HashMismatch), 1);
    // An object of one piece is refused before any byte.
    let small = format!("cas/l/{}", digest(b"another name"));
    tee.put(&small, b"five!").await;
    let refused = tee.cache.open_read(&small, None).await;
    assert!(matches!(refused, Err(Error::Unavailable(_))));
    tee.settled().await;
    assert_eq!(tee.counters().failures(FailedFill::HashMismatch), 2);
}

// Catches: a key named by its content that is not kept when its bytes are right.
#[tokio::test]
async fn a_body_that_hashes_to_its_name_is_kept() {
    let tee = Tee::new("tee-content");
    let bytes = pattern(1000);
    let key = format!("cas/l/{}", digest(&bytes));
    tee.put(&key, &bytes).await;
    assert_eq!(tee.read(&key).await.unwrap(), bytes);
    until("the copy was kept", || read(&tee.counters().fills) == 1).await;
    assert_eq!(tee.cache.held(), (1000, 1));
}

// Catches: a body that ends short (or runs long) ending cleanly, or its copy being kept.
#[tokio::test]
async fn a_body_of_another_length_than_its_answer_is_an_error_and_is_not_kept() {
    for long in [false, true] {
        let tee = Tee::new(if long { "tee-long" } else { "tee-short" });
        tee.put("cas/b/obj", &pattern(1000)).await;
        if long {
            tee.paced.long.store(true, Ordering::SeqCst);
        } else {
            tee.paced.short.store(true, Ordering::SeqCst);
        }
        let opened = tee.cache.open_read("cas/b/obj", None).await.unwrap();
        let (pieces, error) = drain_all(opened.body).await;
        assert!(matches!(error, Some(Error::Unavailable(_))), "{error:?}");
        assert!(pieces.concat().len() <= 1000);
        tee.settled().await;
        assert_eq!(tee.cache.held(), (0, 0));
        assert_eq!(tee.counters().failures(FailedFill::ShortBody), 1);
    }
}

// Catches: a body the upstream breaks off being kept as far as it came.
#[tokio::test]
async fn a_body_the_upstream_breaks_off_is_an_error_and_is_not_kept() {
    let tee = Tee::new("tee-broken");
    tee.put("cas/b/obj", &pattern(1000)).await;
    set(&tee.paced.fail_after, 4);
    let opened = tee.cache.open_read("cas/b/obj", None).await.unwrap();
    let (pieces, error) = drain_all(opened.body).await;
    assert_eq!(pieces.concat(), &pattern(1000)[..400]);
    assert!(matches!(error, Some(Error::Unavailable(_))), "{error:?}");
    tee.settled().await;
    assert_eq!(tee.cache.held(), (0, 0));
    assert_eq!(tee.counters().failures(FailedFill::UpstreamError), 1);
}

// Catches: a copy whose bytes are not the MD5 its tag names being kept as it is; one whose bytes
// are not being kept; and an object whose tag is of that form but no MD5 never being kept.
#[tokio::test]
async fn a_tag_of_the_form_of_an_md5_is_checked_before_the_copy_is_kept() {
    let tee = Tee::new("tee-md5");
    let bytes = pattern(1000);
    tee.put("cas/b/right", &bytes).await;
    tee.put("cas/b/wrong", &bytes).await;
    set(&tee.paced.tag, md5_of(&bytes));
    assert_eq!(tee.read("cas/b/right").await.unwrap(), bytes);
    until("the copy was kept", || read(&tee.counters().fills) == 1).await;
    assert_eq!(tee.upstream.calls(Op::Head), 0);
    set(&tee.paced.tag, md5_of(b"other bytes"));
    // The reader has the upstream's answer, whole: only the copy is refused, and the object is
    // filled again by a fill, which holds its reads to one version by HEAD.
    assert_eq!(tee.read("cas/b/wrong").await.unwrap(), bytes);
    until("the fill kept it", || read(&tee.counters().fills) == 2).await;
    assert_eq!(read(&tee.counters().fills_skipped), 1);
    assert_eq!(tee.upstream.calls(Op::Head), 2);
    assert_eq!(tee.cache.held(), (2000, 2));
}

// Catches: a disk that falls behind holding the reader back, or the copy's memory growing.
#[tokio::test]
async fn a_disk_that_falls_behind_drops_the_copy_and_not_the_reader() {
    // A queue of one piece, which the second fills while the disk holds the first.
    let tee = Tee::with("tee-slow", |config| config.fill_chunk = PIECE as u64);
    let bytes = pattern(1000);
    tee.put("cas/b/obj", &bytes).await;
    let writes = tee.rig.disk.hold_writes();
    // The reader has all of it while the disk has written nothing.
    assert_eq!(tee.read("cas/b/obj").await.unwrap(), bytes);
    writes.add_permits(100);
    tee.settled().await;
    assert_eq!(read(&tee.counters().fills_skipped_slow), 1);
    assert_eq!(read(&tee.counters().fills_skipped), 1);
    assert_eq!(tee.cache.held(), (0, 0));
    assert_eq!(read(&tee.counters().fills), 0);
}

// Catches: a range that goes on writing into its partial entry after the cache lost its lock,
// or whose copy, once refused, holds the reader back.
#[tokio::test]
async fn a_range_whose_cache_loses_its_lock_as_it_passes_keeps_nothing_and_is_given_whole() {
    // A queue of one piece: the task writes none once the lock is lost, so the second is refused.
    let tee = Tee::locked("tee-range-lost", |config| config.fill_chunk = PIECE as u64);
    let bytes = pattern(1000);
    tee.put("cas/b/obj", &bytes).await;
    let gate = tee.paced.hold_pieces();
    let span = Span::From {
        first: 100,
        last: Some(899),
    };
    let cache = tee.cache.clone();
    let reading = tokio::spawn(async move {
        let Opened { body, .. } = cache.open_read("cas/b/obj", Some(span)).await?;
        Ok::<_, Error>(drain(body).await?.concat())
    });
    until("the range has its entry", || {
        tee.cache.extents_held().0 == 1
    })
    .await;
    std::fs::remove_file(tee.cache.inner.config.path.join(".lock")).unwrap();
    assert_eq!(tee.cache.tick().unwrap(), Tick::Lost);
    gate.add_permits(1000);
    assert_eq!(reading.await.unwrap().unwrap(), &bytes[100..900]);
    until("the entry is gone", || tee.cache.extents_held() == (0, 0)).await;
    assert_eq!(read(&tee.counters().fills_skipped_slow), 1);
    assert_eq!(tee.upstream.calls(Op::Get), 1);
    assert_eq!(tee.cache.held(), (0, 0));
}

// Catches: a read that waits for a fill of the key another read is making.
#[tokio::test]
async fn a_miss_that_finds_a_copy_running_reads_the_upstream_itself() {
    let tee = Tee::new("tee-second");
    let bytes = pattern(1000);
    tee.put("cas/b/obj", &bytes).await;
    let gate = tee.paced.hold_pieces();
    gate.add_permits(1);
    let first = tee.cache.open_read("cas/b/obj", None).await.unwrap().body;
    gate.add_permits(10);
    assert_eq!(tee.read("cas/b/obj").await.unwrap(), bytes);
    assert_eq!(tee.upstream.calls(Op::Get), 2);
    assert_eq!(tee.counters().joins(true), 0);
    assert_eq!(read(&tee.counters().misses), 2);
    gate.add_permits(9);
    // The first piece, taken before the call returned, is the body's first.
    assert_eq!(drain(first).await.unwrap().concat(), bytes);
    until("the first copy was kept", || {
        read(&tee.counters().fills) == 1
    })
    .await;
    // A read of the get path that finds the copy running reads the upstream too.
    let other = pattern(500);
    tee.put("cas/b/other", &other).await;
    gate.add_permits(1);
    let held_open = tee.cache.open_read("cas/b/other", None).await.unwrap().body;
    gate.add_permits(10);
    assert_eq!(
        &tee.cache.get("cas/b/other", None).await.unwrap()[..],
        &other[..]
    );
    drop(held_open);
    tee.settled().await;
}

// Catches: a miss that waits for a permit, or keeps, when every fill the cache may run is running.
#[tokio::test]
async fn a_miss_with_every_permit_taken_passes_through_and_is_counted() {
    let tee = Tee::with("tee-busy", |config| config.max_concurrent_fills = 1);
    tee.put("cas/b/one", &pattern(1000)).await;
    tee.put("cas/b/two", &pattern(500)).await;
    let gate = tee.paced.hold_pieces();
    gate.add_permits(1);
    let first = tee.cache.open_read("cas/b/one", None).await.unwrap().body;
    gate.add_permits(10);
    assert_eq!(tee.read("cas/b/two").await.unwrap(), pattern(500));
    assert_eq!(read(&tee.counters().fills_skipped_busy), 1);
    gate.add_permits(9);
    drop(drain(first).await.unwrap());
    until("the first copy was kept", || {
        read(&tee.counters().fills) == 1
    })
    .await;
    assert_eq!(tee.cache.held(), (1000, 1));
}

/// Opens the gate of the links it holds when dropped: a thread held at the gate is waited for when
/// the runtime is dropped, so a failed assertion before the gate is opened would not end the test.
struct OpenOnDrop(Arc<BlockingGate>);

impl Drop for OpenOnDrop {
    fn drop(&mut self) {
        self.0.open();
    }
}

// Catches: a copy that holds its fill permit until it is linked and indexed, after its reader has
// had the last byte, so that a client reading one object after another finds no permit for its
// next miss (a pass-through that keeps nothing, counted busy).
#[tokio::test]
async fn a_copy_gives_its_permit_back_with_the_last_byte_not_once_it_is_kept() {
    let tee = Tee::with("tee-permit-back", |config| config.max_concurrent_fills = 1);
    tee.put("cas/b/one", &pattern(1000)).await;
    tee.put("cas/b/two", &pattern(500)).await;
    let links = OpenOnDrop(tee.rig.disk.hold_links());
    assert_eq!(tee.read("cas/b/one").await.unwrap(), pattern(1000));
    until("the first copy reached its link", || {
        !locked(&tee.rig.disk.linked).is_empty()
    })
    .await;
    // The first copy is not kept yet, and the next miss on the same lane takes the one permit.
    assert_eq!(tee.cache.held(), (0, 0));
    assert_eq!(tee.flights(), 1);
    assert_eq!(tee.read("cas/b/two").await.unwrap(), pattern(500));
    assert_eq!(read(&tee.counters().fills_skipped_busy), 0);
    assert_eq!(read(&tee.counters().fills_skipped), 0);
    links.0.open();
    until("both copies were kept", || read(&tee.counters().fills) == 2).await;
    assert_eq!(tee.cache.held(), (1500, 2));
    tee.settled().await;
}

// Catches: a copy that gives its permit back only once its keeping task runs, so that the next
// request of a client, sent as soon as it has the last byte, can still find it taken.
#[tokio::test]
async fn a_copy_whose_bytes_are_written_gives_its_permit_back_as_its_body_ends() {
    let tee = Tee::with("tee-permit-at-end", |config| {
        config.max_concurrent_fills = 1
    });
    let bytes = pattern(1000);
    tee.put("cas/b/one", &bytes).await;
    let permits = Arc::clone(&tee.cache.inner.permits);
    let mut body = tee.cache.open_read("cas/b/one", None).await.unwrap().body;
    let mut given = Vec::new();
    while given.len() < bytes.len() {
        given.extend_from_slice(&body.next().await.unwrap().unwrap());
    }
    assert_eq!(given, bytes);
    let stage = tee.cache.path().join(".stage");
    let written = || {
        std::fs::read_dir(&stage)
            .unwrap()
            .any(|file| file.unwrap().metadata().unwrap().len() == 1000)
    };
    // A write of a tokio file returns once its bytes are buffered, and the writer takes them off its
    // queue then; the file reaches its length only after: so a whole file is a queue that is empty.
    until("the copy's bytes were written", written).await;
    assert_eq!(permits.available_permits(), 0);
    // The end of the body, with no turn of the scheduler after it: the permit is free.
    assert!(body.next().await.is_none());
    assert_eq!(permits.available_permits(), 1);
    until("the copy was kept", || read(&tee.counters().fills) == 1).await;
    tee.settled().await;
}

// Catches: a copy whose reader has had the last byte giving its permit back while its writer still
// holds bytes not written, so that the permits no longer bound the chunks the copies hold.
#[tokio::test]
async fn a_copy_whose_disk_is_behind_keeps_its_permit_until_its_bytes_are_written() {
    let tee = Tee::with("tee-permit-behind", |config| {
        config.max_concurrent_fills = 1
    });
    tee.put("cas/b/one", &pattern(1000)).await;
    tee.put("cas/b/two", &pattern(500)).await;
    tee.put("cas/b/three", &pattern(300)).await;
    let writes = tee.rig.disk.hold_writes();
    // The reader has all of it while the disk has written nothing: the bytes are in the queue.
    assert_eq!(tee.read("cas/b/one").await.unwrap(), pattern(1000));
    assert_eq!(tee.read("cas/b/two").await.unwrap(), pattern(500));
    assert_eq!(read(&tee.counters().fills_skipped_busy), 1);
    // Once the bytes are written the permit is free again, before or while the copy is kept.
    writes.add_permits(1000);
    until("the first copy was kept", || {
        read(&tee.counters().fills) == 1
    })
    .await;
    assert_eq!(tee.read("cas/b/three").await.unwrap(), pattern(300));
    until("the third copy was kept", || {
        read(&tee.counters().fills) == 2
    })
    .await;
    assert_eq!(read(&tee.counters().fills_skipped_busy), 1);
    assert_eq!(tee.cache.held(), (1300, 2));
    tee.settled().await;
}

// Catches: an object kept when it does not fit the budget, or when its tag cannot tell versions
// apart; and either read failing for it.
#[tokio::test]
async fn an_object_that_cannot_be_kept_is_still_read_whole() {
    let tee = Tee::with("tee-room", |config| config.budget = 500);
    let bytes = pattern(1000);
    tee.put("cas/b/big", &bytes).await;
    assert_eq!(tee.read("cas/b/big").await.unwrap(), bytes);
    tee.put("cas/b/small", &bytes[..100]).await;
    set(&tee.paced.tag, String::new());
    assert_eq!(tee.read("cas/b/small").await.unwrap(), &bytes[..100]);
    tee.settled().await;
    assert_eq!(read(&tee.counters().fills_skipped), 2);
    assert_eq!(tee.cache.held(), (0, 0));
}

// Catches: an object of no bytes that is never kept.
#[tokio::test]
async fn an_empty_object_is_kept() {
    let tee = Tee::new("tee-empty");
    tee.put("cas/b/empty", b"").await;
    assert!(tee.read("cas/b/empty").await.unwrap().is_empty());
    until("the copy was kept", || read(&tee.counters().fills) == 1).await;
    assert_eq!(tee.cache.held(), (0, 1));
}

// Catches: a miss of a key the upstream does not have leaving its place in the table, or being
// counted as a failed fill.
#[tokio::test]
async fn a_miss_of_a_key_the_upstream_does_not_have_is_not_found() {
    let tee = Tee::new("tee-absent");
    let error = tee.cache.open_read("cas/b/none", None).await.unwrap_err();
    assert!(matches!(error, Error::NotFound(_)), "{error:?}");
    tee.settled().await;
    assert_eq!(tee.counters().failures(FailedFill::UpstreamError), 0);
    assert_eq!(read(&tee.counters().misses), 1);
}

// Catches: a key that is not kept, or a read-only cache, writing a copy.
#[tokio::test]
async fn a_key_not_kept_and_a_read_only_cache_pass_the_upstream_through() {
    let tee = Tee::new("tee-through");
    let bytes = pattern(300);
    tee.put("other/obj", &bytes).await;
    tee.put("cas/b/obj", &bytes).await;
    assert_eq!(tee.read("other/obj").await.unwrap(), bytes);
    assert_eq!(read(&tee.counters().misses), 0);
    assert_eq!(tee.upstream.calls(Op::Get), 1);
    // A cache that cannot take the lock of a directory another holds is read-only.
    let locked_open = || {
        LocalCache::open_locked(
            tee.cache.config().clone(),
            tee.upstream.clone(),
            tee.rig.disk.clone(),
            tee.rig.clock.clone(),
        )
        .unwrap()
    };
    let holder = locked_open();
    let reader = locked_open();
    let opened = reader.open_read("cas/b/obj", None).await.unwrap();
    assert_eq!(drain(opened.body).await.unwrap().concat(), bytes);
    assert_eq!(read(&reader.counters().misses), 1);
    assert_eq!(reader.held(), (0, 0));
    assert_eq!(locked(&reader.inner.flights).len(), 0);
    drop(holder);
}

// Catches: a range from the first byte that is not all of the object being kept as if it were, or
// holding the key's place so that the whole object is never filled.
#[tokio::test]
async fn a_range_from_the_start_is_answered_then_its_object_filled() {
    let tee = Tee::new("tee-range-start");
    let bytes = pattern(1000);
    tee.put("cas/b/obj", &bytes).await;
    let span = Span::From {
        first: 0,
        last: Some(99),
    };
    let opened = tee.cache.open_read("cas/b/obj", Some(span)).await.unwrap();
    assert_eq!(drain(opened.body).await.unwrap().concat(), &bytes[..100]);
    until("the whole object was filled", || {
        tee.cache.held() == (1000, 1) && tee.cache.extents_held() == (0, 0)
    })
    .await;
    tee.settled().await;
    assert_eq!(tee.cache.held(), (1000, 1));
    assert_eq!(tee.read("cas/b/obj").await.unwrap(), bytes);
    assert_eq!(read(&tee.counters().hits), 1);
}

// Catches: a ranged miss of an object over `whole_limit` that keeps nothing, or that reads past
// the end of the object for the cell its range touches.
#[tokio::test]
async fn a_ranged_miss_of_a_large_object_fills_the_cells_it_touches() {
    let tee = Tee::with("tee-range-large", |config| config.whole_limit = 1000);
    tee.put("cas/b/large", &pattern(2000)).await;
    let span = Span::From {
        first: 0,
        last: Some(99),
    };
    let opened = tee
        .cache
        .open_read("cas/b/large", Some(span))
        .await
        .unwrap();
    assert_eq!(
        drain(opened.body).await.unwrap().concat(),
        &pattern(2000)[..100]
    );
    // The read took the key's place in case the range was all of the object, and gives it back.
    // The one cell the range touches is all of the object: the rest of it is filled, once.
    until("the cell was filled", || {
        tee.cache.held() == (2000, 1) && tee.cache.extents_held() == (0, 0)
    })
    .await;
    tee.settled().await;
    assert_eq!(tee.upstream.calls(Op::Get), 2);
    assert_eq!(tee.paced.given.load(Ordering::SeqCst), 2000);
}

// Catches: a copy kept although the object was deleted through the cache while it was read.
#[tokio::test]
async fn a_delete_while_the_copy_is_made_keeps_nothing() {
    let tee = Tee::with("tee-delete", |config| config.write_through = true);
    tee.put("cas/b/obj", &pattern(1000)).await;
    let gate = tee.paced.hold_pieces();
    gate.add_permits(1);
    let body = tee.cache.open_read("cas/b/obj", None).await.unwrap().body;
    tee.cache.delete("cas/b/obj").await.unwrap();
    gate.add_permits(9);
    assert_eq!(drain(body).await.unwrap().concat().len(), 1000);
    tee.settled().await;
    assert_eq!(tee.cache.held(), (0, 0));
    assert_eq!(tee.counters().failures(FailedFill::Changed), 1);
}

// Catches: a request of the core that finds a copy running answered `no space` instead of being
// served once the copy is kept.
#[tokio::test]
async fn a_request_of_the_core_waits_for_a_copy_and_finds_the_object() {
    let tee = Tee::new("tee-core");
    let bytes = pattern(1000);
    let sha = digest(&bytes);
    let key = format!("cas/l/{sha}");
    tee.put(&key, &bytes).await;
    let gate = tee.paced.hold_pieces();
    gate.add_permits(1);
    let body = tee.cache.open_read(&key, None).await.unwrap().body;
    let (cache, from) = (tee.cache.clone(), key.clone());
    let asking = tokio::spawn(async move {
        let blob = Blob {
            sha256: &sha,
            size: 1000,
            from: &from,
            offset: 0,
        };
        cache.fill_blob(&blob).await
    });
    until("the request joined the copy", || {
        tee.counters().joins(false) == 1
    })
    .await;
    gate.add_permits(9);
    assert_eq!(drain(body).await.unwrap().concat().len(), 1000);
    until("the request was answered", || asking.is_finished()).await;
    assert!(asking.await.unwrap().is_ok());
    assert_eq!(tee.upstream.calls(Op::Get), 1);
}

// Catches: a body that does not hash to its name, given in pieces, ending as a complete answer
// on the wire.
#[tokio::test]
async fn a_body_that_does_not_hash_is_cut_on_the_wire_before_its_length() {
    use crate::server::testing::{BUCKET, KEY_ID, NOW, SECRET};
    use crate::server::{Server, ServerConfig, pipes};

    let tee = Tee::new("tee-wire");
    tee.rig.clock.set(NOW);
    let name = format!("cas/l/{}", digest(b"what the name says"));
    tee.put(&name, &pattern(1000)).await;
    let mut config = ServerConfig::new(BUCKET, KEY_ID, SECRET, tee.rig.clock.clone());
    config.rate_clock = tee.rig.clock.clone();
    config.cache = Some(tee.cache.clone());
    let server = Server::new(Arc::new(tee.cache.clone()), config.clone());
    let gate = tee.paced.hold_pieces();
    gate.add_permits(1);
    let uri = format!("/{BUCKET}/{name}");
    let reading = tokio::spawn(async move { pipes::raw_get(&server, &config, &uri).await });
    until("the first piece was given", || {
        read(&tee.counters().bytes_served_upstream) >= 100
    })
    .await;
    gate.add_permits(9);
    let answer = reading.await.unwrap();
    assert!(pipes::is_cut(&answer), "{} bytes", answer.len());
    tee.settled().await;
    assert_eq!(tee.cache.held(), (0, 0));
}

#[path = "tee_failure_tests.rs"]
mod failures;

#[path = "tee_stage_tests.rs"]
mod stage;

#[path = "tee_verify_tests.rs"]
mod verify;

#[path = "tee_tags_tests.rs"]
mod tags;
