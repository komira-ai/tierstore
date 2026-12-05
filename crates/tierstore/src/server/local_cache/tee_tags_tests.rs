//! The tee over a store whose tags have the form of an MD5 (32 hex digits) and are not the MD5 of
//! the bytes, as S3 Express One Zone's are: the copy of a first read is kept, and the object is
//! read from the store once.
//!
//! The store here is a [`MemoryBackend`] with short tags: 32 hex digits of the SHA-256 of the
//! bytes, the form of an MD5 and never one; or the [`Paced`](super::Paced) store of the module
//! above, told its tags are no MD5s, whose bodies can end short or run long. What still holds such
//! a copy to the object its answer named: its size, and a key named by its content its name.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use bytes::Bytes;

use super::{Tee, drain, md5_of, set};
use crate::server::local_cache::metrics::{FailedFill, read};
use crate::server::local_cache::testing::{Rig, digest, pattern, until};
use crate::server::local_cache::{LocalCache, locked};
use crate::{Backend, Error, FaultyBackend, MemoryBackend, Op};

/// A cache over a [`MemoryBackend`] with short tags, counted by a [`FaultyBackend`].
struct Express {
    _rig: Rig,
    memory: Arc<MemoryBackend>,
    upstream: Arc<FaultyBackend>,
    cache: LocalCache,
}

impl Express {
    fn new(name: &str) -> Self {
        let rig = Rig::new(name);
        let mut config = rig.config.clone();
        config.path = rig.dir.path().join("tee");
        config.fill_chunk = 1 << 20;
        let memory = Arc::new(MemoryBackend::new().with_short_tags());
        let upstream = Arc::new(FaultyBackend::new(memory.clone()));
        let (disk, clock) = (rig.disk.clone(), rig.clock.clone());
        let cache = LocalCache::open(config, upstream.clone(), disk, clock).expect("a cache");
        Self {
            _rig: rig,
            memory,
            upstream,
            cache,
        }
    }

    async fn put(&self, key: &str, bytes: &[u8]) {
        let body = Bytes::copy_from_slice(bytes);
        self.memory.put(key, body).await.expect("a put");
    }

    /// The whole read of `key` through the front's call, collected.
    async fn read(&self, key: &str) -> Vec<u8> {
        let opened = self.cache.open_read(key, None).await.expect("an answer");
        drain(opened.body).await.expect("a whole body").concat()
    }

    /// Waits until no copy or fill of the cache runs.
    async fn settled(&self) {
        let idle = || locked(&self.cache.inner.flights).is_empty();
        until("the fills ended", idle).await;
    }
}

// Catches: the copy of a first read from a store whose 32-hex tags are not MD5s being dropped for
// a check it cannot pass, and the object read from the store a second time (a fill's HEAD, GET and
// HEAD) to be kept.
#[tokio::test]
async fn a_first_read_from_a_store_whose_tags_are_not_md5_keeps_its_copy_and_reads_once() {
    let express = Express::new("tee-tags-once");
    let bytes = pattern(1000);
    express.put("cas/b/obj", &bytes).await;
    let tag = express.memory.head("cas/b/obj").await.unwrap().tag;
    assert_eq!(tag.len(), 32, "{tag}");
    assert_ne!(tag, md5_of(&bytes));

    assert_eq!(express.read("cas/b/obj").await, bytes);
    until("the copy was kept", || {
        read(&express.cache.counters().fills) == 1
    })
    .await;
    express.settled().await;
    let counters = express.cache.counters();
    assert_eq!(read(&counters.fills_skipped), 0);
    assert_eq!(express.upstream.calls(Op::Get), 1);
    assert_eq!(express.upstream.calls(Op::Head), 0);
    assert_eq!(express.cache.held(), (1000, 1));

    // The second read is a hit: nothing more is asked of the store.
    assert_eq!(express.read("cas/b/obj").await, bytes);
    assert_eq!(read(&counters.hits), 1);
    assert_eq!(express.upstream.calls(Op::Get), 1);
    assert_eq!(express.upstream.calls(Op::Head), 0);
}

// Catches: a cache that answers the default (`true`) over an upstream whose tags are not MD5s.
#[tokio::test]
async fn a_cache_says_what_its_upstream_says_of_its_tags() {
    assert!(!Express::new("tee-tags-says").cache.tags_are_md5());
    assert!(Rig::new("tee-tags-says-md5").cache.tags_are_md5());
}

// Catches: a copy from a store whose tags are not MD5s kept without the check its tag cannot
// replace, of its size: a body that ends short of the size its answer said, or runs past it, is
// kept; or a whole one is checked against a tag of the form of an MD5 that is not its MD5.
#[tokio::test]
async fn a_copy_from_a_store_whose_tags_are_not_md5_is_kept_only_at_the_size_its_answer_said() {
    let tee = Tee::new("tee-tags-size");
    tee.paced.not_md5.store(true, Ordering::SeqCst);
    let bytes = pattern(1000);
    tee.put("cas/b/obj", &bytes).await;
    set(&tee.paced.tag, md5_of(b"other bytes"));

    tee.paced.short.store(true, Ordering::SeqCst);
    let short = tee.read("cas/b/obj").await;
    assert!(matches!(short, Err(Error::Unavailable(_))), "{short:?}");
    tee.settled().await;
    tee.paced.short.store(false, Ordering::SeqCst);
    tee.paced.long.store(true, Ordering::SeqCst);
    let long = tee.read("cas/b/obj").await;
    assert!(matches!(long, Err(Error::Unavailable(_))), "{long:?}");
    tee.settled().await;
    assert_eq!(tee.cache.held(), (0, 0));
    assert_eq!(read(&tee.counters().fills), 0);

    tee.paced.long.store(false, Ordering::SeqCst);
    assert_eq!(tee.read("cas/b/obj").await.unwrap(), bytes);
    until("the copy was kept", || read(&tee.counters().fills) == 1).await;
    tee.settled().await;
    assert_eq!(read(&tee.counters().fills_skipped), 0);
    assert_eq!(tee.upstream.calls(Op::Get), 3);
    assert_eq!(tee.upstream.calls(Op::Head), 0);
    assert_eq!(tee.cache.held(), (1000, 1));
}

// Catches: a key named by its content, read from a store whose tags are not MD5s, kept or given
// whole without its bytes hashing to its name. The store gives the body in one piece, so the error
// in place of its last piece is the error of the call.
#[tokio::test]
async fn a_key_named_by_its_content_from_such_a_store_is_still_checked_against_its_name() {
    let express = Express::new("tee-tags-name");
    let key = format!("cas/l/{}", digest(b"what the name says"));
    express.put(&key, &pattern(1000)).await;
    let error = express.cache.open_read(&key, None).await.err();
    assert!(matches!(error, Some(Error::Unavailable(_))), "{error:?}");
    express.settled().await;
    let counters = express.cache.counters();
    assert_eq!(counters.failures(FailedFill::HashMismatch), 1);
    assert_eq!(read(&counters.fills), 0);
    assert_eq!(express.cache.held(), (0, 0));
}
