//! The reconciler's listings of a hot tier that lists as a directory bucket does: unsorted pages,
//! continuation tokens only, `start-after` refused (`directory_bucket_testing.rs`).

use super::*;
use crate::directory_bucket_testing::DirectoryBucket;
use crate::journal::{USAGE_KEY, Usage};

/// The format of the entries (`active`, no epoch), written to `hot`.
async fn activate(hot: &dyn Backend) {
    let format = Format {
        phase: FormatPhase::Active,
        epoch: None,
        marks_bucket: None,
    };
    hot.put(FORMAT_KEY, format_body(&format)).await.unwrap();
}

/// The entry of a put of `key` by the proxy `id` that landed in `hot`: `(PUT, PENDING)`.
async fn land_in(rig: &Rig, hot: &DirectoryBucket, id: &str, key: &str) {
    let client = Entries::new(hot.store.clone(), id, rig.clock.clone());
    let Created::Taken(held) = client.create(key, Take::Put).await.unwrap() else {
        panic!("the entry exists");
    };
    let landed = client.advance(&held, Step::LandPut).await.unwrap();
    assert!(matches!(landed, Outcome::Done(_)));
}

/// The usage figure `hot` holds.
async fn figure(hot: &DirectoryBucket) -> u64 {
    let body = hot.store.get(USAGE_KEY, None).await.unwrap();
    let usage: Usage = serde_json::from_slice(&body).unwrap();
    usage.hot_bytes
}

/// Asserts that every listing of the reconciler goes past its first page without `start-after`,
/// on a hot tier that refuses it and lists unsorted, two to a page: the entries of five puts are
/// listed and their objects copied, the usage scan ends in the step with the bytes of every object
/// once, the stray sweep adopts the one object with no entry and no cold copy, the next step
/// copies it, and no call fails.
#[tokio::test]
async fn the_entry_leaders_listings_never_send_start_after_to_a_store_that_refuses_it() {
    let rig = Rig::new();
    let hot = DirectoryBucket::start().await;
    activate(hot.store.as_ref()).await;
    let objects = [
        ("k1", "a"),
        ("k2", "bb"),
        ("k3", "ccc"),
        ("k4", "dddd"),
        ("k5", "eeeee"),
    ];
    for (key, text) in objects {
        hot.store.put(key, bytes(text)).await.unwrap();
        land_in(&rig, &hot, "p1", key).await;
    }
    hot.store.put("stray", bytes("ffffff")).await.unwrap();
    let mut r = rig.over(hot.store.clone(), rig.cold.clone(), "r1", |config| {
        config.base.page_size = 2;
        config.scan_pages = 100;
    });

    let first = r.step().await;
    assert_eq!(first.failed, []);
    assert_eq!((first.changed, first.strays_adopted), (5, 1));
    assert!(!first.scanning);
    for (key, text) in objects {
        assert_eq!(
            rig.cold.get(key, None).await.ok(),
            Some(bytes(text)),
            "{key}"
        );
    }
    assert_eq!(figure(&hot).await, 21);

    rig.mono.advance(Duration::from_secs(10));
    let second = r.step().await;
    assert_eq!(second.failed, []);
    assert!(rig.cold_has("stray").await);
    assert!(hot.listings().len() > 2, "{:?}", hot.listings());
    assert_eq!(hot.start_afters(), Vec::<String>::new());
}

/// Asserts that an object copied while the usage scan runs, and read by the scan after its copy,
/// counts once when the listing comes unsorted: its key sorts before every key of the scan's first
/// page, yet the bucket lists it after every key it held, so the scan reads it on a later page.
/// Four objects of ten bytes are listed two to a page, one page a step (the sweep adopts them, so
/// they are copied during the scan too); then the fifth is written and its entry landed, and the
/// steps go on until the scan ends: the figure is fifty.
#[tokio::test]
async fn an_object_copied_during_an_unsorted_scan_counts_once() {
    let rig = Rig::new();
    let hot = DirectoryBucket::start().await;
    activate(hot.store.as_ref()).await;
    for key in ["k0", "k1", "k2", "k3"] {
        hot.store.put(key, bytes("0123456789")).await.unwrap();
    }
    let mut r = rig.over(hot.store.clone(), rig.cold.clone(), "r1", |config| {
        config.base.page_size = 2;
        config.scan_pages = 1;
    });
    let first = r.step().await;
    assert!(first.scanning);

    let held = hot.order().await;
    let scratch = DirectoryBucket::start().await;
    for key in &held {
        scratch.store.put(key, bytes("")).await.unwrap();
    }
    let names: Vec<String> = (0..100).map(|n| format!("0-{n:03}")).collect();
    for name in &names {
        scratch.store.put(name, bytes("")).await.unwrap();
    }
    let order = scratch.order().await;
    let last_held = order
        .iter()
        .rposition(|key| held.contains(key))
        .expect("the keys held");
    let late = order[last_held + 1..]
        .iter()
        .find(|key| names.contains(key))
        .expect("a name listed after every key held")
        .clone();
    hot.store.put(&late, bytes("0123456789")).await.unwrap();
    land_in(&rig, &hot, "p1", &late).await;

    let mut last = r.step().await;
    while last.scanning {
        assert_eq!(last.failed, []);
        rig.mono.advance(Duration::from_secs(10));
        last = r.step().await;
    }
    assert_eq!(last.failed, []);
    assert!(rig.cold_has(&late).await);
    assert_eq!(figure(&hot).await, 50);
    assert_eq!(hot.start_afters(), Vec::<String>::new());
}
