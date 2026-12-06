//! The local cache's directory `extents-v1`: a sparse file of an object's full size and a JSON
//! sidecar `<hex>.ext` that lists the filled ranges. The S3 front's range reads make the entries
//! (`docs/design/hot-tier-at-store-speed.md`, section 8). `obj/` holds whole objects only, so a
//! release that does not know the directory ignores it.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::StreamExt as _;
use tierstore::server::local_cache::{CacheConfig, LocalCache, SystemDisk};
use tierstore::{Backend, ByteRange, FaultyBackend, MemoryBackend, Op, Span, TestClock};
use tierstore_testkit::dir::TestDir;

const SIDECAR: &[u8] = include_bytes!("fixtures/cache_extents.json");
const SIDECAR_NEWER: &[u8] = include_bytes!("fixtures/cache_extents_newer.json");

const KEY: &str = "models/pack.bin";
const BODY: &[u8] = b"0123456789abcdef";
/// The SHA-256 of the key, which names the files of an object that is not named by its content.
const HEX: &str = "12b3b178996cd91e0e6dfd04499b007e2f3ac35fd4291836e55fa677a2051e99";
const MODIFIED: u64 = 1_790_000_000_000;

fn data_path(root: &Path) -> PathBuf {
    root.join("extents-v1").join("12").join("b3").join(HEX)
}

fn meta_path(root: &Path) -> PathBuf {
    root.join("extents-v1")
        .join("12")
        .join("b3")
        .join(format!("{HEX}.ext"))
}

/// The bytes of the data file the fixture entry has: `BODY` in its two ranges and zeros elsewhere.
fn data_bytes() -> Vec<u8> {
    let mut bytes = vec![0; BODY.len()];
    bytes[4..9].copy_from_slice(&BODY[4..9]);
    bytes[10..13].copy_from_slice(&BODY[10..13]);
    bytes
}

/// A directory whose entry by extents has `data_bytes()` as its file, with `sidecar` as its
/// sidecar.
fn directory_with(scratch: &Path, sidecar: &[u8]) -> PathBuf {
    let root = scratch.join("cache");
    fs::create_dir_all(data_path(&root).parent().unwrap()).unwrap();
    fs::write(data_path(&root), data_bytes()).unwrap();
    fs::write(meta_path(&root), sidecar).unwrap();
    root
}

/// A cache over `root`: one that holds the lock of the directory if `locked`, else one that takes
/// none and is read-write.
fn open(
    root: &Path,
    upstream: Arc<dyn Backend>,
    clock: Arc<TestClock>,
    locked: bool,
) -> LocalCache {
    let config = CacheConfig::new(root, 1 << 20, vec![("models/".to_owned(), true)]);
    open_with(config, upstream, clock, locked)
}

/// A cache of 100 bytes whose critical mark is 12 of them, so that the room for the fill of the
/// cells around a range of `BODY` is refused (11 bytes more than the range) while the range
/// itself is kept: a range read leaves an entry with that range alone.
fn open_tight(root: &Path, upstream: Arc<dyn Backend>, clock: Arc<TestClock>) -> LocalCache {
    let mut config = CacheConfig::new(root, 100, vec![("models/".to_owned(), true)]);
    config.critical = 12;
    open_with(config, upstream, clock, true)
}

fn open_with(
    config: CacheConfig,
    upstream: Arc<dyn Backend>,
    clock: Arc<TestClock>,
    locked: bool,
) -> LocalCache {
    if locked {
        LocalCache::open_locked(config, upstream, Arc::new(SystemDisk), clock).unwrap()
    } else {
        LocalCache::open(config, upstream, Arc::new(SystemDisk), clock).unwrap()
    }
}

/// An upstream that holds `BODY` at `KEY`, counting its calls.
async fn upstream(clock: &Arc<TestClock>) -> Arc<FaultyBackend> {
    let memory = Arc::new(MemoryBackend::with_clock(clock.clone()));
    memory.put(KEY, BODY.to_vec().into()).await.unwrap();
    Arc::new(FaultyBackend::new(memory))
}

/// The bytes of the read of `span` of `KEY` through `cache`, and the size its answer gave.
async fn range(cache: &LocalCache, first: u64, last: u64) -> (Vec<u8>, u64) {
    let span = Span::From {
        first,
        last: Some(last),
    };
    let opened = cache.open_read(KEY, Some(span)).await.unwrap();
    let mut body = opened.body;
    let mut bytes = Vec::new();
    while let Some(piece) = body.next().await {
        bytes.extend_from_slice(&piece.unwrap());
    }
    (bytes, opened.meta.size)
}

/// Yields to the runtime until `done`, for an event of a task of the cache that nothing else
/// says has happened; it fails after a bound of turns.
async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..20_000_000 {
        if done() {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("this never happened: {what}");
}

/// The fills of cells that gave up for want of room, as `/metricz` counts them.
fn no_room(cache: &LocalCache) -> u64 {
    let line = "tierstore_cache_extent_fill_failures_total{reason=\"no_space\"} ";
    let text = cache.metrics();
    let found = text.lines().find_map(|text| text.strip_prefix(line));
    found.unwrap().parse().unwrap()
}

/// Asserts that two range reads of the object make the entry of the fixture: the sparse file of
/// the object's size with the bytes of the two ranges at their own offsets and zeros elsewhere,
/// and the sidecar byte for byte, in the directories the hex of the key names, with the time of
/// the upstream's clock. Catches a renamed, removed or re-meant sidecar field, a changed name, or
/// a range written at another offset.
#[tokio::test]
async fn a_range_read_writes_the_entry_of_the_fixture() {
    let scratch = TestDir::under(env!("CARGO_TARGET_TMPDIR"), "stored-extents-write");
    let clock = Arc::new(TestClock::new());
    clock.set(MODIFIED);
    let root = scratch.path().join("cache");
    let cache = open_tight(&root, upstream(&clock).await, clock);
    assert_eq!(range(&cache, 4, 8).await, (BODY[4..9].to_vec(), 16));
    until("the first fill of cells gave up", || no_room(&cache) == 1).await;
    assert_eq!(range(&cache, 10, 12).await, (BODY[10..13].to_vec(), 16));
    until("the second fill of cells gave up", || no_room(&cache) == 2).await;
    assert_eq!(cache.held(), (8, 0));
    assert_eq!(fs::read(meta_path(&root)).unwrap(), SIDECAR);
    assert_eq!(fs::read(data_path(&root)).unwrap(), data_bytes());
}

/// Asserts that a cache that opens over a directory holding the entry of the fixture reads it:
/// 8 bytes held by one entry and no object; that a read of a held range is answered from the
/// entry (the upstream is not asked), by the S3 front's call and by an ordinary ranged read, with
/// the object's size; and that a read of a range that is not held, and one of the whole object,
/// give the upstream's bytes, never the hole.
#[tokio::test]
async fn a_cache_reads_the_entry_of_the_fixture_and_never_serves_a_hole() {
    let scratch = TestDir::under(env!("CARGO_TARGET_TMPDIR"), "stored-extents-read");
    let root = directory_with(scratch.path(), SIDECAR);
    let clock = Arc::new(TestClock::new());
    let upstream = upstream(&clock).await;
    let cache = open(&root, upstream.clone(), clock, false);

    assert_eq!(cache.held(), (8, 0));
    assert_eq!(range(&cache, 5, 7).await, (b"567".to_vec(), 16));
    assert_eq!(
        cache.get(KEY, Some(ByteRange::new(5, 3))).await.unwrap(),
        "567"
    );
    assert_eq!(upstream.calls(Op::Get), 0);
    assert_eq!(
        cache.get(KEY, Some(ByteRange::new(0, 4))).await.unwrap(),
        "0123"
    );
    assert_eq!(cache.get(KEY, None).await.unwrap(), BODY);
    assert!(upstream.calls(Op::Get) > 0);
}

/// Asserts that a sidecar with a field this reader does not know is read as the fixture is, and
/// that one whose ranges are damaged (out of order) is not an entry: the files are removed.
#[tokio::test]
async fn an_added_field_is_read_and_a_damaged_list_is_removed() {
    let scratch = TestDir::under(env!("CARGO_TARGET_TMPDIR"), "stored-extents-newer");
    let root = directory_with(scratch.path(), SIDECAR_NEWER);
    let clock = Arc::new(TestClock::new());
    let cache = open(&root, upstream(&clock).await, clock.clone(), false);
    assert_eq!(cache.held(), (8, 0));
    drop(cache);

    let text = String::from_utf8(SIDECAR.to_vec()).unwrap();
    let damaged = text.replace("[[4,5],[10,3]]", "[[10,3],[4,5]]");
    let scratch = TestDir::under(env!("CARGO_TARGET_TMPDIR"), "stored-extents-damaged");
    let root = directory_with(scratch.path(), damaged.as_bytes());
    let cache = open(&root, upstream(&clock).await, clock, false);
    assert_eq!(cache.held(), (0, 0));
    assert!(!data_path(&root).exists());
    assert!(!meta_path(&root).exists());
}

/// Asserts that the release before the extents reads the directory this one wrote: a cache that
/// holds a whole object and an entry by extents keeps the whole object's two files in `obj/` and
/// the entry's two only in `extents-v1/`, so a scan of `obj/` (which is all that release does)
/// finds the whole object and nothing it would take for another; and that this release reads
/// a directory of the earlier one, which has no `extents-v1/`, and makes none until a range is kept.
#[tokio::test]
async fn obj_holds_only_whole_objects_and_extents_v1_is_made_when_used() {
    let scratch = TestDir::under(env!("CARGO_TARGET_TMPDIR"), "stored-extents-beside");
    let clock = Arc::new(TestClock::new());
    let upstream = upstream(&clock).await;
    upstream
        .put("models/other.bin", "hello".into())
        .await
        .unwrap();
    let root = scratch.path().join("cache");
    let cache = open_tight(&root, upstream, clock);
    assert_eq!(cache.get("models/other.bin", None).await.unwrap(), "hello");
    assert!(!root.join("extents-v1").exists());
    assert_eq!(range(&cache, 4, 8).await, (BODY[4..9].to_vec(), 16));
    until("the fill of cells gave up", || no_room(&cache) == 1).await;

    let mut in_obj = names_under(&root.join("obj"));
    in_obj.sort();
    assert_eq!(in_obj.len(), 2);
    assert!(in_obj[0].ends_with(".meta") != in_obj[1].ends_with(".meta"));
    assert!(in_obj.iter().all(|name| !name.contains(HEX)));
    let mut in_extents = names_under(&root.join("extents-v1"));
    in_extents.sort();
    assert_eq!(in_extents, [HEX.to_owned(), format!("{HEX}.ext")]);
}

/// The file names under `dir`, at any depth.
fn names_under(dir: &Path) -> Vec<String> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            names.extend(names_under(&path));
        } else {
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    names
}
