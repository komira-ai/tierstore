//! The tee over a store whose tags have the form of an MD5 (32 hex digits) and are not the MD5 of
//! the bytes, as S3 Express One Zone's are: the copy of a first read is kept, and the object is
//! read from the store once.
//!
//! The store here is a [`MemoryBackend`] with short tags: 32 hex digits of the SHA-256 of the
//! bytes, the form of an MD5 and never one.

use std::sync::Arc;

use bytes::Bytes;

use super::{drain, md5_of};
use crate::server::local_cache::metrics::read;
use crate::server::local_cache::testing::{Rig, pattern, until};
use crate::server::local_cache::{LocalCache, locked};
use crate::{Backend, FaultyBackend, MemoryBackend, Op};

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
