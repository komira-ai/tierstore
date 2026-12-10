//! The packs the live placements of a tree store name (`named.rs`), which the read path's removal
//! of closed entries keeps: those of each placement whose lease has not ended or that a holder
//! keeps, for a tree of records and for an image, and none of a placement released or ended.
//!
//! Catches: a set that misses an image's packs, keeps naming a pack after its placement is gone,
//! or names one of a placement whose lease has ended.

use std::collections::BTreeSet;
use std::time::Duration;

use tierstore_fetch_api::ids::PackKey;

use super::testing::{Bench, fs_at};

/// The set of the one key `key`.
fn only(key: &str) -> BTreeSet<PackKey> {
    BTreeSet::from([PackKey(key.to_owned())])
}

/// Asserts that a store with no placement names nothing; that a placement of the bench's tree of
/// records names its pack, and once released nothing; that a placement of the same tree as an
/// image names the same pack; and that once the image's lease has ended it names nothing, though
/// the store has not swept it yet.
#[tokio::test]
async fn the_packs_named_are_those_of_the_live_placements() {
    let bench = Bench::new("trees-named").await;
    let pack = bench.pack.key.clone();
    assert_eq!(bench.store.named_packs(), BTreeSet::new());
    let records = bench
        .store
        .create(bench.request(vec![fs_at("jobs/1")]))
        .unwrap();
    assert_eq!(bench.store.named_packs(), only(&pack));
    bench.store.release(&records.placement).unwrap();
    assert_eq!(bench.store.named_packs(), BTreeSet::new(), "released");
    let mut request = bench.image_request(vec![fs_at("jobs/2")]);
    request.ttl = Some(Duration::from_secs(60));
    let image = bench.store.create_image(request).unwrap();
    assert_eq!(bench.store.named_packs(), only(&pack), "an image's packs");
    bench.rig.clock.advance(2 * 60_000);
    assert!(bench.store.placement(&image.placement).is_none());
    assert_eq!(
        bench.store.named_packs(),
        BTreeSet::new(),
        "its lease ended"
    );
}
