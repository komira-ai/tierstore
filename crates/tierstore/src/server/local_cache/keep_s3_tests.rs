//! The copy a put leaves in the cache when the upstream is an S3 bucket (the loopback S3 service
//! of the tests): the tag of an object that the S3 backend made from parts is not an MD5, so the
//! tag in the sidecar is only right if it is the one the upstream gives in a HEAD.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt as _;
use futures::stream;
use objstore_s3::s3::fake::FakeS3;
use tierstore_testkit::dir::TestDir;
use tokio::sync::Semaphore;

use super::layout::{Sidecar, meta_path, name_of};
use super::metrics::read;
use super::testing::{digest, never_expires, pattern};
use super::{CacheConfig, LocalCache};
use crate::s3::{Addressing, Capabilities, Credentials, S3Config, S3Tuning};
use crate::server::local_cache::testing::FakeDisk;
use crate::{Backend, Error, FaultyBackend, Op, PartBody, PutClaim, S3Backend, TestClock};

/// A body of `bytes` in pieces of a mebibyte.
fn pieces(bytes: &[u8]) -> PartBody<'static> {
    let items: Vec<Result<Bytes, crate::Error>> = bytes
        .chunks(4 << 20)
        .map(|piece| Ok(Bytes::copy_from_slice(piece)))
        .collect();
    stream::iter(items).boxed()
}

/// The turns of the scheduler a test gives an event before it fails.
const SPINS: u32 = 1_000_000;

/// Waits, by giving up the thread, until the stage directory is empty: the writer of a copy that
/// was dropped is aborted and removes its file when the runtime next runs it.
async fn drained(config: &CacheConfig) {
    let stage = config.path.join(".stage");
    for _ in 0..SPINS {
        if std::fs::read_dir(&stage).unwrap().count() == 0 {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("after {SPINS} turns of the scheduler, the stage directory was not empty");
}

/// A cache of 64 MiB that keeps `cas/` and writes through, over a bucket of `s3`, and the backend
/// it writes to (to wait for the abort of a failed upload, which runs in a task of its own).
fn node(s3: &FakeS3, name: &str) -> (LocalCache, Arc<S3Backend>, CacheConfig, TestDir) {
    let dir = TestDir::under(std::env::temp_dir(), name);
    let policies = vec![("cas/".to_owned(), true)];
    let mut config = CacheConfig::new(dir.path().join("cache"), 64 << 20, policies);
    config.write_through = true;
    never_expires(&mut config);
    let clock = Arc::new(TestClock::new());
    let backend = s3_backend(s3);
    let cache = LocalCache::open(
        config.clone(),
        backend.clone(),
        Arc::new(FakeDisk::new()),
        clock,
    );
    (cache.unwrap(), backend, config, dir)
}

/// A backend over the bucket of the loopback S3 service, with `single_put_max` of 16 MiB.
fn s3_backend(s3: &FakeS3) -> Arc<S3Backend> {
    let store = S3Config {
        endpoint: s3.endpoint().to_owned(),
        region: "us-east-1".to_owned(),
        bucket: "tier-test".to_owned(),
        addressing: Addressing::Auto,
        ca_pem: None,
        credentials: Credentials::new("test-key", "test-secret"),
        capabilities: Capabilities::default(),
        connect_timeout: Duration::from_secs(5),
        request_timeout: Duration::from_secs(60),
        min_body_rate: None,
    };
    // A body over 16 MiB is a multipart upload (by default it is one PUT, up to 5 GiB), so that
    // these tests keep an object that S3 made from parts without writing 5 GiB.
    let tuning = S3Tuning {
        single_put_max: 16 << 20,
        ..S3Tuning::default()
    };
    Arc::new(S3Backend::new_tuned(store, tuning).unwrap())
}

/// Asserts that a put of a body over 16 MiB (which the S3 backend sends as a multipart upload)
/// and a put of a small one (one PUT) are each a local hit afterwards, with no call of the
/// upstream, and that the tag in each sidecar is the tag the upstream gives in a HEAD: for the
/// large object it is the tag of an object made of parts (it has a dash), which no hash of the
/// bytes could give. It fails on a keep that works the tag out from the bytes. The copy may queue
/// the whole body (`keep_queue_bytes`, and pieces of 4 MiB, fewer than the chunks the queue takes),
/// so a disk slower than the loopback upstream does not drop it as `slow`, which the test is not
/// about.
#[tokio::test]
async fn a_put_over_s3_is_kept_with_the_upstreams_tag_also_when_sent_as_parts() {
    let s3 = FakeS3::start().await;
    let backend = s3_backend(&s3);
    let upstream = Arc::new(FaultyBackend::new(backend.clone()));
    let dir = TestDir::under(std::env::temp_dir(), "tscache-keep-s3");
    let policies = vec![("cas/".to_owned(), true)];
    let mut config = CacheConfig::new(dir.path().join("cache"), 64 << 20, policies);
    config.write_through = true;
    config.keep_queue_bytes = 64 << 20;
    never_expires(&mut config);
    let clock = Arc::new(TestClock::new());
    let cache = LocalCache::open(
        config.clone(),
        upstream.clone(),
        Arc::new(FakeDisk::new()),
        clock,
    );
    let cache = cache.unwrap();

    let large = pattern(17 << 20);
    let small = pattern(3 << 20);
    for (key, bytes) in [("cas/b/parts", &large), ("cas/b/single", &small)] {
        let made = cache.put_stream(key, Some(bytes.len() as u64), pieces(bytes));
        assert_eq!(made.await, Ok(()), "{key}");
    }
    let stats = s3.stats();
    assert_eq!((stats.completed, stats.single_puts), (1, 1));
    assert!(stats.parts >= 2, "{stats:?}");

    for (key, bytes) in [("cas/b/parts", &large), ("cas/b/single", &small)] {
        let told = backend.head(key).await.unwrap();
        let path = meta_path(&config.path, &name_of(key).hex);
        let kept: Sidecar = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(kept.tag, told.tag, "{key}");
        assert_eq!(kept.size, bytes.len() as u64, "{key}");
        assert_eq!(kept.sha256, digest(bytes), "{key}");
    }
    let tag = backend.head("cas/b/parts").await.unwrap().tag;
    assert!(tag.contains('-'), "{tag}");

    let (gets, heads) = (upstream.calls(Op::Get), upstream.calls(Op::Head));
    assert_eq!(cache.get("cas/b/parts", None).await.unwrap(), large);
    assert_eq!(cache.get("cas/b/single", None).await.unwrap(), small);
    assert_eq!(
        (upstream.calls(Op::Get), upstream.calls(Op::Head)),
        (gets, heads)
    );
    assert_eq!(read(&cache.counters().hits), 2);
    assert_eq!(cache.held(), ((17 + 3) << 20, 2));
    assert_eq!(cache.inner.reserved.load(Ordering::SeqCst), 0);
    drained(&config).await;
}

/// Asserts that a put through the cache to an S3 upstream makes no HEAD, neither before the body
/// (with `head_before_put` left unset: the store refuses a key it holds by the put's own
/// `If-None-Match: *`) nor for the keep: the tag and the time of the kept object are those of the
/// answer to the put (the
/// `ETag`, and the time the cache's clock showed when the answer arrived, since S3's answer has no
/// `Last-Modified`), for a single PUT and for a multipart upload. The tag in each sidecar equals
/// the tag a later HEAD of the upstream gives (the multipart one has a dash, no hash of the bytes
/// could give it), and a HEAD and an open read through the cache give that tag with no call of the
/// upstream. Catches a cache that asks the upstream for the key before the put, or after it.
#[tokio::test]
async fn a_put_over_s3_makes_no_head_for_the_keep_and_keeps_the_upstreams_tag() {
    let s3 = FakeS3::start().await;
    let backend = s3_backend(&s3);
    let upstream = Arc::new(FaultyBackend::new(backend.clone()));
    let dir = TestDir::under(std::env::temp_dir(), "tscache-keep-s3-nohead");
    let policies = vec![("cas/".to_owned(), true)];
    let mut config = CacheConfig::new(dir.path().join("cache"), 64 << 20, policies);
    config.write_through = true;
    config.keep_queue_bytes = 64 << 20;
    never_expires(&mut config);
    let clock = Arc::new(TestClock::new());
    clock.advance(1_234_000);
    let cache = LocalCache::open(
        config.clone(),
        upstream.clone(),
        Arc::new(FakeDisk::new()),
        clock.clone(),
    );
    let cache = cache.unwrap();

    let large = pattern(17 << 20);
    let small = pattern(3 << 20);
    for (key, bytes) in [("cas/b/parts", &large), ("cas/b/single", &small)] {
        let made = cache.put_stream(key, Some(bytes.len() as u64), pieces(bytes));
        assert_eq!(made.await, Ok(()), "{key}");
    }
    assert_eq!(upstream.calls(Op::Head), 0);
    assert_eq!(read(&cache.counters().keeps_expired), 0);

    let heads = upstream.calls(Op::Head);
    for (key, bytes) in [("cas/b/parts", &large), ("cas/b/single", &small)] {
        let path = meta_path(&config.path, &name_of(key).hex);
        let kept: Sidecar = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(kept.size, bytes.len() as u64, "{key}");
        assert_eq!(kept.sha256, digest(bytes), "{key}");
        assert_eq!(kept.modified, clock.now(), "{key}");
        let head = cache.head(key).await.unwrap();
        assert_eq!(head.tag, kept.tag, "{key}");
        let opened = cache.open_read(key, None).await.unwrap();
        assert_eq!(opened.meta.tag, kept.tag, "{key}");
        drop(opened);
    }
    assert_eq!(upstream.calls(Op::Head), heads);
    assert_eq!(upstream.calls(Op::Get), 0);

    for key in ["cas/b/parts", "cas/b/single"] {
        let path = meta_path(&config.path, &name_of(key).hex);
        let kept: Sidecar = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(kept.tag, backend.head(key).await.unwrap().tag, "{key}");
    }
    assert!(backend.head("cas/b/parts").await.unwrap().tag.contains('-'));
    drained(&config).await;
}

/// Asserts that a put through the cache of a 20 MiB body to an S3 upstream with the default
/// settings is one PutObject and no multipart call (16 MiB parts, which is what it was, would be two
/// parts and a completion), and that the copy it leaves in the cache has the tag the upstream
/// gives, which for one PUT is the MD5 of the bytes (no dash).
#[tokio::test]
async fn a_put_over_s3_of_more_than_a_part_is_one_put_by_default() {
    let s3 = FakeS3::start().await;
    let store = S3Config {
        endpoint: s3.endpoint().to_owned(),
        region: "us-east-1".to_owned(),
        bucket: "tier-test".to_owned(),
        addressing: Addressing::Auto,
        ca_pem: None,
        credentials: Credentials::new("test-key", "test-secret"),
        capabilities: Capabilities::default(),
        connect_timeout: Duration::from_secs(5),
        request_timeout: Duration::from_secs(60),
        min_body_rate: None,
    };
    let backend = Arc::new(S3Backend::new(store).unwrap());
    let dir = TestDir::under(std::env::temp_dir(), "tscache-keep-s3-single");
    let policies = vec![("cas/".to_owned(), true)];
    let mut config = CacheConfig::new(dir.path().join("cache"), 64 << 20, policies);
    config.write_through = true;
    config.keep_queue_bytes = 64 << 20;
    never_expires(&mut config);
    let clock = Arc::new(TestClock::new());
    let cache = LocalCache::open(
        config.clone(),
        backend.clone(),
        Arc::new(FakeDisk::new()),
        clock,
    );
    let cache = cache.unwrap();

    let bytes = pattern(20 << 20);
    let made = cache.put_stream("cas/b/twenty", Some(bytes.len() as u64), pieces(&bytes));
    assert_eq!(made.await, Ok(()));
    let stats = s3.stats();
    assert_eq!(
        (
            stats.single_puts,
            stats.parts,
            stats.completed,
            stats.aborted
        ),
        (1, 0, 0, 0)
    );
    let told = backend.head("cas/b/twenty").await.unwrap();
    let path = meta_path(&config.path, &name_of("cas/b/twenty").hex);
    let kept: Sidecar = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(kept.tag, told.tag);
    assert!(!told.tag.contains('-'), "{}", told.tag);
    assert_eq!(cache.get("cas/b/twenty", None).await.unwrap(), bytes);
    drained(&config).await;
}

/// Asserts that a key named by its content whose body hashes to another name stores nothing at an
/// S3 upstream, for a body that goes as one PUT and for one that goes as a multipart upload: the
/// put is `BadDigest`, the bucket has no object, no upload is left open, none was completed, and
/// the cache has nothing. It fails if the S3 backend makes the object when the error comes with
/// the last chunk.
#[tokio::test]
async fn a_name_mismatch_stores_nothing_over_s3() {
    for (label, size) in [("single", 1usize << 20), ("parts", 17 << 20)] {
        let s3 = FakeS3::start().await;
        let (cache, backend, config, _dir) = node(&s3, &format!("tscache-keep-s3-bad-{label}"));
        let key = format!("cas/l/{}", digest(b"what the name says"));
        let bytes = pattern(size);
        let made = cache.put_stream(&key, Some(size as u64), pieces(&bytes));
        assert_eq!(
            made.await,
            Err(crate::Error::BadDigest(key.clone())),
            "{label}"
        );

        backend.cleanups_idle().await;
        assert_eq!(s3.keys(), Vec::<String>::new(), "{label}");
        assert_eq!(s3.incomplete_uploads(), 0, "{label}");
        let stats = s3.stats();
        assert_eq!((stats.single_puts, stats.completed), (0, 0), "{label}");
        // The multipart upload that was begun is aborted; a single PUT has nothing to abort.
        assert_eq!(stats.aborted, u64::from(size > 16 << 20), "{label}");
        assert_eq!(cache.held(), (0, 0), "{label}");
        assert_eq!(cache.inner.reserved.load(Ordering::SeqCst), 0, "{label}");
        drained(&config).await;
    }
}

/// Asserts that a body over 16 MiB that is cut part of the way through leaves no object and no
/// open upload at the upstream, and nothing in the cache or its stage directory.
#[tokio::test]
async fn a_cut_multipart_sized_body_leaves_nothing_over_s3() {
    let s3 = FakeS3::start().await;
    let backend = s3_backend(&s3);
    let upstream = backend.clone();
    let dir = TestDir::under(std::env::temp_dir(), "tscache-keep-s3-cut");
    let policies = vec![("cas/".to_owned(), true)];
    let mut config = CacheConfig::new(dir.path().join("cache"), 64 << 20, policies);
    config.write_through = true;
    never_expires(&mut config);
    let clock = Arc::new(TestClock::new());
    let cache = LocalCache::open(config.clone(), upstream, Arc::new(FakeDisk::new()), clock);
    let cache = cache.unwrap();

    let bytes = pattern(18 << 20);
    let mut items: Vec<Result<Bytes, crate::Error>> = bytes
        .chunks(1 << 20)
        .take(17)
        .map(|piece| Ok(Bytes::copy_from_slice(piece)))
        .collect();
    items.push(Err(crate::Error::Unavailable(
        "the client went away".to_owned(),
    )));
    let body: PartBody<'static> = stream::iter(items).boxed();
    let made = cache.put_stream("cas/b/cut", Some(18 << 20), body).await;
    assert!(made.is_err(), "{made:?}");

    backend.cleanups_idle().await;
    assert_eq!(s3.keys(), Vec::<String>::new());
    assert_eq!(s3.incomplete_uploads(), 0);
    assert_eq!(cache.held(), (0, 0));
    assert_eq!(cache.inner.reserved.load(Ordering::SeqCst), 0);
    drained(&config).await;
}

/// Asserts that a plain put through the cache over an S3 bucket replaces an object the bucket
/// holds, for a body sent as one PUT and for one sent as a multipart upload, with no HEAD (the
/// bucket is asked for nothing but the write), and that the copy the cache keeps has the tag the
/// bucket's answer to the write gave: the sidecar tag is what a later HEAD of the bucket gives
/// (the multipart one has a dash) and the tag the put answers, and the next read is the new bytes,
/// a hit with no call of the upstream. A create-only put of the same keys is still refused.
#[tokio::test]
async fn a_plain_put_over_s3_replaces_the_object_and_keeps_the_upstreams_tag_also_as_parts() {
    let s3 = FakeS3::start().await;
    let backend = s3_backend(&s3);
    let upstream = Arc::new(FaultyBackend::new(backend.clone()));
    let dir = TestDir::under(std::env::temp_dir(), "tscache-keep-s3-replace");
    let policies = vec![("cas/".to_owned(), true)];
    let mut config = CacheConfig::new(dir.path().join("cache"), 64 << 20, policies);
    config.write_through = true;
    config.keep_queue_bytes = 64 << 20;
    never_expires(&mut config);
    let clock = Arc::new(TestClock::new());
    let cache = LocalCache::open(
        config.clone(),
        upstream.clone(),
        Arc::new(FakeDisk::new()),
        clock,
    );
    let cache = cache.unwrap();

    let old_large = pattern(17 << 20);
    let old_small = pattern(3 << 20);
    let new_large: Vec<u8> = old_large.iter().rev().copied().collect();
    let new_small: Vec<u8> = old_small.iter().rev().copied().collect();
    for (key, bytes) in [("cas/b/parts", &old_large), ("cas/b/single", &old_small)] {
        let made = cache.put_stream(key, Some(bytes.len() as u64), pieces(bytes));
        assert_eq!(made.await, Ok(()), "{key}");
    }
    let (heads, before) = (upstream.calls(Op::Head), s3.stats());

    let claim = PutClaim::default();
    let mut answered = Vec::new();
    for (key, bytes) in [("cas/b/parts", &new_large), ("cas/b/single", &new_small)] {
        let len = Some(bytes.len() as u64);
        let made = cache.put_stream_replacing(key, len, pieces(bytes), &claim);
        let answer = made.await.unwrap();
        answered.push(answer.map(|answer| answer.tag));
    }
    let stats = s3.stats();
    assert_eq!(stats.completed, before.completed + 1);
    assert_eq!(stats.single_puts, before.single_puts + 1);
    assert_eq!(upstream.calls(Op::Head), heads);

    for (key, bytes) in [("cas/b/parts", &new_large), ("cas/b/single", &new_small)] {
        let path = meta_path(&config.path, &name_of(key).hex);
        let kept: Sidecar = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(kept.tag, backend.head(key).await.unwrap().tag, "{key}");
        assert_eq!(kept.sha256, digest(bytes), "{key}");
    }
    let told = [
        Some(backend.head("cas/b/parts").await.unwrap().tag),
        Some(backend.head("cas/b/single").await.unwrap().tag),
    ];
    assert_eq!(answered, told);
    assert!(backend.head("cas/b/parts").await.unwrap().tag.contains('-'));
    let gets = upstream.calls(Op::Get);
    assert_eq!(cache.get("cas/b/parts", None).await.unwrap(), new_large);
    assert_eq!(cache.get("cas/b/single", None).await.unwrap(), new_small);
    assert_eq!(upstream.calls(Op::Get), gets);
    for key in ["cas/b/parts", "cas/b/single"] {
        let again = cache.put_stream(key, Some(3), pieces(b"abc"));
        assert_eq!(
            again.await,
            Err(Error::AlreadyExists(key.to_owned())),
            "{key}"
        );
    }
    drained(&config).await;
}

/// A body that gives the first half of `bytes`, waits until the gate lets it go on, and then gives
/// the rest; `taken` counts the bodies whose first half the upstream has read.
fn held(bytes: Vec<u8>, gate: Arc<Semaphore>, taken: Arc<AtomicUsize>) -> PartBody<'static> {
    let rest = Bytes::copy_from_slice(&bytes[bytes.len() / 2..]);
    let first = Bytes::copy_from_slice(&bytes[..bytes.len() / 2]);
    let later = async move {
        let _ = taken.fetch_add(1, Ordering::SeqCst);
        gate.acquire().await.expect("the gate stays open").forget();
        Ok(rest)
    };
    stream::iter([Ok(first)]).chain(stream::once(later)).boxed()
}

/// Asserts that two create-only puts of one key through the cache to an S3 upstream, both under
/// way at once with no HEAD before them (`head_before_put` unset), have exactly one winner: one is
/// answered `Ok`, the other `AlreadyExists` (the store's `If-None-Match: *` decides), the object at
/// the upstream is the winner's bytes, and once its keep has ended the cache serves the winner's
/// bytes with no call of the upstream. Catches a cache whose put without a HEAD lets both win or
/// keeps the loser's copy.
#[tokio::test]
async fn two_create_only_puts_of_a_key_over_s3_at_once_have_one_winner() {
    let s3 = FakeS3::start().await;
    let backend = s3_backend(&s3);
    let upstream = Arc::new(FaultyBackend::new(backend.clone()));
    let dir = TestDir::under(std::env::temp_dir(), "tscache-keep-s3-race");
    let policies = vec![("cas/".to_owned(), true)];
    let mut config = CacheConfig::new(dir.path().join("cache"), 64 << 20, policies);
    config.write_through = true;
    never_expires(&mut config);
    let clock = Arc::new(TestClock::new());
    let cache = LocalCache::open(
        config.clone(),
        upstream.clone(),
        Arc::new(FakeDisk::new()),
        clock,
    );
    let cache = cache.unwrap();
    let (gate, taken) = (Arc::new(Semaphore::new(0)), Arc::new(AtomicUsize::new(0)));
    let (one, two) = (vec![1u8; 1 << 20], vec![2u8; 1 << 20]);
    let key = "cas/b/raced";
    let len = Some(1 << 20);
    let first = cache.put_stream(key, len, held(one.clone(), gate.clone(), taken.clone()));
    let second = cache.put_stream(key, len, held(two.clone(), gate.clone(), taken.clone()));
    let release = async {
        crate::server::local_cache::testing::until("both bodies are half sent", || {
            taken.load(Ordering::SeqCst) == 2
        })
        .await;
        gate.add_permits(2);
    };
    let (first, second, ()) = tokio::join!(first, second, release);
    let refused = Err(Error::AlreadyExists(key.to_owned()));
    let winner = match (&first, &second) {
        (Ok(()), lost) if *lost == refused => &one,
        (lost, Ok(())) if *lost == refused => &two,
        other => panic!("not one winner: {other:?}"),
    };
    assert_eq!(backend.get(key, None).await.unwrap(), &winner[..]);
    crate::server::local_cache::testing::until("the winner was kept", || cache.held().1 == 1).await;
    assert_eq!(upstream.calls(Op::Head), 0);
    let gets = upstream.calls(Op::Get);
    assert_eq!(cache.get(key, None).await.unwrap(), &winner[..]);
    assert_eq!(upstream.calls(Op::Get), gets);
    drained(&config).await;
}

/// Asserts that a put that names its SHA-256 (the put of a staged file of the file system) through
/// the cache to an S3 upstream makes no HEAD at all: none before it, and none for the keep, whose
/// sidecar has the tag of the answer to the PUT (the tag a later HEAD of the upstream gives) and
/// the digest the put named; the next read is a hit. Catches a keep that asks the upstream for the
/// tag the answer to its PUT already gave (the answer was dropped on the way to the cache).
#[tokio::test]
async fn a_put_that_names_its_sha256_over_s3_makes_no_head_and_keeps_the_puts_tag() {
    let s3 = FakeS3::start().await;
    let backend = s3_backend(&s3);
    let upstream = Arc::new(FaultyBackend::new(backend.clone()));
    let dir = TestDir::under(std::env::temp_dir(), "tscache-keep-s3-sha256");
    let policies = vec![("cas/".to_owned(), true)];
    let mut config = CacheConfig::new(dir.path().join("cache"), 64 << 20, policies);
    config.write_through = true;
    never_expires(&mut config);
    let clock = Arc::new(TestClock::new());
    let cache = LocalCache::open(
        config.clone(),
        upstream.clone(),
        Arc::new(FakeDisk::new()),
        clock,
    );
    let cache = cache.unwrap();

    let bytes = pattern(3 << 20);
    let (key, len) = ("cas/b/1/n/pack", bytes.len() as u64);
    let sha256 = crate::TreeDigest::of(&bytes);
    let made = cache
        .put_stream_sha256(key, len, pieces(&bytes), sha256)
        .await;
    assert_eq!(made.map(|put| put.outcome), Ok(crate::PutOutcome::Created));
    assert_eq!(upstream.calls(Op::Head), 0);
    assert_eq!(cache.held(), (len, 1));
    let path = meta_path(&config.path, &name_of(key).hex);
    let kept: Sidecar = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(kept.tag, backend.head(key).await.unwrap().tag);
    assert_eq!(kept.sha256, digest(&bytes));
    assert_eq!(cache.get(key, None).await.unwrap(), bytes);
    assert_eq!((upstream.calls(Op::Head), upstream.calls(Op::Get)), (0, 0));
    drained(&config).await;
}
