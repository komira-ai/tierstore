//! The last report of a hand-over: it names the losses and the records left that the loop's last
//! report does not, once, for the process that takes the cache lock; it is not written when it
//! would say what the last one did, when the loop has not read its last report, or when the lock
//! was lost; and a put that fails does not hold the hand-over.

use std::sync::Arc;

use bytes::Bytes;
use futures::{StreamExt as _, stream};
use serde_json::json;
use tierstore_journal::fake::MemFs;

use super::{INTERVAL, Rig, Shown, put, put_as, start, stop};
use crate::Op;
use crate::server::outbox::files::LaneName;
use crate::server::outbox::format::Level;
use crate::server::outbox::node::{Behind, LostWhy};
use crate::server::outbox::node_tests::{behind, slot};
use crate::server::outbox::testing::HeldSyncs;
use crate::server::treefs::testing::{Logged, logged};

/// A loss that happens after the loop's last report is in the report the hand-over writes, with
/// the record left; the process that takes the lock over the same files and upstream names that
/// loss once in its own report (carried, not counted again), counts none, and finds no record
/// missing at its start.
#[tokio::test]
async fn a_hand_over_writes_a_last_report_and_the_successor_names_its_losses_once() {
    let held = Arc::new(HeldSyncs::new(MemFs::<LaneName>::default()));
    let rig = Rig::new();
    let (outbox, mut steps) = rig.open_over(held.clone(), |settings| {
        settings.lanes.lane_bytes = 1 << 20;
    });
    put(&outbox, "wb/z", "synced").await;
    let task = start(&outbox);
    assert_eq!(steps.reached().await, INTERVAL);
    assert_eq!(rig.numbers().await, [1]);

    let page = Behind {
        level: Level::Page,
        ..behind()
    };
    put_as(&outbox, &page, "wb/a", "in the page cache").await;
    held.drop_pages_at_next_sync();
    let body = stream::iter([Ok(Bytes::from_static(b"to be synced"))]).boxed();
    let slot = slot(&outbox, "wb/b");
    let failed = outbox.put(slot, &behind(), "wb/b", false, None, body).await;
    assert!(failed.is_err(), "{failed:?}");
    assert_eq!(
        rig.numbers().await,
        [1],
        "the loop has not reported the loss"
    );

    outbox.hand_over().await;
    assert_eq!(rig.numbers().await, [2], "the report before is deleted");
    let last = Shown {
        n: 2,
        bytes: 6,
        age: Some(0),
        oldest: vec![(1, "wb/z")],
        lost: vec![(2, "wb/a", "sync_failed"), (3, "wb/b", "sync_failed")],
        ..Shown::default()
    };
    assert_eq!(rig.read(2).await, last.value());
    stop(task).await;

    let (successor, mut steps) = rig.open_over(held.clone(), |settings| {
        settings.lanes.lane_bytes = 1 << 20;
    });
    put(&successor, "wb/c", "new").await;
    let task = start(&successor);
    assert_eq!(steps.reached().await, INTERVAL);
    assert_eq!(rig.numbers().await, [3]);
    let report = rig.read(3).await;
    let named = json!([
        {"seq": 2, "key": "wb/a", "why": "sync_failed"},
        {"seq": 3, "key": "wb/b", "why": "sync_failed"},
    ]);
    assert_eq!(report["lost"], named);
    assert_eq!(report["more_lost"], 0);
    let oldest: Vec<_> = report["oldest"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["key"].as_str().unwrap())
        .collect();
    assert_eq!(oldest, ["wb/z", "wb/c"]);
    assert_eq!(successor.metrics().lost, [0; 5]);
    let view = successor.view(10);
    let whys: Vec<_> = view.lost.iter().map(|it| it.why).collect();
    assert_eq!(whys, [LostWhy::SyncFailed, LostWhy::SyncFailed]);
    stop(task).await;
}

/// A hand-over after which the report would show what the last one did writes no report: one put
/// in all.
#[tokio::test]
async fn a_hand_over_with_nothing_changed_writes_no_report() {
    let rig = Rig::new();
    let (outbox, mut steps) = rig.open(|_| {});
    put(&outbox, "wb/a", "abc").await;
    let task = start(&outbox);
    assert_eq!(steps.reached().await, INTERVAL);
    outbox.hand_over().await;
    assert_eq!(rig.numbers().await, [1]);
    assert_eq!(rig.faulty.calls(Op::Put), 1);
    stop(task).await;
}

/// A put of the last report that fails is logged and the hand-over still ends; the report before
/// stays.
#[tokio::test]
async fn a_hand_over_whose_report_fails_is_logged_and_goes_on() {
    let rig = Rig::new();
    let (outbox, mut steps) = rig.open(|_| {});
    put(&outbox, "wb/a", "abc").await;
    let task = start(&outbox);
    assert_eq!(steps.reached().await, INTERVAL);
    put(&outbox, "wb/b", "de").await;
    rig.faulty.fail_next(Op::Put, 1);
    let log = Logged::default();
    let _logging = logged(&log, tracing::Level::WARN);
    outbox.hand_over().await;
    assert_eq!(
        log.text(),
        "tierstore: outbox: the report number 2 is not written yet: backend unavailable: Put failed on purpose\n"
    );
    assert_eq!(rig.numbers().await, [1]);
    stop(task).await;
}

/// A hand-over of an outbox whose loop has not read its last report writes no report.
#[tokio::test]
async fn a_hand_over_before_the_loop_has_read_its_last_report_writes_nothing() {
    let rig = Rig::new();
    let (outbox, _steps) = rig.open(|_| {});
    put(&outbox, "wb/a", "abc").await;
    outbox.hand_over().await;
    assert_eq!(rig.numbers().await, Vec::<u64>::new());
    assert_eq!(rig.faulty.calls(Op::Put), 0);
}

/// An outbox that lost the cache lock writes no last report: the process that holds the lock
/// writes its own.
#[tokio::test]
async fn a_hand_over_after_the_lock_is_lost_writes_no_report() {
    let rig = Rig::new();
    let (outbox, mut steps) = rig.open(|_| {});
    let task = start(&outbox);
    assert_eq!(steps.reached().await, INTERVAL);
    put(&outbox, "wb/a", "abc").await;
    outbox.lose();
    outbox.hand_over().await;
    assert_eq!(rig.numbers().await, [1]);
    assert_eq!(rig.faulty.calls(Op::Put), 1);
    stop(task).await;
}
