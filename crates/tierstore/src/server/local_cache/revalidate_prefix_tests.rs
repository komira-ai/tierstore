//! `revalidate_after` of a policy, over two nodes whose caches write through to one upstream: what a
//! read on the node whose plain put lost returns, under a prefix that checks every hit, under one
//! that checks after a while, under one with no setting, and for an object named by its hash, which
//! is never checked; and that a front GET of a hit is one check. Time is the rig's clock, moved by
//! hand; no test waits for a real time.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::{StreamExt as _, stream};

use super::metrics::Revalidated;
use super::stream::whole;
use super::testing::{FakeDisk, Rig, digest, settled};
use super::{CacheConfig, LocalCache};
use crate::{Backend, ByteRange, Op, PartBody, PutClaim, Span, Window};

/// The key the two nodes write.
const KEY: &str = "cas/b/obj";

/// The seconds of the longer setting below, in milliseconds.
const AFTER_MS: u64 = 60_000;

/// What node A puts first, and node B after it: B's is the version the upstream keeps.
const LOST: &[u8] = b"node a";
const WON: &[u8] = b"node b, last";

/// Two nodes over one upstream and one clock: the rig's cache (node A) and a cache of its own
/// directory (node B), both writing through, with the policy `cas/` kept and the settings
/// `change` makes.
struct Nodes {
    rig: Rig,
    b: LocalCache,
}

impl Nodes {
    fn new(name: &str, change: impl Fn(&mut CacheConfig)) -> Self {
        let rig = Rig::with(name, |config| {
            config.write_through = true;
            change(config);
        });
        let mut config = rig.config.clone();
        config.path = rig.dir.path().join("node-b");
        let upstream: Arc<dyn Backend> = rig.upstream.clone();
        let b = LocalCache::open(
            config,
            upstream,
            Arc::new(FakeDisk::new()),
            rig.clock.clone(),
        );
        Self {
            rig,
            b: b.expect("node B"),
        }
    }

    /// Node A's cache.
    fn a(&self) -> &LocalCache {
        &self.rig.cache
    }

    /// The GETs and HEADs the upstream has had, from either node.
    fn calls(&self) -> (u64, u64) {
        (self.rig.calls(Op::Get), self.rig.calls(Op::Head))
    }

    /// How many of node A's checks found `found`.
    fn found(&self, found: Revalidated) -> u64 {
        self.a().counters().revalidations(found)
    }

    /// Node A puts [`LOST`] and node B then puts [`WON`] to `key`, each a plain put that keeps its
    /// copy: the upstream holds B's, and A still holds its own.
    async fn race(&self, key: &str) {
        let (a, b) = (self.a().held(), self.b.held());
        plain(self.a(), key, LOST).await;
        plain(&self.b, key, WON).await;
        let upstream = self.rig.tamper.memory.get(key, None).await.unwrap();
        assert_eq!(upstream, WON);
        assert_eq!(self.a().held(), (a.0 + LOST.len() as u64, a.1 + 1));
        assert_eq!(self.b.held(), (b.0 + WON.len() as u64, b.1 + 1));
    }
}

/// A body of one chunk holding `bytes`.
fn body(bytes: &[u8]) -> PartBody<'static> {
    let chunk = Bytes::copy_from_slice(bytes);
    stream::once(async move { Ok(chunk) }).boxed()
}

/// A plain put of `bytes` to `key` through `cache`, which the upstream accepts.
async fn plain(cache: &LocalCache, key: &str, bytes: &[u8]) {
    let len = Some(bytes.len() as u64);
    let claim = PutClaim::default();
    let answered = cache.put_stream_replacing(key, len, body(bytes), &claim);
    answered.await.expect("the upstream takes the put");
}

/// A way to set the cache's settings, named for the test's messages.
type Setting = (&'static str, fn(&mut CacheConfig));

/// The settings of a policy `cas/` that checks every hit, set on the policy and, as the default of
/// every prefix without one, on the cache.
fn every_hit() -> [Setting; 2] {
    [
        ("policy", |config: &mut CacheConfig| {
            config.revalidate_prefixes = vec![("cas/".to_owned(), Duration::ZERO)];
        }),
        ("cache", |config: &mut CacheConfig| {
            config.revalidate_after = Some(Duration::ZERO);
        }),
    ]
}

/// Asserts that on the node whose plain put lost, a read is the winner's bytes at once, in the
/// millisecond of the race, where the key's prefix checks every hit, whether the policy says so or
/// the cache's setting does for a policy with none: the GET and the HEAD each send one HEAD that
/// finds the other version, the copy is dropped and read again, and each later hit sends one HEAD
/// that finds it the same and is served from the disk.
#[tokio::test]
async fn the_node_whose_put_lost_reads_the_winner_at_once_where_every_hit_is_checked() {
    for (by, change) in every_hit() {
        let nodes = Nodes::new(&format!("tscache-rvp-zero-{by}"), change);
        nodes.race(KEY).await;
        let (gets, heads) = nodes.calls();
        assert_eq!(
            nodes.a().head(KEY).await.unwrap().size,
            WON.len() as u64,
            "{by}"
        );
        assert_eq!(nodes.calls(), (gets, heads + 1), "{by}");
        assert_eq!(nodes.a().held(), (0, 0), "{by}");
        assert_eq!(nodes.a().get(KEY, None).await.unwrap(), WON, "{by}");
        assert_eq!(nodes.found(Revalidated::Changed), 1, "{by}");

        let (gets, heads) = nodes.calls();
        for hit in 1..=2 {
            assert_eq!(nodes.a().get(KEY, None).await.unwrap(), WON, "{by}");
            assert_eq!(nodes.calls(), (gets, heads + hit), "{by}");
            assert_eq!(nodes.found(Revalidated::Same), hit, "{by}");
        }
    }
}

/// Asserts that on the node whose plain put lost, a read under a prefix whose policy sets a longer
/// `revalidate_after` is its own copy, served with no request upstream, until the setting has
/// passed since its put, and the winner's bytes after: the policy's setting is the one that
/// counts, not the cache's `0s`.
#[tokio::test]
async fn the_node_whose_put_lost_reads_its_own_copy_until_its_prefix_setting_passes() {
    let nodes = Nodes::new("tscache-rvp-longer", |config| {
        config.revalidate_after = Some(Duration::ZERO);
        let after = Duration::from_millis(AFTER_MS);
        config.revalidate_prefixes = vec![("cas/".to_owned(), after)];
    });
    nodes.race(KEY).await;
    let before = nodes.calls();
    assert_eq!(nodes.a().get(KEY, None).await.unwrap(), LOST);
    nodes.rig.clock.advance(AFTER_MS);
    assert_eq!(nodes.a().get(KEY, None).await.unwrap(), LOST);
    let range = Some(ByteRange::new(1, 3));
    assert_eq!(nodes.a().get(KEY, range).await.unwrap(), LOST[1..4]);
    assert_eq!(nodes.a().head(KEY).await.unwrap().size, LOST.len() as u64);
    assert_eq!(nodes.calls(), before);

    nodes.rig.clock.advance(1);
    assert_eq!(nodes.a().get(KEY, None).await.unwrap(), WON);
    assert_eq!(nodes.found(Revalidated::Changed), 1);
}

/// Asserts that with no setting on the cache or on the key's policy, the node whose plain put lost
/// reads its own copy however old it is, with no request upstream, as before the key (the
/// default, which the farm's files keep), while a key of another policy that sets `0s` is checked
/// on the same node: a setting reaches its own prefix only.
#[tokio::test]
async fn with_no_setting_for_its_prefix_the_node_whose_put_lost_reads_its_own_copy() {
    let nodes = Nodes::new("tscache-rvp-unset", |config| {
        config.policies.push(("tools/".to_owned(), true));
        config.revalidate_prefixes = vec![("tools/".to_owned(), Duration::ZERO)];
    });
    nodes.race(KEY).await;
    nodes.race("tools/obj").await;
    let before = nodes.calls();
    nodes.rig.clock.advance(u64::MAX / 2);
    assert_eq!(nodes.a().get(KEY, None).await.unwrap(), LOST);
    assert_eq!(nodes.a().head(KEY).await.unwrap().size, LOST.len() as u64);
    assert_eq!(nodes.calls(), before);

    assert_eq!(nodes.a().get("tools/obj", None).await.unwrap(), WON);
    assert_eq!(nodes.found(Revalidated::Changed), 1);
}

/// Asserts that the setting of the policy `""` is the setting of the keys that policy decides for,
/// and not of a key of a longer policy that holds it too: under `""` with `0s` and `cas/` with
/// none, a key under `cas/` is not checked and a key under neither is.
#[tokio::test]
async fn the_setting_of_the_empty_prefix_does_not_reach_a_key_of_a_longer_policy() {
    let nodes = Nodes::new("tscache-rvp-empty", |config| {
        config.policies.push((String::new(), true));
        config.revalidate_prefixes = vec![(String::new(), Duration::ZERO)];
    });
    nodes.race(KEY).await;
    nodes.race("other/obj").await;
    let before = nodes.calls();
    assert_eq!(nodes.a().get(KEY, None).await.unwrap(), LOST);
    assert_eq!(nodes.calls(), before);
    assert_eq!(nodes.a().get("other/obj", None).await.unwrap(), WON);
    assert_eq!(nodes.found(Revalidated::Changed), 1);
}

/// Asserts that a hit of an object named by its hash (`cas/l/<sha256>`, the default folder) sends
/// no request upstream, by GET, ranged GET, HEAD or front GET, however old, while the cache and its
/// policy both say `0s`; and that a key in the same folder that is not named by its hash
/// (`cas/l2/<sha256>`) is checked: only the objects named by their hash are spared.
#[tokio::test]
async fn a_hit_of_an_object_named_by_its_hash_sends_no_request_upstream() {
    let bytes = b"bytes named by their hash";
    let named = format!("cas/l/{}", digest(bytes));
    let other = format!("cas/l2/{}", digest(bytes));
    for (by, change) in every_hit() {
        let nodes = Nodes::new(&format!("tscache-rvp-named-{by}"), change);
        for node in [nodes.a(), &nodes.b] {
            plain(node, &named, bytes).await;
            plain(node, &other, bytes).await;
        }
        let before = nodes.calls();
        nodes.rig.clock.advance(AFTER_MS);
        for _ in 0..2 {
            assert_eq!(
                nodes.a().get(&named, None).await.unwrap(),
                &bytes[..],
                "{by}"
            );
            let range = Some(ByteRange::new(6, 5));
            assert_eq!(
                nodes.a().get(&named, range).await.unwrap(),
                &bytes[6..11],
                "{by}"
            );
            let size = bytes.len() as u64;
            assert_eq!(nodes.a().head(&named).await.unwrap().size, size, "{by}");
            let opened = nodes.a().open_read(&named, None).await.unwrap();
            assert_eq!(whole(opened.body).await.unwrap(), &bytes[..], "{by}");
        }
        assert_eq!(nodes.calls(), before, "{by}");

        assert_eq!(
            nodes.a().get(&other, None).await.unwrap(),
            &bytes[..],
            "{by}"
        );
        assert_eq!(nodes.calls(), (before.0, before.1 + 1), "{by}");
        assert_eq!(nodes.found(Revalidated::Same), 1, "{by}");
    }
}

/// Asserts that a front GET of a hit where every hit is checked is one HEAD upstream, not one for
/// its HEAD and one more for its read, for the whole object, a range and a range past its end (no
/// bytes); and that a front GET whose check finds the winner's version is the winner's bytes.
#[tokio::test]
async fn a_front_get_of_a_hit_is_one_check_where_every_hit_is_checked() {
    let (_, change) = every_hit()[0];
    let nodes = Nodes::new("tscache-rvp-front", change);
    nodes.race(KEY).await;
    let opened = nodes.a().open_read(KEY, None).await.unwrap();
    assert_eq!(whole(opened.body).await.unwrap(), WON);
    assert_eq!(nodes.found(Revalidated::Changed), 1);
    settled(nodes.a()).await;
    assert_eq!(nodes.a().held(), (WON.len() as u64, 1));

    let spans = [
        (None, Window::Whole, WON),
        (
            Some(Span::From {
                first: 2,
                last: Some(4),
            }),
            Window::Part(ByteRange::new(2, 3)),
            &WON[2..5],
        ),
        (
            Some(Span::From {
                first: 100,
                last: None,
            }),
            Window::Unsatisfiable,
            &[][..],
        ),
    ];
    let mut same = 0;
    for (span, window, wanted) in spans {
        same += 1;
        let (gets, heads) = nodes.calls();
        let opened = nodes.a().open_read(KEY, span).await.unwrap();
        assert_eq!(opened.window, window, "{span:?}");
        assert_eq!(opened.meta.size, WON.len() as u64, "{span:?}");
        assert_eq!(whole(opened.body).await.unwrap(), wanted, "{span:?}");
        assert_eq!(nodes.calls(), (gets, heads + 1), "{span:?}");
        assert_eq!(nodes.found(Revalidated::Same), same, "{span:?}");
    }
}
