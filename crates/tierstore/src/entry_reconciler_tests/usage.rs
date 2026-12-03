//! The count of the usage figure: each object counts once whether a listing read it or the leader
//! copied it, a copy tried again adds nothing, and an eviction during a listing is not undone by
//! the end of the listing. The monotonic clock is moved by hand; no test reads a clock or waits.

use std::collections::BTreeSet;

use super::evict::published;
use super::*;
use crate::entry_reconciler::usage::Tally;
use crate::journal::{USAGE_KEY, Usage};

/// Asserts the rules of the count on the tally alone, which compares no key with how far the
/// listing has read: a copy adds its bytes once however often it is tried, a larger body adds the
/// difference and a smaller one takes it off, a copy of an object written before the listing
/// started adds nothing, and a copy of an object that replaced one the listing read adds only the
/// difference of the sizes; a listing that reads a key after a copy counted it takes the copy's
/// bytes off again, so the object counts once; an eviction takes off what the listing and the
/// copies counted, and for an object written before the listing its size if the listing read it
/// and nothing if it was offered for eviction and not read yet; a delete takes off what was
/// counted, and nothing is taken off the end of a listing when none runs.
#[test]
fn the_tally_counts_each_object_once() {
    let tally = Tally::default();
    tally.start(100, BTreeSet::new());
    tally.copied("x", 10, 150);
    tally.listed("x", 10, 150);
    tally.copied("x", 10, 150);
    assert_eq!(tally.finish(), (10, 10));

    tally.start(100, BTreeSet::new());
    tally.copied("a", 10, 150);
    tally.copied("a", 10, 150);
    tally.copied("a", 25, 160);
    tally.copied("b", 5, 99);
    tally.listed("c", 7, 150);
    tally.listed("old", 50, 50);
    tally.copied("c", 7, 150);
    tally.copied("z", 9, 150);
    assert_eq!(tally.finish(), (34, 0));

    tally.start(100, BTreeSet::new());
    tally.listed("r", 10, 150);
    tally.copied("r", 100, 160);
    tally.copied("r", 100, 160);
    tally.listed("s", 20, 150);
    tally.copied("s", 5, 160);
    assert_eq!(tally.finish(), (90, 15));

    let offered = ["d", "u"].map(str::to_owned);
    tally.start(100, BTreeSet::from(offered));
    tally.copied("a", 10, 150);
    tally.evicted("a", 10, 150);
    tally.listed("c", 30, 150);
    tally.evicted("c", 30, 150);
    tally.listed("d", 20, 50);
    tally.evicted("d", 20, 50);
    tally.evicted("e", 5, 200);
    tally.evicted("u", 9, 50);
    assert_eq!(tally.finish(), (10, 60));

    tally.evicted("old", 20, 50);
    assert_eq!(tally.take_landed(), (0, 0));

    tally.start(100, BTreeSet::new());
    tally.copied("p", 4, 150);
    tally.deleted("p");
    tally.deleted("never");
    assert_eq!(tally.finish(), (4, 4));
    tally.copied("q", 6, 150);
    tally.deleted("q");
    assert_eq!(tally.take_landed(), (6, 6));
    tally.clear();
}

/// Asserts that a copy tried again adds its bytes once: after a listing of an empty hot tier an
/// object of thirty bytes is written, its cold write fails and is made at the next step, and the
/// published figure is thirty after the failure and thirty after the copy, not sixty.
#[tokio::test]
async fn a_copy_tried_again_adds_its_bytes_to_the_figure_once() {
    let rig = Rig::new();
    rig.activate().await;
    let cold = Arc::new(FaultyBackend::new(rig.cold.clone()));
    let mut r = rig.over(rig.hot.clone(), cold.clone(), "r1", |_| {});
    r.step().await;
    assert_eq!(published(&rig).await.hot_bytes, 0);

    rig.clock.advance(1);
    rig.hot.put("a", Bytes::from("a".repeat(30))).await.unwrap();
    land(&rig, "p1", "a").await;
    let error = Error::Unavailable("put".to_owned());
    cold.fail_next_on(Op::Put, "a", error.clone());
    rig.mono.advance(Duration::from_secs(10));
    assert_eq!(r.step().await.failed, [error]);
    assert_eq!(published(&rig).await.hot_bytes, 30);
    rig.mono.advance(Duration::from_secs(10));
    assert!(r.step().await.failed.is_empty());
    assert!(rig.cold_has("a").await);
    assert_eq!(published(&rig).await.hot_bytes, 30);
}

/// Asserts that an object the listing read is not added again when it is copied after the listing
/// has passed its key, though it was written in the millisecond the listing started: four objects
/// are listed two to a page and the copy of the second lands behind the listing, so the figure is
/// forty, not fifty.
#[tokio::test]
async fn an_object_the_listing_read_is_not_added_again_when_it_is_copied() {
    let rig = Rig::new();
    rig.activate().await;
    for key in ["k0", "k1", "k2", "k3"] {
        rig.hot.put(key, bytes("0123456789")).await.unwrap();
    }
    let mut r = rig.over(rig.hot.clone(), rig.cold.clone(), "r1", |config| {
        config.base.page_size = 2;
        config.scan_pages = 1;
    });
    assert!(r.step().await.scanning);
    land(&rig, "p1", "k1").await;
    let mut last = r.step().await;
    while last.scanning {
        last = r.step().await;
    }
    assert!(rig.cold_has("k1").await);
    assert_eq!(published(&rig).await.hot_bytes, 40);
}

/// Asserts that an eviction during a listing is not undone when the listing ends: objects `A` to
/// `D` of 30, 40, 30 and 15 bytes (115, over a budget of 100) are listed, `B` goes and the head of
/// `A` fails, so 75 bytes are left and the cycle stays open; a second listing, two to a page, has
/// read `A` and `C` when the next step evicts both, and the listing ends without them: the figure is
/// 15, not 75.
#[tokio::test]
async fn an_object_evicted_during_a_listing_is_not_counted_when_the_listing_ends() {
    let rig = Rig::new();
    rig.activate().await;
    for (key, size) in [("A", 30), ("B", 40), ("C", 30), ("D", 15)] {
        let body = Bytes::from(key.repeat(size));
        rig.hot.put(key, body.clone()).await.unwrap();
        rig.cold.put(key, body).await.unwrap();
        rig.clock.advance(1000);
    }
    let hot = Arc::new(FaultyBackend::new(rig.hot.clone()));
    hot.fail_next_on(Op::Head, "A", Error::Unavailable("store".to_owned()));
    let mut r = rig.over(hot, rig.cold.clone(), "r1", |config| {
        config.base.hot_budget = 100;
        config.base.parallel = 2;
        config.base.page_size = 2;
        config.scan_pages = 1;
        config.usage_scan_interval = Duration::from_secs(10);
    });
    let mut first = r.step().await;
    while first.scanning {
        first = r.step().await;
    }
    assert_eq!((first.evicted, first.evicting), (1, true));
    assert!(!rig.hot_has("B").await);

    rig.mono.advance(Duration::from_secs(10));
    let second = r.step().await;
    assert!(second.scanning);
    assert_eq!(second.evicted, 2);
    assert!(!rig.hot_has("A").await);
    assert!(!rig.hot_has("C").await);

    let mut last = second;
    while last.scanning {
        rig.mono.advance(Duration::from_secs(10));
        last = r.step().await;
    }
    assert_eq!(published(&rig).await.hot_bytes, 15);
}

/// Asserts that the count does not compare the clock of the hot tier with the leader's: the hot
/// tier stamps its objects a few minutes behind the leader's clock, a listing of the empty tier
/// ends, and an object of thirty bytes written after it is added once, so that the figure is
/// thirty, not zero.
#[tokio::test]
async fn an_object_is_counted_whatever_the_clock_of_the_hot_tier_says() {
    let mut rig = Rig::new();
    let behind = Arc::new(TestClock::new());
    behind.set(1_000_000);
    rig.hot = Arc::new(MemoryBackend::with_clock(behind.clone()));
    rig.activate().await;
    let mut r = rig.reconciler();
    r.step().await;
    assert_eq!(published(&rig).await.hot_bytes, 0);

    behind.advance(100);
    rig.hot.put("a", Bytes::from("a".repeat(30))).await.unwrap();
    land(&rig, "p1", "a").await;
    rig.mono.advance(Duration::from_secs(10));
    r.step().await;
    assert!(rig.cold_has("a").await);
    assert_eq!(published(&rig).await.hot_bytes, 30);
}

/// Asserts that an object that replaced one the listing read under the same key is counted at its
/// own size: `a` of ten bytes is listed, then removed from both tiers and put again with a hundred
/// bytes, and after its copy the figure is a hundred, not ten.
#[tokio::test]
async fn an_object_that_replaced_a_listed_one_is_counted_at_its_own_size() {
    let rig = Rig::new();
    rig.activate().await;
    let ten = Bytes::from("a".repeat(10));
    rig.hot.put("a", ten.clone()).await.unwrap();
    rig.cold.put("a", ten).await.unwrap();
    let mut r = rig.reconciler();
    r.step().await;
    assert_eq!(published(&rig).await.hot_bytes, 10);

    rig.hot.delete("a").await.unwrap();
    rig.cold.delete("a").await.unwrap();
    rig.clock.advance(1);
    rig.hot
        .put("a", Bytes::from("b".repeat(100)))
        .await
        .unwrap();
    land(&rig, "p1", "a").await;
    rig.mono.advance(Duration::from_secs(10));
    r.step().await;
    assert!(rig.cold_has("a").await);
    assert_eq!(published(&rig).await.hot_bytes, 100);
}

/// A reconciler `r1` over a hot tier behind a fault injector, and the injector.
fn counted(rig: &Rig) -> (EntryReconciler, Arc<FaultyBackend>) {
    let hot = Arc::new(FaultyBackend::new(rig.hot.clone()));
    let reconciler = rig.over(hot.clone(), rig.cold.clone(), "r1", |_| {});
    (reconciler, hot)
}

/// Asserts that the usage is rewritten over the tag the leader's last write gave, with no HEAD: the
/// first publication creates the object (one HEAD found none), and the second is one conditional
/// put, which replaces the figure.
#[tokio::test]
async fn the_usage_is_rewritten_over_the_tag_of_the_last_write_with_no_head() {
    let rig = Rig::new();
    rig.activate().await;
    let (mut r, hot) = counted(&rig);
    r.step().await;
    let first = published(&rig).await;
    assert_eq!(hot.calls_on(Op::Put, USAGE_KEY), 1);
    assert_eq!(hot.calls_on(Op::PutIfMatch, USAGE_KEY), 0);
    let heads = hot.calls_on(Op::Head, USAGE_KEY);

    rig.clock.advance(5);
    rig.mono.advance(Duration::from_secs(10));
    assert!(r.step().await.failed.is_empty());
    assert_eq!(hot.calls_on(Op::Head, USAGE_KEY), heads);
    assert_eq!(hot.calls_on(Op::PutIfMatch, USAGE_KEY), 1);
    let second = published(&rig).await;
    assert_eq!(second.time, first.time + 5);
}

/// Asserts that a usage object another writer replaced since the leader wrote it is still
/// rewritten, at the cost of one HEAD: the conditional put over the old tag is refused, the HEAD
/// gives the new one, and the leader's figure replaces the other's.
#[tokio::test]
async fn a_usage_replaced_by_another_writer_is_rewritten_after_one_head() {
    let rig = Rig::new();
    rig.activate().await;
    let (mut r, hot) = counted(&rig);
    r.step().await;
    let other = Usage {
        hot_bytes: 999,
        copy_lag: 7,
        time: 1,
    };
    let tag = rig.hot.head(USAGE_KEY).await.unwrap().tag;
    let body = Bytes::from(serde_json::to_vec(&other).unwrap());
    rig.hot.put_if_match(USAGE_KEY, body, &tag).await.unwrap();
    let heads = hot.calls_on(Op::Head, USAGE_KEY);

    rig.mono.advance(Duration::from_secs(10));
    assert!(r.step().await.failed.is_empty());
    assert_eq!(hot.calls_on(Op::Head, USAGE_KEY), heads + 1);
    assert_eq!(hot.calls_on(Op::PutIfMatch, USAGE_KEY), 2);
    let now = published(&rig).await;
    assert_eq!((now.hot_bytes, now.copy_lag), (0, 0));
    assert_ne!(now.time, 1);
}

/// Asserts that a usage object that was removed since the leader wrote it is made again: the
/// conditional put finds none, the HEAD finds none, and a create-only put writes it.
#[tokio::test]
async fn a_usage_that_was_removed_is_created_again() {
    let rig = Rig::new();
    rig.activate().await;
    let (mut r, hot) = counted(&rig);
    r.step().await;
    rig.hot.delete(USAGE_KEY).await.unwrap();
    let heads = hot.calls_on(Op::Head, USAGE_KEY);

    rig.mono.advance(Duration::from_secs(10));
    assert!(r.step().await.failed.is_empty());
    assert_eq!(hot.calls_on(Op::PutIfMatch, USAGE_KEY), 1);
    assert_eq!(hot.calls_on(Op::Head, USAGE_KEY), heads + 1);
    assert_eq!(hot.calls_on(Op::Put, USAGE_KEY), 2);
    assert_eq!(published(&rig).await.hot_bytes, 0);
}

/// Asserts that a conditional put that fails for another reason is the step's failure, and that the
/// leader does not trust its tag after it: the next step, which retries at once since the figure
/// was not published, reads the tag with a HEAD.
#[tokio::test]
async fn a_failed_rewrite_of_the_usage_is_tried_again_with_a_head() {
    let rig = Rig::new();
    rig.activate().await;
    let (mut r, hot) = counted(&rig);
    r.step().await;
    let error = Error::Unavailable("put".to_owned());
    hot.fail_next_on(Op::PutIfMatch, USAGE_KEY, error.clone());
    let heads = hot.calls_on(Op::Head, USAGE_KEY);

    rig.mono.advance(Duration::from_secs(10));
    assert_eq!(r.step().await.failed, [error]);
    assert_eq!(hot.calls_on(Op::Head, USAGE_KEY), heads);
    assert!(r.step().await.failed.is_empty());
    assert_eq!(hot.calls_on(Op::Head, USAGE_KEY), heads + 1);
    assert_eq!(hot.calls_on(Op::PutIfMatch, USAGE_KEY), 2);
}
