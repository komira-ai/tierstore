//! Partial entries of the S3 front's range reads (`docs/design/hot-tier-at-store-speed.md`,
//! section 8): a range that misses is teed into an entry by extents of the object, held from the
//! answer on; the cells it touches (all of an object of at most `whole_fill_limit`) are filled
//! after the answer, each byte fetched once and every fetch checked against the entry's object;
//! a read of a range the entry holds is a hit.
//!
//! The upstream here ([`Logged`]) logs the bytes of every read it answers, so a test says which
//! bytes were fetched and how often, and holds the reads past the first few at a gate the test
//! opens, so a test can change the object between the answer and the fill.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use bytes::Bytes;
use tokio::sync::Semaphore;

use crate::server::local_cache::metrics::read;
use crate::server::local_cache::stream::whole;
use crate::server::local_cache::testing::{Rig, pattern, wait_until};
use crate::server::local_cache::{CacheConfig, LocalCache};
use crate::{Backend, ByteRange, Error, Listed, MemoryBackend, Meta, Opened, Span, Window};

/// A mebibyte: the cell of the fills of a partial entry.
const MIB: u64 = 1 << 20;

/// An upstream over a [`MemoryBackend`] that logs what it reads.
#[derive(Default)]
struct Logged {
    memory: MemoryBackend,
    /// `(offset, length)` of the bytes of every read, in the order of the calls.
    fetched: Mutex<Vec<(u64, u64)>>,
    heads: AtomicU64,
    /// The reads asked so far.
    reads: AtomicU64,
    /// While set, holds every read past the first `.0`; a permit lets one through.
    gate: Mutex<Option<(u64, Arc<Semaphore>)>>,
    /// The reads that waited at the gate.
    parked: AtomicU64,
}

impl Logged {
    /// Holds every read after the first `free` from now on.
    fn hold_reads_after(&self, free: u64) -> Arc<Semaphore> {
        let gate = Arc::new(Semaphore::new(0));
        *lock(&self.gate) = Some((free, Arc::clone(&gate)));
        gate
    }

    async fn enter(&self) {
        let nth = self.reads.fetch_add(1, Ordering::SeqCst);
        let gate = lock(&self.gate).clone();
        if let Some((_, gate)) = gate.filter(|(free, _)| nth >= *free) {
            let _ = self.parked.fetch_add(1, Ordering::SeqCst);
            gate.acquire().await.expect("the gate stays open").forget();
        }
    }

    fn log(&self, offset: u64, len: u64) {
        lock(&self.fetched).push((offset, len));
    }

    fn fetched(&self) -> Vec<(u64, u64)> {
        lock(&self.fetched).clone()
    }

    /// The bytes fetched in all.
    fn fetched_bytes(&self) -> u64 {
        self.fetched().iter().map(|(_, len)| len).sum()
    }

    async fn replace(&self, key: &str, body: &[u8]) {
        self.memory.delete(key).await.unwrap();
        self.memory
            .put(key, Bytes::copy_from_slice(body))
            .await
            .unwrap();
    }
}

fn lock<T>(slot: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    slot.lock().unwrap_or_else(PoisonError::into_inner)
}

#[async_trait]
impl Backend for Logged {
    async fn put(&self, key: &str, body: Bytes) -> Result<(), Error> {
        self.memory.put(key, body).await
    }

    async fn put_if_match(&self, key: &str, body: Bytes, etag: &str) -> Result<String, Error> {
        self.memory.put_if_match(key, body, etag).await
    }

    async fn get(&self, key: &str, range: Option<ByteRange>) -> Result<Bytes, Error> {
        self.enter().await;
        let bytes = self.memory.get(key, range).await?;
        self.log(range.map_or(0, ByteRange::offset), bytes.len() as u64);
        Ok(bytes)
    }

    async fn open_read(&self, key: &str, span: Option<Span>) -> Result<Opened, Error> {
        self.enter().await;
        let opened = self.memory.open_read(key, span).await?;
        match opened.window {
            Window::Whole => self.log(0, opened.meta.size),
            Window::Part(range) => self.log(range.offset(), range.size()),
            Window::Unsatisfiable => {}
        }
        Ok(opened)
    }

    async fn head(&self, key: &str) -> Result<Meta, Error> {
        let _ = self.heads.fetch_add(1, Ordering::SeqCst);
        self.memory.head(key).await
    }

    async fn delete(&self, key: &str) -> Result<(), Error> {
        self.memory.delete(key).await
    }

    async fn list(&self, prefix: &str) -> Result<Vec<Listed>, Error> {
        self.memory.list(prefix).await
    }
}

/// A cache of 256 MiB that keeps `cas/`, over a [`Logged`] upstream.
struct Front {
    _rig: Rig,
    logged: Arc<Logged>,
    cache: LocalCache,
}

impl Front {
    fn with(name: &str, change: impl FnOnce(&mut CacheConfig)) -> Self {
        let rig = Rig::new(name);
        let mut config = CacheConfig::new(
            rig.dir.path().join("front"),
            256 * MIB,
            vec![("cas/".to_owned(), true)],
        );
        change(&mut config);
        let logged = Arc::new(Logged::default());
        let upstream: Arc<dyn Backend> = logged.clone();
        let cache = LocalCache::open(config, upstream, rig.disk.clone(), rig.clock.clone())
            .expect("a cache");
        Self {
            _rig: rig,
            logged,
            cache,
        }
    }

    async fn put(&self, key: &str, body: &[u8]) {
        self.logged
            .memory
            .put(key, Bytes::copy_from_slice(body))
            .await
            .unwrap();
    }

    /// The read of `[offset, offset + len)` of `key` through the front's call, collected, with the
    /// object's meta the answer gave.
    async fn range(&self, key: &str, offset: u64, len: u64) -> Result<(Meta, Vec<u8>), Error> {
        let span = Span::From {
            first: offset,
            last: Some(offset + len - 1),
        };
        let Opened { meta, window, body } = self.cache.open_read(key, Some(span)).await?;
        assert_eq!(window, Window::Part(ByteRange::new(offset, len)));
        Ok((meta, whole(body).await?.to_vec()))
    }

    /// Whether the partial entries hold `bytes` bytes and no fill of them runs.
    fn holds_partial(&self, bytes: u64) -> bool {
        let (entries, held) = self.cache.extents_held();
        let filling = self.cache.inner.extents.filling();
        !filling && entries == usize::from(bytes > 0) && held == bytes
    }
}

/// Whether `fetched`, sorted, covers `[0, size)` with no byte fetched twice.
fn each_byte_once(mut fetched: Vec<(u64, u64)>, size: u64) -> bool {
    fetched.sort_unstable();
    let mut at = 0;
    for (offset, len) in fetched {
        if offset != at {
            return false;
        }
        at += len;
    }
    at == size
}

// Catches: a range read that is followed by a fill of the whole object (the range's bytes fetched
// twice, and a HEAD before and after the fill).
#[tokio::test]
async fn a_first_range_read_fetches_each_byte_of_the_object_once() {
    let front = Front::with("ranges-once", |_| {});
    let size = 3 * MIB + 1000;
    let bytes = pattern(usize::try_from(size).unwrap());
    front.put("cas/b/segment", &bytes).await;
    // A range in the second cell, which covers neither end of it.
    let (offset, len) = (MIB + 100, 256 << 10);
    let (meta, got) = front.range("cas/b/segment", offset, len).await.unwrap();
    assert_eq!(meta.size, size);
    assert_eq!(got, &bytes[offset as usize..(offset + len) as usize]);
    // The object, at most `whole_fill_limit`, is filled whole after the answer, and moved into
    // `obj/`.
    wait_until("the object was kept whole", || {
        front.cache.held() == (size, 1) && front.holds_partial(0)
    })
    .await;
    assert!(
        each_byte_once(front.logged.fetched(), size),
        "fetched {:?} of an object of {size} bytes",
        front.logged.fetched()
    );
    assert_eq!(front.logged.heads.load(Ordering::SeqCst), 0);
    let fetched = front.logged.fetched_bytes();
    let read = front.cache.open_read("cas/b/segment", None).await.unwrap();
    assert_eq!(whole(read.body).await.unwrap(), bytes);
    assert_eq!(front.logged.fetched_bytes(), fetched);
}

// Catches: a range of an object over `whole_fill_limit` that keeps nothing, so that the same range
// read again is a miss again.
#[tokio::test]
async fn a_second_read_of_a_range_of_a_large_object_is_a_hit() {
    let front = Front::with("ranges-large", |config| config.whole_limit = MIB);
    let size = 16 * MIB + 77;
    let bytes = pattern(usize::try_from(size).unwrap());
    front.put("cas/b/large", &bytes).await;
    let (offset, len) = (5 * MIB + 300, 256 << 10);
    let want = &bytes[offset as usize..(offset + len) as usize];
    let (_, got) = front.range("cas/b/large", offset, len).await.unwrap();
    assert_eq!(got, want);
    // The cell the range touches and the four after it (section 8: `fill_ahead_cells`), and no
    // more: the object is not fetched whole.
    wait_until("the cells were filled", || front.holds_partial(5 * MIB)).await;
    let fetched = front.logged.fetched();
    assert_eq!(front.logged.fetched_bytes(), 5 * MIB, "fetched {fetched:?}");
    assert_eq!(front.logged.heads.load(Ordering::SeqCst), 0);
    let hits = read(&front.cache.counters().hits);
    let (meta, again) = front.range("cas/b/large", offset, len).await.unwrap();
    assert_eq!(again, want);
    assert_eq!(meta.size, size);
    assert_eq!(front.logged.fetched(), fetched);
    assert_eq!(read(&front.cache.counters().hits), hits + 1);
    // A range in a cell the fill went ahead to is a hit too.
    let ahead = 9 * MIB + 5;
    let (_, later) = front.range("cas/b/large", ahead, 1000).await.unwrap();
    assert_eq!(later, &bytes[ahead as usize..ahead as usize + 1000]);
    assert_eq!(front.logged.fetched(), fetched);
}

// Catches: a fill that goes on after the object was overwritten (an entry of two versions), and
// one that keeps the range of the old version it held.
#[tokio::test]
async fn a_fill_that_meets_an_overwrite_drops_its_entry_and_never_mixes_versions() {
    let front = Front::with("ranges-overwrite", |_| {});
    let size = 3 * MIB;
    let old = pattern(usize::try_from(size).unwrap());
    // The same size, other bytes: only the tag tells the versions apart.
    let new: Vec<u8> = old.iter().map(|byte| byte.wrapping_add(1)).collect();
    front.put("cas/b/obj", &old).await;
    // The range's own read goes through; the fill's wait.
    let gate = front.logged.hold_reads_after(1);
    let (offset, len) = (512 << 10, 100 << 10);
    let (_, got) = front.range("cas/b/obj", offset, len).await.unwrap();
    assert_eq!(got, &old[offset as usize..(offset + len) as usize]);
    // The asked range is held from the answer on.
    wait_until("the range was held", || {
        front.cache.extents_held() == (1, len)
    })
    .await;
    wait_until("the fill asked for the rest", || {
        front.logged.parked.load(Ordering::SeqCst) == 1
    })
    .await;
    front.logged.replace("cas/b/obj", &new).await;
    gate.add_permits(1000);
    wait_until("the entry was dropped", || front.holds_partial(0)).await;
    assert_eq!(front.cache.held(), (0, 0));
    // What is read now is the new object, all of it.
    let (_, again) = front.range("cas/b/obj", offset, len).await.unwrap();
    assert_eq!(again, &new[offset as usize..(offset + len) as usize]);
    let read = front.cache.open_read("cas/b/obj", None).await.unwrap();
    assert_eq!(whole(read.body).await.unwrap(), new);
}
