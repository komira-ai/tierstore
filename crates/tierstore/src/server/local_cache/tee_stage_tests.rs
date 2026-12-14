//! The stage file of a copy is made by the copy's writer, off the reader's way: a miss is given to
//! its reader while the cache's disk has not made that file (a disk under load, a blocking pool
//! that is busy), and what the disk then does costs the copy, never the reader. The disk here
//! holds or fails the making of stage files ([`StageCreates`]); the upstream gives its pieces
//! when the test lets it, so nothing is timed.
//!
//! [`StageCreates`]: crate::server::local_cache::testing_gate::StageCreates

use std::sync::atomic::Ordering;

use super::{Tee, drain};
use crate::server::local_cache::metrics::{FailedFill, read};
use crate::server::local_cache::testing::{pattern, until};
use crate::{Backend as _, Op, Span};

/// The whole read of `key` from `tee`'s cache, on a task of its own: what a reader collects.
fn reading(tee: &Tee, key: &str) -> tokio::task::JoinHandle<Vec<u8>> {
    reading_span(tee, key, None)
}

/// The read of `span` of `key`, on a task of its own.
fn reading_span(tee: &Tee, key: &str, span: Option<Span>) -> tokio::task::JoinHandle<Vec<u8>> {
    let (cache, key) = (tee.cache.clone(), key.to_owned());
    tokio::spawn(async move {
        let opened = cache.open_read(&key, span).await.expect("the read opens");
        drain(opened.body).await.expect("the body ends").concat()
    })
}

// Catches: a reader that waits for the cache's disk to make the file of its copy before it is
// given its first byte, so that a disk under load holds every miss (a preparation's sidecar).
/// Asserts that a whole read that misses is given all its bytes while the making of its copy's
/// stage file is held, that the copy is kept once that file is made, and that the next read is a
/// hit (no second GET).
#[tokio::test]
async fn a_miss_is_given_to_its_reader_while_the_disk_has_not_made_the_copy_file() {
    let tee = Tee::new("tee-stage-held");
    let bytes = pattern(1000);
    tee.put("cas/b/obj", &bytes).await;
    let creates = &tee.rig.disk.creates;
    let gate = creates.hold();
    let reader = reading(&tee, "cas/b/obj");
    until("the read ended", || reader.is_finished()).await;
    assert_eq!(reader.await.unwrap(), bytes);
    until("the copy's file waits for the disk", || {
        creates.waiting() == 1
    })
    .await;
    assert_eq!(tee.cache.held(), (0, 0));
    gate.add_permits(1);
    tee.settled().await;
    assert_eq!(tee.cache.held(), (1000, 1));
    assert_eq!(kept(&tee), 1);
    let gets = tee.upstream.calls(Op::Get);
    assert_eq!(tee.read("cas/b/obj").await.unwrap(), bytes);
    assert_eq!(tee.upstream.calls(Op::Get), gets);
}

/// The copies and fills the cache kept.
fn kept(tee: &Tee) -> u64 {
    read(&tee.counters().fills)
}

/// Asserts that a range from the first byte that is all of the object, which misses, is given to
/// its reader while the making of its copy's stage file is held, and is kept once it is made.
#[tokio::test]
async fn a_range_from_the_first_byte_is_given_while_the_disk_has_not_made_the_copy_file() {
    let tee = Tee::new("tee-stage-range");
    let bytes = pattern(1000);
    tee.put("cas/b/obj", &bytes).await;
    let gate = tee.rig.disk.creates.hold();
    let all = Some(Span::From {
        first: 0,
        last: Some(999),
    });
    let reader = reading_span(&tee, "cas/b/obj", all);
    until("the read ended", || reader.is_finished()).await;
    assert_eq!(reader.await.unwrap(), bytes);
    until("the copy's file waits for the disk", || {
        tee.rig.disk.creates.waiting() == 1
    })
    .await;
    gate.close();
    tee.settled().await;
    assert_eq!(tee.cache.held(), (1000, 1));
}

/// Asserts that a range from the first byte that is part of the object, which misses, is given to
/// its reader while the making of every stage file is held: such a range keeps no copy of its
/// own, and its reader waits for no file.
#[tokio::test]
async fn a_part_from_the_first_byte_is_given_while_the_disk_makes_no_file() {
    let tee = Tee::new("tee-stage-part");
    let bytes = pattern(1000);
    tee.put("cas/b/obj", &bytes).await;
    let gate = tee.rig.disk.creates.hold();
    let part = Some(Span::From {
        first: 0,
        last: Some(99),
    });
    let reader = reading_span(&tee, "cas/b/obj", part);
    until("the read ended", || reader.is_finished()).await;
    assert_eq!(reader.await.unwrap(), &bytes[..100]);
    gate.close();
    tee.settled().await;
}

/// Asserts that a body past the copy's queue (`fill_chunk` bytes) while its stage file is not
/// made drops the copy as slow and gives the reader every byte: the queue of a copy waiting for
/// its file is bounded, as that of a disk that writes slowly is.
#[tokio::test]
async fn a_body_past_the_queue_while_the_file_is_not_made_drops_only_the_copy() {
    let tee = Tee::with("tee-stage-slow", |config| config.fill_chunk = 300);
    let bytes = pattern(1000);
    tee.put("cas/b/obj", &bytes).await;
    let gate = tee.rig.disk.creates.hold();
    // The first piece reaches the reader, and the copy's writer is at the disk, before the rest
    // of the body comes.
    let pieces = tee.paced.hold_pieces();
    pieces.add_permits(1);
    let reader = reading(&tee, "cas/b/obj");
    until("the copy's file waits for the disk", || {
        tee.rig.disk.creates.waiting() == 1
    })
    .await;
    pieces.add_permits(100);
    until("the read ended", || reader.is_finished()).await;
    assert_eq!(reader.await.unwrap(), bytes);
    // The copy was dropped while its file waited for the disk: the file made after it is removed.
    gate.close();
    until("the copy's file was made", || {
        tee.rig.disk.creates.returned() == 1
    })
    .await;
    tee.settled().await;
    assert_eq!(tee.rig.disk.creates.calls(), 1);
    assert_eq!(read(&tee.counters().staging_files), 0);
    assert_eq!(read(&tee.counters().fills_skipped_slow), 1);
    assert_eq!(read(&tee.counters().fills_skipped), 1);
    assert_eq!(kept(&tee), 0);
    assert_eq!(tee.cache.held(), (0, 0));
}

/// Asserts that a stage file the disk cannot make costs the copy (a failure of the cache's
/// directory) and not the reader, and leaves nothing in the cache.
#[tokio::test]
async fn a_copy_file_the_disk_cannot_make_costs_the_copy_and_not_the_reader() {
    let tee = Tee::new("tee-stage-fails");
    let bytes = pattern(1000);
    tee.put("cas/b/obj", &bytes).await;
    tee.rig.disk.creates.fail();
    assert_eq!(tee.read("cas/b/obj").await.unwrap(), bytes);
    tee.settled().await;
    assert_eq!(tee.counters().failures(FailedFill::LocalIo), 1);
    assert_eq!(kept(&tee), 0);
    assert_eq!(tee.cache.held(), (0, 0));
}

/// Asserts that a copy whose cache handed the lock of its directory on while its GET was on its
/// way makes no stage file at all, keeps nothing, and still gives the reader every byte.
#[tokio::test]
async fn a_copy_whose_lock_was_handed_on_before_its_answer_makes_no_file() {
    let tee = Tee::locked("tee-stage-handed", |_| {});
    let bytes = pattern(1000);
    tee.put("cas/b/first", &bytes).await;
    tee.put("cas/b/obj", &bytes).await;
    // The gate holds every open after the next one, which is the first read's.
    let opens = tee.paced.hold_later_opens();
    assert_eq!(tee.read("cas/b/first").await.unwrap(), bytes);
    tee.settled().await;
    let calls = tee.rig.disk.creates.calls();
    let reader = reading(&tee, "cas/b/obj");
    until("the GET is on its way", || {
        tee.paced.waiting.load(Ordering::SeqCst) == 1
    })
    .await;
    tee.cache.hand_writes();
    opens.add_permits(1);
    until("the read ended", || reader.is_finished()).await;
    assert_eq!(reader.await.unwrap(), bytes);
    tee.settled().await;
    assert_eq!(tee.rig.disk.creates.calls(), calls);
    assert_eq!(tee.cache.held(), (1000, 1));
}
