//! Whether a backend's tags of the form of an MD5 are MD5s ([`Backend::tags_are_md5`]): a memory
//! bucket with short tags (32 hex digits of a SHA-256) says not, the proxy says so only when both
//! of its tiers do and it does not show write tokens as its tags (`hot_store.stable_etags`), and a
//! wrapper says what the backend it wraps says.

use std::sync::Arc;

use crate::{Backend, CachedStore, FaultyBackend, MemoryBackend, Proxy, ProxyConfig, TestClock};

/// A memory bucket, with short tags if `short`.
fn memory(short: bool) -> Arc<dyn Backend> {
    let bucket = MemoryBackend::new();
    let bucket = if short {
        bucket.with_short_tags()
    } else {
        bucket
    };
    Arc::new(bucket)
}

// Catches: a memory bucket whose short tags are taken for MD5s, or whose full ones are not.
#[test]
fn a_memory_bucket_with_short_tags_says_its_tags_are_not_md5() {
    assert!(MemoryBackend::new().tags_are_md5());
    assert!(!MemoryBackend::new().with_short_tags().tags_are_md5());
}

// Catches: a proxy over a hot tier whose tags are not MD5s (S3 Express One Zone) saying its tags
// are, and one that asks only one of its tiers.
#[tokio::test]
async fn a_proxy_says_its_tags_are_md5_only_when_both_tiers_do() {
    let cases = [
        (false, false, true),
        (true, false, false),
        (false, true, false),
        (true, true, false),
    ];
    for (short_hot, short_cold, md5) in cases {
        let config = ProxyConfig::new("p1", 1 << 20, Arc::new(TestClock::new()));
        let proxy = Proxy::open(memory(short_hot), memory(short_cold), config).await;
        let proxy = proxy.expect("a proxy");
        let case = format!("short hot {short_hot}, short cold {short_cold}");
        assert_eq!(proxy.tags_are_md5(), md5, "{case}");
    }
}

// Catches: a proxy that shows write tokens (32 hex digits, of the form of an MD5) saying its tags
// are MD5s, so that a local cache in front of it would check a body against a token and drop every
// first read; and the answer changed where the setting is on but tokens are not shown (a hot tier
// that keeps no write tokens).
#[tokio::test]
async fn a_proxy_that_shows_write_tokens_says_its_tags_are_not_md5() {
    let tokenless = || -> Arc<dyn Backend> {
        Arc::new(FaultyBackend::new(memory(false)).without_write_tokens())
    };
    let cases = [
        (false, memory(false), true),
        (true, memory(false), false),
        (true, tokenless(), true),
    ];
    for (stable_etags, hot, md5) in cases {
        let mut config = ProxyConfig::new("p1", 1 << 20, Arc::new(TestClock::new()));
        config.marks_put.stable_etags = stable_etags;
        let proxy = Proxy::open(hot, memory(false), config).await;
        let proxy = proxy.expect("a proxy");
        assert_eq!(
            proxy.tags_are_md5(),
            md5,
            "stable_etags {stable_etags}, md5 {md5}"
        );
    }
}

// Catches: a wrapper that answers the default (`true`) over a backend whose tags are not MD5s.
#[test]
fn a_wrapper_says_what_the_backend_it_wraps_says_of_its_tags() {
    for short in [false, true] {
        assert_eq!(FaultyBackend::new(memory(short)).tags_are_md5(), !short);
        let cached = CachedStore::new(memory(short), 1 << 20);
        assert_eq!(cached.tags_are_md5(), !short);
    }
}
