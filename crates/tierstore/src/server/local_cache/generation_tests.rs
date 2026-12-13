//! The puts that write a generation and the deletes on a tag, through a cache that writes through
//! to one S3 bucket (the loopback S3 service of the tests): each goes to the upstream's own call,
//! the cache forgets the key before and after it, and so never serves the object that was replaced
//! or deleted.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt as _;
use futures::stream;
use objstore_s3::ObjectKey;
use objstore_s3::s3::fake::FakeS3;
use tierstore_testkit::dir::TestDir;

use super::testing::never_expires;
use super::{CacheConfig, LocalCache};
use crate::s3::{Addressing, Capabilities, Credentials, S3Config};
use crate::server::local_cache::testing::FakeDisk;
use crate::{
    Backend, Error, FaultyBackend, MemoryBackend, PartBody, PutCondition, S3Backend, TestClock,
};

/// The metadata the generation is kept as.
const GENERATION_META: &str = "x-amz-meta-tierstore-generation";

/// A cache in `dir` that keeps `cas/` over `upstream`, writing through as `writes` says.
fn cache_over(upstream: Arc<dyn Backend>, dir: &TestDir, writes: bool) -> LocalCache {
    let policies = vec![("cas/".to_owned(), true)];
    let mut config = CacheConfig::new(dir.path().join("cache"), 64 << 20, policies);
    config.write_through = writes;
    never_expires(&mut config);
    let clock = Arc::new(TestClock::new());
    LocalCache::open(config, upstream, Arc::new(FakeDisk::new()), clock).unwrap()
}

/// A backend over a bucket of `s3`.
fn bucket(s3: &FakeS3) -> S3Backend {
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
    S3Backend::new(store).unwrap()
}

/// A body of one chunk.
fn once(bytes: &'static [u8]) -> PartBody<'static> {
    stream::once(async move { Ok(Bytes::from_static(bytes)) }).boxed()
}

/// The generation the bucket keeps for `key`.
fn kept(s3: &FakeS3, key: &str) -> Option<String> {
    s3.object_meta(&ObjectKey::new(key).unwrap(), GENERATION_META)
}

/// Asserts that a put that writes a generation goes to the upstream as it is, create-only and on a
/// tag, so that the bucket keeps the generation; that the answers of the upstream (a key that
/// exists, another tag, no object) are passed on and leave the object; and that a cache that kept
/// the old copy serves the new bytes after the put, not the old.
/// Catches: a cache that answers `Unsupported`, and one that serves the copy it kept before the
/// replacement.
#[tokio::test]
async fn a_generation_put_goes_to_the_upstream_and_the_cache_forgets_the_old_copy() {
    let s3 = FakeS3::start().await;
    let dir = TestDir::under(std::env::temp_dir(), "tscache-generation-put");
    let cache = cache_over(Arc::new(bucket(&s3)), &dir, true);
    let key = "cas/b/k";
    let absent = PutCondition::Absent;
    let made = cache.put_stream_generation(key, Some(3), once(b"old"), absent, 2);
    let old = made.await.unwrap();
    assert_eq!(kept(&s3, key).as_deref(), Some("2"));
    assert_eq!(
        cache.get(key, None).await.unwrap(),
        Bytes::from_static(b"old")
    );

    let again = cache.put_stream_generation(key, Some(3), once(b"dup"), absent, 3);
    assert_eq!(again.await, Err(Error::AlreadyExists(key.to_owned())));
    let wrong = PutCondition::Tag("not-the-tag");
    let refused = cache.put_stream_generation(key, Some(3), once(b"bad"), wrong, 3);
    assert_eq!(
        refused.await,
        Err(Error::PreconditionFailed(key.to_owned()))
    );
    let none = PutCondition::Tag(&old);
    let missing = cache.put_stream_generation("cas/b/none", Some(3), once(b"bad"), none, 3);
    assert_eq!(missing.await, Err(Error::NotFound("cas/b/none".to_owned())));
    assert_eq!(kept(&s3, key).as_deref(), Some("2"));
    assert_eq!(
        cache.get(key, None).await.unwrap(),
        Bytes::from_static(b"old")
    );

    let on_tag = PutCondition::Tag(&old);
    let swapped = cache.put_stream_generation(key, Some(3), once(b"new"), on_tag, 4);
    let new = swapped.await.unwrap();
    assert_eq!(kept(&s3, key).as_deref(), Some("4"));
    assert_eq!(
        cache.get(key, None).await.unwrap(),
        Bytes::from_static(b"new")
    );
    assert_eq!(bucket(&s3).head(key).await.unwrap().tag, new);
}

/// Asserts that a delete on a tag goes to the upstream's own call: another tag is refused and the
/// object stays, and the right tag deletes it, after which the cache serves nothing for the key
/// though it kept a copy.
/// Catches: a delete on a tag that leaves the cache's copy to be served.
#[tokio::test]
async fn a_delete_on_a_tag_goes_to_the_upstream_and_the_cache_forgets_the_copy() {
    let s3 = FakeS3::start().await;
    let dir = TestDir::under(std::env::temp_dir(), "tscache-generation-delete");
    let cache = cache_over(Arc::new(bucket(&s3)), &dir, true);
    let key = "cas/b/d";
    cache.put_stream(key, Some(3), once(b"old")).await.unwrap();
    assert_eq!(
        cache.get(key, None).await.unwrap(),
        Bytes::from_static(b"old")
    );
    let tag = bucket(&s3).head(key).await.unwrap().tag;

    let wrong = cache.delete_if_match(key, "not-the-tag").await;
    assert_eq!(wrong, Err(Error::PreconditionFailed(key.to_owned())));
    assert_eq!(
        cache.get(key, None).await.unwrap(),
        Bytes::from_static(b"old")
    );
    cache.delete_if_match(key, &tag).await.unwrap();
    let gone = cache.get(key, None).await;
    assert!(matches!(gone, Err(Error::NotFound(_))), "{gone:?}");
    assert!(s3.keys().is_empty(), "{:?}", s3.keys());
}

/// Asserts that a cache that does not write through refuses both calls as a read cache
/// (`Unsupported`), and one that does refuses them for a key a storage node keeps for itself
/// (`Reserved`); the bucket is sent nothing and keeps the object as it was.
#[tokio::test]
async fn a_read_cache_and_a_reserved_key_refuse_the_generation_put_and_the_delete_on_a_tag() {
    let s3 = FakeS3::start().await;
    let dir = TestDir::under(std::env::temp_dir(), "tscache-generation-refused");
    let read_dir = TestDir::under(std::env::temp_dir(), "tscache-generation-refused-read");
    let writing = cache_over(Arc::new(bucket(&s3)), &dir, true);
    writing
        .put_stream("cas/b/k", Some(3), once(b"old"))
        .await
        .unwrap();
    let reading = cache_over(Arc::new(bucket(&s3)), &read_dir, false);
    let read_cache = Error::Unsupported("this tierstore is a read cache".to_owned());
    let absent = PutCondition::Absent;
    let put = reading.put_stream_generation("cas/b/n", Some(3), once(b"new"), absent, 1);
    assert_eq!(put.await, Err(read_cache.clone()));
    assert_eq!(
        reading.delete_if_match("cas/b/k", "t").await,
        Err(read_cache)
    );

    let reserved = "_journal/k";
    let put = writing.put_stream_generation(reserved, Some(3), once(b"new"), absent, 1);
    assert_eq!(put.await, Err(Error::Reserved(reserved.to_owned())));
    let deleted = writing.delete_if_match(reserved, "t").await;
    assert_eq!(deleted, Err(Error::Reserved(reserved.to_owned())));
    assert_eq!(s3.keys(), ["cas/b/k".to_owned()]);
}

/// Asserts that the cache says an upstream deletes conditionally as its upstream does: a memory
/// bucket does, one that is made not to and an S3 bucket left at its default do not, and an S3
/// bucket set to send `If-Match` with the DELETE does.
#[tokio::test]
async fn a_cache_deletes_conditionally_as_its_upstream_does() {
    let dir = TestDir::under(std::env::temp_dir(), "tscache-generation-conditional");
    let s3 = FakeS3::start().await;
    let memory: Arc<dyn Backend> = Arc::new(MemoryBackend::new());
    let unjudged = FaultyBackend::new(memory.clone()).without_conditional_delete();
    let on = bucket(&s3).with_conditional_delete(true);
    let upstreams: [(Arc<dyn Backend>, bool); 4] = [
        (memory, true),
        (Arc::new(unjudged), false),
        (Arc::new(bucket(&s3)), false),
        (Arc::new(on), true),
    ];
    for (n, (upstream, says)) in upstreams.into_iter().enumerate() {
        let own = TestDir::under(dir.path(), &format!("c{n}"));
        let cache = cache_over(upstream, &own, true);
        assert_eq!(cache.deletes_conditionally(), says, "{n}");
    }
}
