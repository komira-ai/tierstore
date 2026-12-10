//! A node's outbox on the crash-modelling file system: its bounds, the freeing of its lane files
//! as their records pass, a record it cannot read or finds twice, a body that fails, and a lane
//! file it cannot make ahead.

use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::{StreamExt as _, stream};
use tierstore_journal::fake::{MemFs, Op};
use tokio::sync::Notify;

use super::LaneError;
use super::files::{LaneFiles, LaneName};
use super::format::FRAME_BYTES;
use super::format::{Level, Outcome};
use super::lanes::LaneConfig;
use super::node::{Behind, Found, OpenPrefix, Outbox, OutboxSettings, Reserve, Slot};
use super::replay_tests::{raw_fields, raw_record};
use super::testing::{self, Unmade};
use crate::outbox_copier::CopierConfig;
use crate::server::local_cache::testing::wait_until;
use crate::{Backend, Error, MemoryBackend, TestClock, TokioSleeper};

/// An outbox over `files` whose keys under `wb/` may be written behind, copying to `upstream`: at
/// most `max_records` records, lanes of one byte.
fn outbox(files: Arc<dyn LaneFiles>, upstream: &Arc<MemoryBackend>, max_records: usize) -> Outbox {
    opened(files, upstream, max_records).unwrap()
}

/// The same, with the answer of the open.
fn opened(
    files: Arc<dyn LaneFiles>,
    upstream: &Arc<MemoryBackend>,
    max_records: usize,
) -> Result<Outbox, LaneError> {
    let settings = OutboxSettings {
        path: "/unused".into(),
        lanes: LaneConfig {
            lanes: NonZeroUsize::MIN,
            lane_bytes: 1,
        },
        copier: CopierConfig {
            copy_parallel: NonZeroUsize::MIN,
            retry_min: Duration::from_millis(1),
            retry_max: Duration::from_millis(1),
            max_records: NonZeroUsize::new(max_records).unwrap(),
        },
        open: vec![OpenPrefix {
            prefix: "wb/".to_owned(),
            order: None,
        }],
        ..OutboxSettings::at("/unused".into())
    };
    let upstream: Arc<dyn Backend> = upstream.clone();
    let clock = Arc::new(TestClock::new());
    Outbox::open(files, &settings, upstream, clock, Arc::new(TokioSleeper))
}

fn behind() -> Behind {
    ordered(None)
}

/// A `disk` write under `wb/`, of the order group `order` if one is given.
fn ordered(order: Option<&str>) -> Behind {
    Behind {
        level: Level::Disk,
        open: OpenPrefix {
            prefix: "wb/".to_owned(),
            order: order.map(str::to_owned),
        },
    }
}

fn slot(outbox: &Outbox, key: &str) -> Slot {
    match outbox.reserve(key) {
        Reserve::Behind(slot) => slot,
        Reserve::Through => panic!("{key} goes through"),
        Reserve::Held => panic!("{key} is held"),
        Reserve::NotOwner => panic!("{key} is another process's"),
    }
}

async fn put(outbox: &Outbox, key: &str, bytes: &'static [u8]) {
    put_as(outbox, &behind(), key, bytes).await;
}

async fn put_as(outbox: &Outbox, behind: &Behind, key: &str, bytes: &'static [u8]) {
    let body = stream::iter([Ok(Bytes::from_static(bytes))]).boxed();
    let slot = slot(outbox, key);
    outbox
        .put(slot, behind, key, false, None, body)
        .await
        .unwrap();
}

/// The lane files that hold bytes: a removed one is cut to none in the fake.
fn files_with_bytes(fs: &MemFs<LaneName>) -> usize {
    let names = LaneFiles::list(fs).unwrap();
    names
        .into_iter()
        .filter(|name| fs.current(*name).is_some_and(|bytes| !bytes.is_empty()))
        .count()
}

/// Lane files are made by the first record; each record moves its lane to a new file, so three
/// records are in three files. Once all have passed, the floor is past them and the two files the
/// lane moved off are removed, but not while a read holds one; the current file stays.
#[tokio::test]
async fn a_lane_file_is_removed_once_its_records_pass_unless_a_read_holds_it() {
    let fs = MemFs::<LaneName>::default();
    let unmade = Arc::new(Unmade::new(fs.clone()));
    let upstream = Arc::new(MemoryBackend::new());
    let outbox = Arc::new(outbox(unmade.clone(), &upstream, 10));
    let none = unmade.list().unwrap_err();
    assert_eq!(
        none.kind(),
        std::io::ErrorKind::NotFound,
        "no record, no directory"
    );
    assert!(fs.names().is_empty(), "no record, no file");
    for key in ["wb/a", "wb/b", "wb/c"] {
        put(&outbox, key, b"bytes").await;
    }
    let Some(Found::Live(held)) = outbox.lookup("wb/a") else {
        panic!("wb/a is live");
    };
    assert_eq!(files_with_bytes(&fs), 3);
    let halt = Arc::new(Notify::new());
    let running = tokio::spawn({
        let (outbox, halt) = (Arc::clone(&outbox), Arc::clone(&halt));
        async move { outbox.run(&halt).await }
    });
    wait_until("every record passed", || outbox.unpassed() == 0).await;
    wait_until("the floor past them", || outbox.floor() == 4).await;
    outbox.settle().await;
    assert_eq!(files_with_bytes(&fs), 2, "wb/a's file is read");
    drop(held);
    outbox.settle().await;
    assert_eq!(files_with_bytes(&fs), 1, "the current file stays");
    for key in ["wb/a", "wb/b", "wb/c"] {
        assert_eq!(upstream.get(key, None).await.unwrap(), "bytes");
    }
    halt.notify_one();
    running.await.unwrap();
}

/// Past `max_records` (the records held and the writes on their way), a write of a key with no
/// record goes through, and one of a key with a record is held; a slot given up is free again.
#[tokio::test]
async fn a_write_past_max_records_goes_through_or_is_held_by_its_key() {
    let fs = MemFs::<LaneName>::default();
    let upstream = Arc::new(MemoryBackend::new());
    let outbox = outbox(Arc::new(fs), &upstream, 1);
    drop(slot(&outbox, "wb/a"));
    put(&outbox, "wb/a", b"one").await;
    assert!(matches!(outbox.reserve("wb/b"), Reserve::Through));
    assert!(matches!(outbox.reserve("wb/a"), Reserve::Held));
    assert!(outbox.has_record("wb/a"));
    assert!(!outbox.has_record("wb/b"));
}

/// A record of a kind this release cannot read and must keep: the outbox takes no write while it
/// is there, its file is never removed, and the floor stays at it, so the next replay keeps it.
#[tokio::test]
async fn a_record_the_outbox_cannot_read_holds_the_floor_and_sends_writes_through() {
    let fs = MemFs::<LaneName>::default();
    let kept = raw_record(&raw_fields(1, 9, 1), b"body", 6, Outcome::Live);
    fs.write_file(LaneName(1), 0, &kept).unwrap();
    fs.sync_file(LaneName(1)).unwrap();
    fs.sync_names().unwrap();
    let upstream = Arc::new(MemoryBackend::new());
    let outbox = outbox(Arc::new(fs.clone()), &upstream, 10);
    assert!(matches!(outbox.reserve("wb/a"), Reserve::Through));
    outbox.settle().await;
    assert_eq!(outbox.floor(), 6);
    assert_eq!(fs.current(LaneName(1)).unwrap(), kept);
}

/// A directory the outbox cannot list for another reason than its absence refuses the open, and
/// the fake that models it refuses to make a lane file that is there.
#[tokio::test]
async fn an_outbox_whose_directory_cannot_be_listed_does_not_open() {
    let fs = MemFs::<LaneName>::default();
    let unlisted = Arc::new(Unmade::refusing(
        fs.clone(),
        std::io::ErrorKind::PermissionDenied,
    ));
    let upstream = Arc::new(MemoryBackend::new());
    let refused = opened(unlisted.clone(), &upstream, 10).err();
    assert!(
        matches!(&refused, Some(LaneError::Dir { source }) if source.kind() == std::io::ErrorKind::PermissionDenied),
        "{refused:?}"
    );
    assert!(fs.names().is_empty(), "nothing made");
    unlisted.make_dir().unwrap();
    unlisted.create(LaneName(1)).unwrap();
    let again = unlisted.create(LaneName(1)).unwrap_err();
    assert_eq!(again.kind(), std::io::ErrorKind::AlreadyExists);
}

/// A read of a record whose chunk frame was damaged on the disk, to a length of none or one longer
/// than any chunk, fails at the frame, and does not give bytes the frame no longer vouches for.
#[tokio::test]
async fn a_read_of_a_record_whose_frame_is_damaged_fails() {
    let fs = MemFs::<LaneName>::default();
    let upstream = Arc::new(MemoryBackend::new());
    let outbox = outbox(Arc::new(fs.clone()), &upstream, 10);
    put(&outbox, "wb/a", b"payload-of-a").await;
    let (name, at) = LaneFiles::list(&fs)
        .unwrap()
        .into_iter()
        .find_map(|name| {
            let bytes = fs.current(name)?;
            let at = bytes.windows(12).position(|w| w == b"payload-of-a")?;
            Some((name, at))
        })
        .unwrap();
    let frame = u64::try_from(at - FRAME_BYTES).unwrap();
    for length in [[0; 4], [0xff; 4]] {
        fs.write_file(name, frame, &length).unwrap();
        let Some(Found::Live(record)) = outbox.lookup("wb/a") else {
            panic!("wb/a is live");
        };
        let read: Vec<_> = outbox.body(record, Some((0, 4))).collect().await;
        assert_eq!(read.len(), 1, "{length:?}: {read:?}");
        assert!(read[0].is_err(), "{length:?}: {read:?}");
    }
}

/// Records written under a bound of ten and replayed under a bound of one are all indexed, served
/// and copied: what was acknowledged is never dropped by a lower bound, and the record of an
/// order group is copied as the others are.
#[tokio::test]
async fn records_replayed_past_a_lowered_bound_are_all_copied() {
    let fs = MemFs::<LaneName>::default();
    let upstream = Arc::new(MemoryBackend::new());
    {
        let first = outbox(Arc::new(fs.clone()), &upstream, 10);
        put(&first, "wb/a", b"one").await;
        put(&first, "wb/b", b"two").await;
        put_as(&first, &ordered(Some("log")), "wb/c", b"three").await;
    }
    let outbox = Arc::new(outbox(Arc::new(fs.clone()), &upstream, 1));
    assert_eq!(outbox.unpassed(), 3);
    for key in ["wb/a", "wb/b", "wb/c"] {
        assert!(matches!(outbox.lookup(key), Some(Found::Live(_))), "{key}");
    }
    assert!(matches!(outbox.reserve("wb/d"), Reserve::Through));
    let halt = Arc::new(Notify::new());
    let running = tokio::spawn({
        let (outbox, halt) = (Arc::clone(&outbox), Arc::clone(&halt));
        async move { outbox.run(&halt).await }
    });
    wait_until("every record passed", || outbox.unpassed() == 0).await;
    for (key, body) in [("wb/a", "one"), ("wb/b", "two"), ("wb/c", "three")] {
        assert_eq!(upstream.get(key, None).await.unwrap(), body, "{key}");
    }
    halt.notify_one();
    running.await.unwrap();
}

/// A put whose body fails, and whose void end cannot then be written either, answers the body's
/// own error and leaves no record: nothing reads, nothing waits to be copied, and the key's slot
/// is free.
#[tokio::test]
async fn a_put_whose_body_fails_and_whose_end_cannot_be_written_leaves_no_record() {
    let fs = MemFs::<LaneName>::default();
    let upstream = Arc::new(MemoryBackend::new());
    let outbox = outbox(Arc::new(fs.clone()), &upstream, 10);
    let failing = fs.clone();
    let failed = stream::once(async move {
        failing.fail(Op::WriteAt, None, 0, std::io::ErrorKind::Other);
        Err(Error::Other("the client went away".to_owned()))
    });
    let body = stream::iter([Ok(Bytes::from_static(b"part"))])
        .chain(failed)
        .boxed();
    let slot = slot(&outbox, "wb/a");
    let put = outbox.put(slot, &behind(), "wb/a", false, None, body).await;
    let Err(Error::Other(message)) = put else {
        panic!("{put:?}");
    };
    assert_eq!(message, "the client went away");
    assert!(outbox.lookup("wb/a").is_none());
    assert_eq!(outbox.unpassed(), 0);
    assert!(matches!(outbox.reserve("wb/a"), Reserve::Behind(_)));
}

/// A record found in two lane files (a move of it cut short by a crash) is indexed once, from the
/// first file, and copied; its second copy is dead bytes.
#[tokio::test]
async fn a_record_found_in_two_lane_files_is_indexed_once_and_copied() {
    let fs = MemFs::<LaneName>::default();
    let header = testing::put("wb/a", Level::Disk).encode().unwrap();
    let record = raw_record(&header[8..], b"body", 5, Outcome::Live);
    for name in [LaneName(1), LaneName(2)] {
        fs.write_file(name, 0, &record).unwrap();
        fs.sync_file(name).unwrap();
    }
    fs.sync_names().unwrap();
    let upstream = Arc::new(MemoryBackend::new());
    let outbox = Arc::new(outbox(Arc::new(fs), &upstream, 10));
    assert_eq!(outbox.unpassed(), 1);
    assert!(matches!(outbox.lookup("wb/a"), Some(Found::Live(_))));
    let halt = Arc::new(Notify::new());
    let running = tokio::spawn({
        let (outbox, halt) = (Arc::clone(&outbox), Arc::clone(&halt));
        async move { outbox.run(&halt).await }
    });
    wait_until("the record passed", || outbox.unpassed() == 0).await;
    assert_eq!(upstream.get("wb/a", None).await.unwrap(), "body");
    halt.notify_one();
    running.await.unwrap();
}

/// A settling that cannot make the next lane file ahead goes on: it makes none, and the next
/// write that needs a file makes it itself, under a name of its own.
#[tokio::test]
async fn a_settling_that_cannot_make_the_next_lane_file_goes_on() {
    let fs = MemFs::<LaneName>::default();
    let upstream = Arc::new(MemoryBackend::new());
    let outbox = outbox(Arc::new(fs.clone()), &upstream, 10);
    put(&outbox, "wb/a", b"a").await;
    put(&outbox, "wb/b", b"b").await;
    assert_eq!(
        LaneFiles::list(&fs).unwrap(),
        [LaneName(1), LaneName(2)],
        "no spare is made yet"
    );
    fs.fail(Op::SetLen, None, 0, std::io::ErrorKind::Other);
    outbox.settle().await;
    assert_eq!(
        LaneFiles::list(&fs).unwrap(),
        [LaneName(1), LaneName(2)],
        "the spare was not made"
    );
    put(&outbox, "wb/c", b"c").await;
    assert_eq!(
        LaneFiles::list(&fs).unwrap(),
        [LaneName(1), LaneName(2), LaneName(4)],
        "the name the failed make took is not used again"
    );
    assert_eq!(outbox.unpassed(), 3);
}
