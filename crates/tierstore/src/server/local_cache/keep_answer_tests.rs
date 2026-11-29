//! When a put through the cache is answered: when the upstream has answered, and not when the
//! copy the cache keeps of it is done (`keep_wait` is zero unless set). The keep ends on a task of
//! its own; a keep that is held or fails never holds or fails the put, and a reader that comes
//! while it runs is served from the upstream and never sees the copy half made.

use bytes::Bytes;
use futures::StreamExt as _;
use futures::stream;

use super::super::metrics::{SkippedKeep, read};
use super::super::testing::{Quirk, Rig, until};
use super::super::{CacheConfig, locked};
use crate::{Backend, Op, PartBody};

/// A body of one chunk holding `bytes`.
fn whole(bytes: &[u8]) -> PartBody<'static> {
    let chunk = Bytes::copy_from_slice(bytes);
    stream::once(async move { Ok(chunk) }).boxed()
}

/// A rig that writes through with the wait of a cache whose settings do not name one.
fn answering(name: &str) -> Rig {
    Rig::with(name, |config| {
        config.write_through = true;
        config.keep_wait = CacheConfig::new("/c", 1, Vec::new()).keep_wait;
    })
}

/// Whether no keep is running: its place in the table of the fills is gone and nothing is staged.
fn settled(rig: &Rig) -> bool {
    locked(&rig.cache.inner.flights).is_empty() && rig.staged_files() == 0
}

/// Asserts that a put is answered as soon as the upstream has the object, with its keep held at
/// the disk: the answer comes while the disk is still held, nothing is counted as expired, and
/// the put is counted as a write through. While the keep is held, a read is served
/// from the upstream with the whole object and the cache holds no entry and no data file of it
/// (no half-made copy is seen). Once the disk is let go the keep ends alone, the object is in the
/// cache, and the next read is a hit with no call to the upstream. Catches a put that waits for
/// its keep (the default wait was 5 s, past which the put was counted as expired).
#[tokio::test(start_paused = true)]
async fn a_put_is_answered_when_the_upstream_has_it_and_its_keep_ends_alone() {
    let rig = answering("tscache-keep-answer");
    let key = "cas/b/answered";
    let held = rig.disk.hold_writes();
    let made = rig.cache.put_stream(key, Some(8), whole(b"answered"));
    assert_eq!(made.await, Ok(()));
    assert_eq!(read(&rig.cache.counters().keeps_expired), 0);
    assert_eq!(read(&rig.cache.counters().writes_through), 1);
    assert!(rig.tamper.memory.get(key, None).await.is_ok());
    // The keep has its place in the table of the fills (it runs on its own task, which may not
    // have begun when the put was answered): a reader now finds it and does not fill.
    until("the keep took its place", || {
        !locked(&rig.cache.inner.flights).is_empty()
    })
    .await;

    let gets = rig.calls(Op::Get);
    assert_eq!(rig.get(key).await.unwrap(), "answered");
    assert!(rig.calls(Op::Get) > gets, "the read went to the upstream");
    assert_eq!(rig.cache.held(), (0, 0));
    assert!(!rig.has_file(key));

    held.add_permits(16);
    until("the keep ended", || {
        rig.cache.held() == (8, 1) && settled(&rig)
    })
    .await;
    let gets = rig.calls(Op::Get);
    assert_eq!(rig.get(key).await.unwrap(), "answered");
    assert_eq!(rig.calls(Op::Get), gets);
}

/// Asserts that a keep held at the link of its data file, the last step before the index, is not
/// seen by a reader: the sidecar may be in place, but a read is served from the upstream whole and
/// the cache holds no entry until the link is let go, and the put was answered before it.
#[tokio::test(start_paused = true)]
async fn a_reader_never_sees_a_copy_held_before_the_index() {
    let rig = answering("tscache-keep-answer-link");
    let key = "cas/b/linking";
    let held = rig.disk.hold_links();
    let made = rig.cache.put_stream(key, Some(7), whole(b"linking"));
    assert_eq!(made.await, Ok(()));
    until("the keep reached the link", || {
        !locked(&rig.disk.linked).is_empty()
    })
    .await;
    assert_eq!(rig.get(key).await.unwrap(), "linking");
    assert_eq!(rig.cache.held(), (0, 0));

    held.open();
    until("the keep ended", || {
        rig.cache.held() == (7, 1) && settled(&rig)
    })
    .await;
    assert_eq!(rig.get(key).await.unwrap(), "linking");
}

/// Asserts that keeps that fail never fail the put: a link that fails, and a stage file that
/// cannot be made (the cache's stage directory is gone), each answer the put `Ok` with the object
/// at the upstream, are counted as `io` once the keep has ended, and leave no entry, no file in the
/// stage directory and no place in the table of the fills.
#[tokio::test(start_paused = true)]
async fn a_keep_that_fails_never_fails_the_put() {
    let rig = answering("tscache-keep-answer-fails");
    rig.disk
        .set(Quirk::LinkFails(std::io::ErrorKind::PermissionDenied));
    let made = rig
        .cache
        .put_stream("cas/b/unlinked", Some(3), whole(b"one"));
    assert_eq!(made.await, Ok(()));
    until("the first keep ended", || {
        rig.cache.counters().keeps_skipped(SkippedKeep::Io) == 1 && settled(&rig)
    })
    .await;

    rig.disk.set(Quirk::None);
    let stage = rig.config.path.join(".stage");
    std::fs::remove_dir(&stage).unwrap();
    let made = rig
        .cache
        .put_stream("cas/b/unstaged", Some(3), whole(b"two"));
    assert_eq!(made.await, Ok(()));
    until("the second keep ended", || {
        locked(&rig.cache.inner.flights).is_empty()
            && rig.cache.counters().keeps_skipped(SkippedKeep::Io) == 2
    })
    .await;
    std::fs::create_dir(&stage).unwrap();
    assert_eq!(rig.cache.held(), (0, 0));
    assert_eq!(rig.staged_files(), 0);
    for key in ["cas/b/unlinked", "cas/b/unstaged"] {
        assert!(rig.tamper.memory.get(key, None).await.is_ok(), "{key}");
    }
    assert_eq!(read(&rig.cache.counters().keeps_expired), 0);
}
