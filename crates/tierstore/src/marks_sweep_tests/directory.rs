//! The stray sweep over a hot tier and a marks bucket that list as directory buckets do: unsorted
//! pages, continuation tokens only, `start-after` refused (`directory_bucket_testing.rs`).

use super::*;
use crate::directory_bucket_testing::DirectoryBucket;
use crate::format::{Format, format_body};
use crate::journal::FORMAT_KEY;
use crate::{Creation, MarkBirth};

/// Writes the format of the activated store, naming the rig's marks bucket, to `hot`.
async fn activate(hot: &dyn Backend) {
    let format = Format {
        phase: FormatPhase::ActiveMarks,
        epoch: Some(3),
        marks_bucket: Some(MARKS_BUCKET.to_owned()),
    };
    hot.put(FORMAT_KEY, format_body(&format)).await.unwrap();
}

/// Asserts that the sweep finds each unmarked hot object, and only those, when both listings come
/// unsorted and refuse `start-after`: the hot objects and the markers of the join test (a marker
/// before the first object, between them, of a key hot does not have, and after the last), two to
/// a page, so every listing has pages after its first. Each unmarked object gets a `DIRTY` marker
/// and is the only one the cold tier is asked about, no call fails, and neither bucket was sent
/// `start-after`.
#[tokio::test]
async fn the_stray_sweep_finds_an_unmarked_object_when_listings_come_unsorted() {
    let rig = Rig::new();
    let hot = DirectoryBucket::start().await;
    let marks = DirectoryBucket::start().await;
    activate(hot.store.as_ref()).await;
    for key in ["a", "b", "c", "d", "e", "f", "g"] {
        hot.store.put(key, bytes("v")).await.unwrap();
    }
    let writer = rig.markers_over(marks.store.clone(), "W");
    for key in ["0", "b", "d", "d2", "e", "zz"] {
        let made = writer.create(key, MarkBirth::Dirty).await.unwrap();
        assert!(matches!(made, Creation::Made(_)), "{key}");
    }
    let config = SweepConfig {
        page_size: 2,
        ..SweepConfig::default()
    };
    let mut sweep = StraySweep::new(
        hot.store.clone(),
        rig.cold.clone(),
        marks.store.clone(),
        MARKS_BUCKET,
        rig.markers_over(marks.store.clone(), "S"),
        Arc::new(CopyRecords::default()),
        time(&rig),
        config,
    );
    let report = sweep.run().await;
    assert_eq!(report.failed, []);
    assert!(report.active);
    assert_eq!(report.adopted, 4);
    let reader = rig.markers_over(marks.store.clone(), "R");
    for key in ["a", "c", "f", "g"] {
        let seen = reader.read(key).await.unwrap().expect("a marker");
        let marker = seen.marker;
        assert_eq!(
            (marker.st, marker.gone, marker.dirty),
            (MarkerState::Dirty, false, true)
        );
    }
    assert_eq!(rig.cold.calls(Op::Head), 4);
    assert!(hot.listings().len() > 1, "{:?}", hot.listings());
    assert_eq!(hot.start_afters(), Vec::<String>::new());
    assert_eq!(marks.start_afters(), Vec::<String>::new());
}
