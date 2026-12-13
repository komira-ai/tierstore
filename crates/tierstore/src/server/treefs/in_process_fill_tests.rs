//! The counts the core's reports add to the cache's metrics, made in process.

use super::{LONG, in_process};
use crate::server::local_cache::attaches::{Attach, Outcome};
use crate::server::local_cache::descriptors::Descriptors;
use crate::server::local_cache::testing::Rig;
use crate::server::treefs::fills::Report;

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
