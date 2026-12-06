//! Partial entries of the S3 front's range reads (`docs/design/hot-tier-at-store-speed.md`,
//! section 8): a range that misses is teed into an entry by extents of the object, held from the
//! answer on; the cells it touches (all of an object of at most `whole_fill_limit`) are filled
//! after the answer, each byte fetched once and every fetch checked against the entry's object;
//! a read of a range the entry holds is a hit.
//!
//! The upstream here ([`Logged`]) logs the bytes of every read it answers, so a test says which
//! bytes were fetched and how often, and holds one read, by its number, at a gate the test opens,
//! so a test can change the object between the answer and the fill.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt as _;
use tokio::sync::Semaphore;

use crate::server::local_cache::layout::name_of;
use crate::server::local_cache::metrics::read;
use crate::server::local_cache::stream::whole;
use crate::server::local_cache::testing::{Rig, pattern, wait_until};
use crate::server::local_cache::{CacheConfig, LocalCache, Tick};
use crate::{
    Backend, ByteRange, Error, Listed, MemoryBackend, Meta, Opened, ReadBody, Span, Window,
};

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
    /// While set, holds the read of the number `.0` (the first is 0) until a permit lets it on.
    gate: Mutex<Option<(u64, Arc<Semaphore>)>>,
    /// The reads that waited at the gate.
    parked: AtomicU64,
    /// Answers whose body is one byte short of the length they say.
    short: AtomicBool,
    /// Answers with no tag.
    untagged: AtomicBool,
}

impl Logged {
    /// Holds the read of the number `nth` (the first is 0).
    fn hold_read(&self, nth: u64) -> Arc<Semaphore> {
        let gate = Arc::new(Semaphore::new(0));
        *lock(&self.gate) = Some((nth, Arc::clone(&gate)));
        gate
    }

    async fn enter(&self) {
        let nth = self.reads.fetch_add(1, Ordering::SeqCst);
        let gate = lock(&self.gate).clone();
        if let Some((_, gate)) = gate.filter(|(held, _)| nth == *held) {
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
        let Opened {
            mut meta,
            window,
            body,
        } = self.memory.open_read(key, span).await?;
        match window {
            Window::Whole => self.log(0, meta.size),
            Window::Part(range) => self.log(range.offset(), range.size()),
            Window::Unsatisfiable => {}
        }
        let mut bytes = whole(body).await?.to_vec();
        if self.short.load(Ordering::SeqCst) {
            let _ = bytes.pop();
        }
        if self.untagged.load(Ordering::SeqCst) {
            meta.tag = String::new();
        }
        let body = futures::stream::once(std::future::ready(Ok(Bytes::from(bytes)))).boxed();
        Ok(Opened { meta, window, body })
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
        Self::on(name, change, false)
    }

    /// The same over a cache that holds the lock of its directory, which a test can take away.
    fn locked(name: &str, change: impl FnOnce(&mut CacheConfig)) -> Self {
        Self::on(name, change, true)
    }

    fn on(name: &str, change: impl FnOnce(&mut CacheConfig), locked: bool) -> Self {
        let rig = Rig::new(name);
        let mut config = CacheConfig::new(
            rig.dir.path().join("front"),
            256 * MIB,
            vec![("cas/".to_owned(), true)],
        );
        change(&mut config);
        let logged = Arc::new(Logged::default());
        let upstream: Arc<dyn Backend> = logged.clone();
        let open = if locked {
            LocalCache::open_locked
        } else {
            LocalCache::open
        };
        let cache = open(config, upstream, rig.disk.clone(), rig.clock.clone()).expect("a cache");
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

    /// The read of `span` of `key` through the front's call, opened.
    async fn open(&self, key: &str, first: u64, len: u64) -> Opened {
        let span = Span::From {
            first,
            last: Some(first + len - 1),
        };
        self.cache.open_read(key, Some(span)).await.unwrap()
    }

    /// Whether the partial entries hold `bytes` bytes and no fill of them runs.
    fn holds_partial(&self, bytes: u64) -> bool {
        let (entries, held) = self.cache.extents_held();
        let filling = self.cache.inner.extents.filling();
        !filling && entries == usize::from(bytes > 0) && held == bytes
    }
}

/// The fills of cells that gave up for want of a free socket, as `/metricz` counts them.
fn busy_fills(cache: &LocalCache) -> u64 {
    let line = "tierstore_cache_extent_fill_failures_total{reason=\"busy\"} ";
    let text = cache.metrics();
    let found = text.lines().find_map(|text| text.strip_prefix(line));
    found.expect("the counter is in the text").parse().unwrap()
}

/// The pieces of `body` to its end, and the error that ended it, if one did.
async fn drain_all(mut body: ReadBody) -> (Vec<u8>, Option<Error>) {
    let mut bytes = Vec::new();
    while let Some(piece) = body.next().await {
        match piece {
            Ok(piece) => bytes.extend_from_slice(&piece),
            Err(error) => return (bytes, Some(error)),
        }
    }
    (bytes, None)
}

/// `[offset, offset + len)` of `bytes`.
fn slice(bytes: &[u8], offset: u64, len: u64) -> &[u8] {
    &bytes[usize::try_from(offset).unwrap()..usize::try_from(offset + len).unwrap()]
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
    // The range's own read goes through; the fill's first waits.
    let gate = front.logged.hold_read(1);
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

/// A cache over an object of 16 MiB and 77 bytes, over `whole_fill_limit`, whose cells 5 to 9
/// a range read has filled.
async fn five_cells(name: &str, change: impl FnOnce(&mut CacheConfig)) -> (Front, Vec<u8>) {
    let front = Front::with(name, |config| {
        config.whole_limit = MIB;
        change(config);
    });
    five_cells_of(front).await
}

/// The same over `front`, whose `whole_limit` is a MiB.
async fn five_cells_of(front: Front) -> (Front, Vec<u8>) {
    let bytes = pattern(usize::try_from(16 * MIB + 77).unwrap());
    front.put("cas/b/large", &bytes).await;
    let (_, got) = front
        .range("cas/b/large", 5 * MIB + 300, 1000)
        .await
        .unwrap();
    assert_eq!(got, slice(&bytes, 5 * MIB + 300, 1000));
    wait_until("the cells were filled", || front.holds_partial(5 * MIB)).await;
    (front, bytes)
}

// Catches: a read the entry holds in part that asks the upstream for all of it, or for the part
// held, or that keeps nothing of what it fetched.
#[tokio::test]
async fn a_read_held_in_part_gives_the_held_part_then_the_rest_from_one_get_and_keeps_it() {
    let (front, bytes) = five_cells("ranges-part", |_| {}).await;
    let hits = read(&front.cache.counters().hits);
    let (offset, len) = (9 * MIB + 10, 2 * MIB + 10);
    let (_, got) = front.range("cas/b/large", offset, len).await.unwrap();
    assert_eq!(got, slice(&bytes, offset, len));
    assert_eq!(read(&front.cache.counters().hits), hits + 1);
    // One GET, of the bytes past the held cells.
    assert_eq!(front.logged.fetched().last(), Some(&(10 * MIB, MIB + 20)));
    // The rest was teed into the entry and the cells around it filled: those it touched (10 and
    // 11) and the four after them, each byte once.
    wait_until("the cells were filled", || front.holds_partial(11 * MIB)).await;
    assert_eq!(front.logged.fetched_bytes(), 11 * MIB);
    let fetched = front.logged.fetched();
    let (_, again) = front.range("cas/b/large", offset, len).await.unwrap();
    assert_eq!(again, slice(&bytes, offset, len));
    assert_eq!(front.logged.fetched(), fetched);
}

// Catches: a read-only cache that writes the rest of a range held in part into its entry, or
// starts a fill, or answers with the held part alone.
#[tokio::test]
async fn a_read_only_cache_gives_a_range_held_in_part_then_the_rest_and_keeps_nothing() {
    let front = Front::locked("ranges-part-read-only", |config| config.whole_limit = MIB);
    let (front, bytes) = five_cells_of(front).await;
    std::fs::remove_file(front.cache.inner.config.path.join(".lock")).unwrap();
    assert_eq!(front.cache.tick().unwrap(), Tick::Lost);
    assert_eq!(front.logged.fetched_bytes(), 5 * MIB);
    let hits = read(&front.cache.counters().hits);
    let (offset, len) = (9 * MIB + 10, 2 * MIB + 10);
    let (_, got) = front.range("cas/b/large", offset, len).await.unwrap();
    assert_eq!(got, slice(&bytes, offset, len));
    assert_eq!(read(&front.cache.counters().hits), hits + 1);
    // One GET, of the bytes past the held cells, and nothing more: the entry holds its five
    // cells as before and no fill runs.
    assert_eq!(front.logged.fetched().last(), Some(&(10 * MIB, MIB + 20)));
    assert_eq!(front.logged.fetched_bytes(), 6 * MIB + 20);
    assert!(front.holds_partial(5 * MIB));
}

// Catches: a read held in part whose rest comes from another object than the entry's: a body
// that mixes two versions, or an entry that keeps the old one.
#[tokio::test]
async fn a_read_held_in_part_of_an_overwritten_object_ends_with_an_error_and_drops_the_entry() {
    let (front, old) = five_cells("ranges-part-overwrite", |_| {}).await;
    let new: Vec<u8> = old.iter().map(|byte| byte.wrapping_add(1)).collect();
    front.logged.replace("cas/b/large", &new).await;
    let (offset, len) = (9 * MIB + 10, 2 * MIB + 10);
    let opened = front.open("cas/b/large", offset, len).await;
    let (got, error) = drain_all(opened.body).await;
    // The part held, of the old object the answer's tag names, and then an error.
    assert_eq!(got, slice(&old, offset, 10 * MIB - offset));
    assert_eq!(
        error,
        Some(Error::Unavailable(
            "cas/b/large changed while it was read".to_owned()
        ))
    );
    assert_eq!(front.cache.extents_held(), (0, 0));
    let (_, again) = front.range("cas/b/large", offset, len).await.unwrap();
    assert_eq!(again, slice(&new, offset, len));
}

// Catches: a range kept although its reader went away before its body ended.
#[tokio::test]
async fn a_range_whose_reader_goes_away_keeps_nothing() {
    let front = Front::with("ranges-cut", |config| config.fill_chunk = 64 << 10);
    let bytes = pattern(usize::try_from(3 * MIB).unwrap());
    front.put("cas/b/obj", &bytes).await;
    let mut opened = front.open("cas/b/obj", MIB + 100, 256 << 10).await;
    // The entry is made with the answer, and holds nothing yet.
    assert_eq!(front.cache.extents_held(), (1, 0));
    let first = opened.body.next().await.unwrap().unwrap();
    assert_eq!(&first[..], slice(&bytes, MIB + 100, 64 << 10));
    drop(opened);
    wait_until("the entry went", || front.holds_partial(0)).await;
    assert_eq!(front.logged.fetched(), [(MIB + 100, 256 << 10)]);
}

// Catches: a range kept from a body that ended short of the length its answer said.
#[tokio::test]
async fn a_range_whose_body_ends_short_keeps_nothing() {
    let front = Front::with("ranges-short", |_| {});
    front.put("cas/b/obj", &pattern(4000)).await;
    front.logged.short.store(true, Ordering::SeqCst);
    let opened = front.open("cas/b/obj", 1000, 500).await;
    let (got, error) = drain_all(opened.body).await;
    assert_eq!(got, slice(&pattern(4000), 1000, 499));
    assert!(error.is_some());
    wait_until("the entry went", || front.holds_partial(0)).await;
    assert_eq!(front.logged.fetched(), [(1000, 500)]);
}

// Catches: a range kept with no room for it, or of an object with no tag to tell its versions
// apart; the reader is given its bytes either way.
#[tokio::test]
async fn a_range_with_no_room_or_no_tag_is_given_on_and_keeps_nothing() {
    let front = Front::with("ranges-no-room", |config| config.budget = 100 << 10);
    let bytes = pattern(usize::try_from(MIB).unwrap());
    front.put("cas/b/obj", &bytes).await;
    let skipped = read(&front.cache.counters().fills_skipped);
    let (_, got) = front.range("cas/b/obj", 1000, 200 << 10).await.unwrap();
    assert_eq!(got, slice(&bytes, 1000, 200 << 10));
    assert_eq!(front.cache.extents_held(), (0, 0));
    assert_eq!(read(&front.cache.counters().fills_skipped), skipped + 1);
    front.logged.untagged.store(true, Ordering::SeqCst);
    let (_, got) = front.range("cas/b/obj", 5000, 100).await.unwrap();
    assert_eq!(got, slice(&bytes, 5000, 100));
    assert_eq!(front.cache.extents_held(), (0, 0));
    assert_eq!(front.logged.fetched().len(), 2);
}

// Catches: an entry of the old object kept, and ranges of the new one written into it, when a
// range of a key that was overwritten misses.
#[tokio::test]
async fn a_range_of_a_new_version_replaces_the_entry_of_the_old() {
    let (front, _) = five_cells("ranges-new-version", |_| {}).await;
    let new: Vec<u8> = pattern(usize::try_from(16 * MIB + 78).unwrap())
        .iter()
        .map(|byte| byte.wrapping_add(1))
        .collect();
    front.logged.replace("cas/b/large", &new).await;
    let (meta, got) = front.range("cas/b/large", 12 * MIB, 1000).await.unwrap();
    assert_eq!(meta.size, 16 * MIB + 78);
    assert_eq!(got, slice(&new, 12 * MIB, 1000));
    // Cell 12 to the end of the object, of the new one; nothing of the old.
    wait_until("the cells were filled", || {
        front.holds_partial(4 * MIB + 78)
    })
    .await;
    let (_, again) = front
        .range("cas/b/large", 5 * MIB + 300, 1000)
        .await
        .unwrap();
    assert_eq!(again, slice(&new, 5 * MIB + 300, 1000));
}

// Catches: a range of a new version written into the entry of the old one while a fill of the
// old one writes to it.
#[tokio::test]
async fn a_range_of_a_new_version_while_the_old_is_filled_is_given_on_and_keeps_nothing() {
    let front = Front::with("ranges-new-while-filled", |config| config.whole_limit = MIB);
    let old = pattern(usize::try_from(16 * MIB).unwrap());
    let new: Vec<u8> = old.iter().map(|byte| byte.wrapping_add(1)).collect();
    front.put("cas/b/large", &old).await;
    let gate = front.logged.hold_read(1);
    let _ = front.range("cas/b/large", 100, 1000).await.unwrap();
    wait_until("the fill asked for its cells", || {
        front.logged.parked.load(Ordering::SeqCst) == 1
    })
    .await;
    front.logged.replace("cas/b/large", &new).await;
    let (_, got) = front.range("cas/b/large", 12 * MIB, 1000).await.unwrap();
    assert_eq!(got, slice(&new, 12 * MIB, 1000));
    // The entry is still the old object's, holding the first range alone.
    assert_eq!(front.cache.extents_held(), (1, 1000));
    gate.add_permits(1);
    wait_until("the entry was dropped", || front.holds_partial(0)).await;
    assert_eq!(front.cache.held(), (0, 0));
}

// Catches: a second fill of cells that a running fill reads, which fetches their bytes again.
#[tokio::test]
async fn a_range_whose_cells_a_fill_reads_starts_no_other_fill() {
    let front = Front::with("ranges-one-fill", |_| {});
    let size = 3 * MIB;
    let bytes = pattern(usize::try_from(size).unwrap());
    front.put("cas/b/obj", &bytes).await;
    let gate = front.logged.hold_read(1);
    let _ = front.range("cas/b/obj", MIB + 100, 1000).await.unwrap();
    wait_until("the fill asked for the rest", || {
        front.logged.parked.load(Ordering::SeqCst) == 1
    })
    .await;
    let (_, got) = front.range("cas/b/obj", 2 * MIB, 1000).await.unwrap();
    assert_eq!(got, slice(&bytes, 2 * MIB, 1000));
    wait_until("the second range was held", || {
        front.cache.extents_held() == (1, 2000)
    })
    .await;
    gate.add_permits(1);
    wait_until("the object was kept whole", || {
        front.cache.held() == (size, 1) && front.holds_partial(0)
    })
    .await;
    // The first fill read the rest as it was when it started, the second range in it: those
    // bytes twice, and nothing a third time.
    assert_eq!(front.logged.fetched_bytes(), size + 1000);
    let read = front.cache.open_read("cas/b/obj", None).await.unwrap();
    assert_eq!(whole(read.body).await.unwrap(), bytes);
}

// Catches: a fill that writes into an entry a delete through the cache removed while it read.
#[tokio::test]
async fn a_delete_through_the_cache_while_the_cells_are_filled_leaves_no_entry() {
    let front = Front::with("ranges-delete", |config| config.write_through = true);
    front.put("cas/b/obj", &pattern(3000)).await;
    let gate = front.logged.hold_read(1);
    let _ = front.range("cas/b/obj", 1000, 100).await.unwrap();
    wait_until("the fill asked for the rest", || {
        front.logged.parked.load(Ordering::SeqCst) == 1
    })
    .await;
    front.cache.delete("cas/b/obj").await.unwrap();
    assert_eq!(front.cache.extents_held(), (0, 0));
    gate.add_permits(1);
    wait_until("the fill ended", || front.holds_partial(0)).await;
    assert_eq!(front.cache.held(), (0, 0));
}

// Catches: a range answered by the version a write through the cache replaced while the GET was
// on its way, kept after the write dropped the key's entries, and then served as a hit.
#[tokio::test]
async fn a_range_whose_key_is_written_through_the_cache_while_it_is_read_keeps_nothing() {
    let front = Front::with("ranges-forgotten", |_| {});
    let bytes = pattern(3000);
    front.put("cas/b/obj", &bytes).await;
    let gate = front.logged.hold_read(0);
    let cache = front.cache.clone();
    let reading = tokio::spawn(async move {
        let span = Span::From {
            first: 1000,
            last: Some(1099),
        };
        let opened = cache.open_read("cas/b/obj", Some(span)).await.unwrap();
        whole(opened.body).await.unwrap()
    });
    wait_until("the range's GET was sent", || {
        front.logged.parked.load(Ordering::SeqCst) == 1
    })
    .await;
    front.cache.inner.forget("cas/b/obj");
    gate.add_permits(1);
    assert_eq!(reading.await.unwrap(), slice(&bytes, 1000, 100));
    assert!(front.holds_partial(0));
    assert_eq!(front.cache.held(), (0, 0));
    assert_eq!(front.logged.fetched(), vec![(1000, 100)]);
}

// Catches: a fill that writes into the directory after the cache lost its lock to another.
#[tokio::test]
async fn a_fill_whose_cache_loses_its_lock_while_it_reads_writes_nothing() {
    let front = Front::locked("ranges-lost", |_| {});
    front.put("cas/b/obj", &pattern(3000)).await;
    let gate = front.logged.hold_read(1);
    let _ = front.range("cas/b/obj", 1000, 100).await.unwrap();
    wait_until("the fill asked for the rest", || {
        front.logged.parked.load(Ordering::SeqCst) == 1
    })
    .await;
    std::fs::remove_file(front.cache.inner.config.path.join(".lock")).unwrap();
    assert_eq!(front.cache.tick().unwrap(), Tick::Lost);
    gate.add_permits(1);
    wait_until("the fill ended", || !front.cache.inner.extents.filling()).await;
    // The range recorded before is held; the bytes the fill read after are not, and no object is
    // whole.
    assert_eq!(front.cache.extents_held(), (1, 100));
    assert_eq!(front.cache.held(), (100, 0));
}

/// Asserts that with the one permit of `fill_socket_concurrency` taken, a range read still answers
/// its bytes, the fill of the cells around it gives up (counted as a `busy` failure, in
/// `tierstore_cache_extent_fill_failures_total`), reads nothing from the upstream and leaves the
/// entry with the range alone.
// Catches: a fill that waits on, or reads without, a permit of `fill_socket_concurrency`.
#[tokio::test]
async fn a_fill_with_no_socket_free_reads_nothing_and_keeps_the_range() {
    let front = Front::with("ranges-busy", |config| {
        config.fill_socket_concurrency = 1;
        config.fill_socket_wait = Duration::ZERO;
    });
    let bytes = pattern(3000);
    front.put("cas/b/obj", &bytes).await;
    let _taken = Arc::clone(&front.cache.inner.range_permits)
        .acquire_owned()
        .await
        .unwrap();
    let (_, got) = front.range("cas/b/obj", 1000, 100).await.unwrap();
    assert_eq!(got, slice(&bytes, 1000, 100));
    wait_until("the fill gave up", || {
        busy_fills(&front.cache) == 1 && !front.cache.inner.extents.filling()
    })
    .await;
    assert_eq!(busy_fills(&front.cache), 1);
    assert_eq!(front.cache.extents_held(), (1, 100));
    assert_eq!(front.logged.fetched(), vec![(1000, 100)]);
}

/// Asserts that the fill of the cells around a range reads the object by GETs of at most
/// `fill_chunk` bytes each (a chunk of 100 KiB here, over an object of 3 MiB and 1000 bytes read
/// at a range in its second cell), that more than one GET is made for the fill, and that the
/// fills end with the object whole in `obj/`, each byte fetched once.
// Catches: a fill that reads a cell in one GET, whatever `fill_chunk` says.
#[tokio::test]
async fn the_fill_of_the_cells_reads_by_gets_of_at_most_fill_chunk() {
    let chunk = 100 << 10;
    let front = Front::with("ranges-chunk", |config| config.fill_chunk = chunk);
    let size = 3 * MIB + 1000;
    let bytes = pattern(usize::try_from(size).unwrap());
    front.put("cas/b/segment", &bytes).await;
    let (offset, len) = (MIB + 100, 256 << 10);
    let (_, got) = front.range("cas/b/segment", offset, len).await.unwrap();
    assert_eq!(got, slice(&bytes, offset, len));
    wait_until("the object was kept whole", || {
        front.cache.held() == (size, 1) && front.holds_partial(0)
    })
    .await;
    let fetched = front.logged.fetched();
    // The answer to the range is one read of the range's own length; the others are the fill's.
    assert!(each_byte_once(fetched.clone(), size), "{fetched:?}");
    let fills: Vec<&(u64, u64)> = fetched
        .iter()
        .filter(|got| **got != (offset, len))
        .collect();
    assert!(fills.len() > 1, "{fetched:?}");
    assert!(fills.iter().all(|(_, len)| *len <= chunk), "{fetched:?}");
    let read = front.cache.open_read("cas/b/segment", None).await.unwrap();
    assert_eq!(whole(read.body).await.unwrap(), bytes);
}

// Catches: a fill that reads the cells around a range with no room for them.
#[tokio::test]
async fn a_fill_with_no_room_for_its_cells_reads_nothing_and_keeps_the_range() {
    let front = Front::with("ranges-full", |config| config.budget = 2000);
    let bytes = pattern(3000);
    front.put("cas/b/obj", &bytes).await;
    let skipped = read(&front.cache.counters().fills_skipped);
    let (_, got) = front.range("cas/b/obj", 1000, 1000).await.unwrap();
    assert_eq!(got, slice(&bytes, 1000, 1000));
    wait_until("the fill gave up", || {
        read(&front.cache.counters().fills_skipped) == skipped + 1
            && !front.cache.inner.extents.filling()
    })
    .await;
    assert_eq!(front.cache.extents_held(), (1, 1000));
    assert_eq!(front.logged.fetched(), vec![(1000, 1000)]);
}

// Catches: a fill that records the bytes of an answer that ended short of its range.
#[tokio::test]
async fn a_fill_whose_answer_ends_short_records_nothing() {
    let front = Front::with("ranges-short-fill", |_| {});
    front.put("cas/b/obj", &pattern(3000)).await;
    let gate = front.logged.hold_read(1);
    let _ = front.range("cas/b/obj", 1000, 100).await.unwrap();
    wait_until("the fill asked for the rest", || {
        front.logged.parked.load(Ordering::SeqCst) == 1
    })
    .await;
    front.logged.short.store(true, Ordering::SeqCst);
    gate.add_permits(1);
    wait_until("the fill ended", || !front.cache.inner.extents.filling()).await;
    assert_eq!(front.cache.extents_held(), (1, 100));
    assert_eq!(front.cache.held(), (100, 0));
}

// Catches: a fill that records its bytes into an entry dropped while it read, as an entry made
// after it under the same name would be.
#[tokio::test]
async fn a_fill_whose_entry_is_dropped_while_it_reads_records_nothing() {
    let front = Front::with("ranges-dropped", |_| {});
    front.put("cas/b/obj", &pattern(3000)).await;
    let gate = front.logged.hold_read(1);
    let _ = front.range("cas/b/obj", 1000, 100).await.unwrap();
    wait_until("the fill asked for the rest", || {
        front.logged.parked.load(Ordering::SeqCst) == 1
    })
    .await;
    front.cache.inner.drop_partial(&name_of("cas/b/obj").hex);
    gate.add_permits(1);
    wait_until("the fill ended", || front.holds_partial(0)).await;
    assert_eq!(front.cache.held(), (0, 0));
}

// Catches: a held range served without the check of old hits `revalidate_after` asks for, and a
// fill that takes a region with no gap for a whole object.
#[tokio::test]
async fn with_revalidate_after_a_held_range_is_read_from_the_upstream_again() {
    let (front, bytes) = five_cells("ranges-revalidate", |config| {
        config.revalidate_after = Some(std::time::Duration::from_secs(60));
    })
    .await;
    let fetched = front.logged.fetched_bytes();
    let (_, got) = front
        .range("cas/b/large", 5 * MIB + 300, 1000)
        .await
        .unwrap();
    assert_eq!(got, slice(&bytes, 5 * MIB + 300, 1000));
    assert_eq!(front.logged.fetched_bytes(), fetched + 1000);
    wait_until("the fill ended", || front.holds_partial(5 * MIB)).await;
    assert_eq!(front.cache.held(), (5 * MIB, 0));
}

// Catches: a range past the end of an object that has an entry answered from the entry.
#[tokio::test]
async fn a_range_past_the_end_of_an_object_with_an_entry_is_the_upstreams_answer() {
    let (front, _) = five_cells("ranges-past-end", |_| {}).await;
    let span = Span::From {
        first: 17 * MIB,
        last: None,
    };
    let opened = front
        .cache
        .open_read("cas/b/large", Some(span))
        .await
        .unwrap();
    assert_eq!(opened.window, Window::Unsatisfiable);
    assert_eq!(front.cache.extents_held(), (1, 5 * MIB));
}
