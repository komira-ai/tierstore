//! The words the cache answers the core's pins and reports with, asked in process: the pins, and
//! the counts a report adds to the cache's metrics.

use std::sync::Arc;

use super::{LONG, MOUNT, ask, in_process, shared};
use crate::server::local_cache::PinError;
use crate::server::local_cache::attaches::{Attach, Outcome};
use crate::server::local_cache::descriptors::Descriptors;
use crate::server::local_cache::pack_testing::{Pack, keep_span};
use crate::server::local_cache::testing::{Rig, digest};
use crate::server::treefs::fills::Report;
use crate::server::treefs::in_process::InProcess;

/// Asserts that a `Started` report ends the span of the run the path is a source of, which the
/// cache stamped when it was requested: 70 ms on the cache's clock; a second `Started` of the run
/// adds nothing.
#[tokio::test]
async fn a_started_report_ends_the_span_of_its_run() {
    let rig = Rig::new("tfs-in-started");
    rig.cache.run_requested("mount-provider/61/6a73");
    rig.clock.advance(70);
    let over = in_process(&rig.cache, None, LONG);
    over.report(Report::Started("mount-provider/61/6a73/0".to_owned()));
    over.report(Report::Started("mount-provider/61/6a73/1".to_owned()));
    let metrics = rig.cache.metrics();
    assert!(
        metrics.contains("tierstore_request_to_start_seconds_sum 0.07\n"),
        "{metrics}"
    );
    assert!(
        metrics.contains("tierstore_request_to_start_seconds_count 1\n"),
        "{metrics}"
    );
}

/// Pins `blobs` for `tree` of the mount, made in process.
async fn pin(
    over: &Arc<InProcess>,
    tree: &'static str,
    blobs: Vec<String>,
) -> Result<String, String> {
    let answered = ask(over, move |over| {
        let blobs: Vec<&str> = blobs.iter().map(String::as_str).collect();
        over.pin(MOUNT, tree, &blobs)
    })
    .await;
    answered.map_err(|why| why.to_string())
}

/// Asserts that the pin requests reach the cache's pins and are answered with the numbers: a pin
/// of two held blobs and one the cache does not hold, the same pin again (the same answer), an
/// unpin of the tree (the blobs it had pinned), and a pins-live that keeps one of two trees.
#[tokio::test]
async fn the_pin_requests_pin_unpin_and_keep_the_live_trees() {
    let rig = Rig::new("tfs-in-pin");
    let pack = Pack::put(&rig, "packs/pins", &[300, 300]).await;
    let over = shared(&rig.cache, None);
    for i in 0..2 {
        keep_span(&rig, &pack, i);
    }
    let (first, second) = (pack.blobs[0].0.clone(), pack.blobs[1].0.clone());
    let missing = digest(b"a blob nobody filled");
    let all = vec![first.clone(), second, missing];
    assert_eq!(
        pin(&over, "tree-a", all.clone()).await,
        Ok("ok 2 0 1".to_owned())
    );
    assert_eq!(pin(&over, "tree-a", all).await, Ok("ok 2 0 1".to_owned()));
    assert_eq!(rig.cache.pinned_bytes(), 600);
    assert_eq!(
        pin(&over, "tree-b", vec![first]).await,
        Ok("ok 1 0 0".to_owned())
    );
    let unpinned = ask(&over, |over| over.unpin(MOUNT, "tree-a")).await;
    assert_eq!(unpinned, Ok("ok 2".to_owned()));
    assert_eq!(rig.cache.pinned_bytes(), 300);
    let kept = ask(&over, |over| over.pins_live(MOUNT, &["tree-c".to_owned()])).await;
    assert_eq!(kept, Ok("ok 1".to_owned()));
    assert_eq!(rig.cache.pinned_bytes(), 0);
    let none = ask(&over, |over| over.pins_live(MOUNT, &[])).await;
    assert_eq!(none, Ok("ok 0".to_owned()));
}

/// Asserts the words of a pin request that the cache refuses: `read-only` for a cache that does
/// not hold the lock of its directory, and that the mount id `hold` is reserved.
#[test]
fn a_pin_request_of_a_read_only_cache_is_answered_read_only() {
    use super::super::pinned;
    assert_eq!(pinned(Err(PinError::ReadOnly)), "read-only");
    assert_eq!(pinned(Ok("1 0 0".to_owned())), "ok 1 0 0");
    assert_eq!(
        pinned(Err(PinError::ReservedMount("hold".to_owned()))),
        "the mount id \"hold\" is reserved for holds"
    );
}

/// Asserts that an `Attached` and a `Descriptors` report made in process show in the cache's
/// families: the attach in the histogram of its outcome, the descriptors gauge at the last report
/// and the failures counter at the process's total.
#[tokio::test]
async fn the_attached_and_descriptors_reports_are_counted_in_the_cache() {
    let rig = Rig::new("tfs-in-counted");
    let over = in_process(&rig.cache, None, LONG);
    over.report(Report::Attached(Attach {
        outcome: Outcome::Ok,
        ms: 245,
    }));
    for (held, short) in [(40, 2), (35, 5)] {
        over.report(Report::Descriptors(Descriptors {
            mount: "boot-1".to_owned(),
            process: 7,
            held,
            short,
        }));
    }
    let metrics = rig.cache.metrics();
    for line in [
        "tierstore_fs_tree_attach_seconds_sum{outcome=\"ok\"} 0.245\n",
        "tierstore_fs_tree_attach_seconds_count{outcome=\"ok\"} 1\n",
        "tierstore_fs_cache_descriptors{mount=\"boot-1\"} 35\n",
        "tierstore_fs_open_descriptor_failures_total{mount=\"boot-1\"} 5\n",
    ] {
        assert!(metrics.contains(line), "{line}{metrics}");
    }
}
