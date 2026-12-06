//! The gauge of the reads of the upstream in flight, as `/metricz` shows it.

use std::sync::Arc;

use super::pack_testing::Pack;
use super::testing::{Rig, until};
use crate::ByteRange;

const IN_FLIGHT: &str = "tierstore_cache_upstream_reads_in_flight";

/// The value of the sample `name` (one without labels) in the text of `/metricz` now.
fn sample(rig: &Rig, name: &str) -> u64 {
    let text = rig.cache.metrics();
    let prefix = format!("{name} ");
    let line = text
        .lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .unwrap_or_else(|| panic!("no sample {name} in\n{text}"));
    line.parse().expect("a number")
}

/// Asserts that a HEAD and a GET parked at the upstream each count one read in flight, that the
/// count goes back to 0 when the call is answered, and that it goes back to 0 when the future of
/// the call is dropped while it is parked.
#[tokio::test]
async fn an_upstream_call_counts_in_flight_until_it_is_answered_or_dropped() {
    let rig = Rig::new("tstall-flight");
    let pack = Pack::put(&rig, "packs/flight", &[400]).await;
    let inner = Arc::clone(&rig.cache.inner);
    let heads = rig.tamper.hold_heads();
    let head = {
        let (inner, key) = (Arc::clone(&inner), pack.key.clone());
        tokio::spawn(async move { inner.upstream_head(&key).await })
    };
    until("the HEAD is parked", || rig.tamper.heading() == 1).await;
    assert_eq!(sample(&rig, IN_FLIGHT), 1);
    heads.add_permits(1);
    head.await.unwrap().unwrap();
    assert_eq!(sample(&rig, IN_FLIGHT), 0);

    let gate = rig.tamper.hold();
    let range = ByteRange::new(0, 100);
    let get = {
        let (inner, key) = (Arc::clone(&inner), pack.key.clone());
        tokio::spawn(async move { inner.upstream_get(&key, range).await })
    };
    until("the GET is parked", || sample(&rig, IN_FLIGHT) == 1).await;
    get.abort();
    assert!(get.await.unwrap_err().is_cancelled());
    assert_eq!(sample(&rig, IN_FLIGHT), 0);

    let within = {
        let (inner, key) = (Arc::clone(&inner), pack.key.clone());
        tokio::spawn(async move { inner.upstream_get_within(&key, range, 100).await })
    };
    until("the streamed GET is parked", || {
        sample(&rig, IN_FLIGHT) == 1
    })
    .await;
    gate.add_permits(4);
    assert_eq!(within.await.unwrap().unwrap().len(), 100);
    assert_eq!(sample(&rig, IN_FLIGHT), 0);
}
