//! The leader's pass over the markers when the hot tier and the marks bucket list as directory
//! buckets do: unsorted pages, continuation tokens only, `start-after` refused
//! (`directory_bucket_testing.rs`).

use super::*;
use crate::MarkBirth;
use crate::directory_bucket_testing::DirectoryBucket;

/// Asserts that every listing of the leader goes past its first page without `start-after`, on a
/// hot tier and a marks bucket that refuse it and list unsorted, two to a page: the marker
/// discovery copies the object of each of five `DIRTY` markers and removes the marker, the usage
/// scan ends in the step with the bytes of every object once, the stray sweep gives the one object
/// with no marker and no cold copy a marker, the next step copies it, and no call fails.
#[tokio::test]
async fn the_leaders_listings_never_send_start_after_to_a_store_that_refuses_it() {
    let rig = Rig::new();
    let hot = DirectoryBucket::start().await;
    let marks = DirectoryBucket::start().await;
    let format = Format {
        phase: FormatPhase::ActiveMarks,
        epoch: Some(3),
        marks_bucket: Some(BUCKET.to_owned()),
    };
    hot.store
        .put(FORMAT_KEY, format_body(&format))
        .await
        .unwrap();
    let writer = Markers::with_boot(
        marks.store.clone(),
        "W",
        MarkersConfig::default(),
        rig.mono.clone(),
        Arc::new(RecordingSleeper::new()),
        "W",
    )
    .unwrap();
    let objects = [("k1", 1), ("k2", 2), ("k3", 3), ("k4", 4), ("k5", 5)];
    for (key, size) in objects {
        hot.store.put(key, body(size)).await.unwrap();
        writer.create(key, MarkBirth::Dirty).await.unwrap();
    }
    hot.store.put("stray", body(6)).await.unwrap();
    let mut config = rig.config("r1");
    config.base.page_size = 2;
    config.marks_page = 2;
    config.scan_pages = 100;
    let reconciler = EntryReconciler::new(hot.store.clone(), rig.cold_calls.clone(), config);
    let mut leader = reconciler.with_marks(marks.store.clone(), BUCKET).unwrap();

    let first = leader.step().await;
    assert_eq!(first.failed, []);
    assert_eq!((first.changed, first.strays_adopted), (5, 1));
    assert!(!first.scanning);
    for (key, size) in objects {
        assert_eq!(rig.cold_body(key).await, Some(body(size)), "{key}");
        let marker = marks.store.get(key, None).await;
        assert!(
            matches!(marker, Err(Error::NotFound(_))),
            "{key}: {marker:?}"
        );
    }
    let usage = hot.store.get(USAGE_KEY, None).await.unwrap();
    let usage: Usage = serde_json::from_slice(&usage).unwrap();
    assert_eq!(usage.hot_bytes, 21);

    rig.pass(Duration::from_secs(1));
    let second = leader.step().await;
    assert_eq!(second.failed, []);
    assert_eq!(rig.cold_body("stray").await, Some(body(6)));
    assert!(hot.listings().len() > 2, "{:?}", hot.listings());
    assert!(marks.listings().len() > 2, "{:?}", marks.listings());
    assert_eq!(hot.start_afters(), Vec::<String>::new());
    assert_eq!(marks.start_afters(), Vec::<String>::new());
}

/// `size` bytes of `x`.
fn body(size: usize) -> Bytes {
    Bytes::from("x".repeat(size))
}
