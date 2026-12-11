//! A node's outbox on the crash-modelling file system: its bounds, the freeing of its lane files
//! as their records pass, a record it cannot read or finds twice, a body that fails, a lane file
//! it cannot make ahead, and a settling under way when the cache loses its lock.

use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::{StreamExt as _, stream};
use tierstore_journal::fake::{MemFs, Op};
use tierstore_limits::Manager;
use tokio::sync::Notify;

use super::files::{LaneFiles, LaneName};
use super::format::FRAME_BYTES;
use super::format::{Level, Outcome};
use super::lanes::LaneConfig;
use super::node::{Behind, Found, OpenPrefix, Outbox, OutboxSettings, Reserve, Slot, Through};
use super::replay_tests::{raw_fields, raw_record};
use super::testing::{self, HeldSyncs, Unmade};
use super::{LaneError, floor};
use crate::outbox_copier::CopierConfig;
use crate::server::local_cache::testing::wait_until;
use crate::server::treefs::testing::{Logged, logged};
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
    opened_with(files, upstream, |settings| {
        settings.copier.max_records = NonZeroUsize::new(max_records).unwrap();
    })
}

/// The same, with the settings `change` makes: at most 10 records, lanes of one byte.
fn opened_with(
    files: Arc<dyn LaneFiles>,
    upstream: &Arc<MemoryBackend>,
    change: impl FnOnce(&mut OutboxSettings),
) -> Result<Outbox, LaneError> {
    let mut settings = OutboxSettings {
        path: "/unused".into(),
        lanes: LaneConfig {
            lanes: NonZeroUsize::MIN,
            lane_bytes: 1,
        },
        copier: CopierConfig {
            copy_parallel: NonZeroUsize::MIN,
            retry_min: Duration::from_millis(1),
            retry_max: Duration::from_millis(1),
            max_records: NonZeroUsize::new(10).unwrap(),
        },
        open: vec![OpenPrefix {
            prefix: "wb/".to_owned(),
            order: None,
        }],
        ..OutboxSettings::at("/unused".into(), 1 << 30)
    };
    change(&mut settings);
    let upstream: Arc<dyn Backend> = upstream.clone();
    let clock = Arc::new(TestClock::new());
    Outbox::open(
        files,
        &settings,
        upstream,
        clock,
        Arc::new(TokioSleeper),
        Manager::unlimited(),
    )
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
    match outbox.reserve(&behind(), key) {
        Reserve::Behind(slot) => slot,
        Reserve::Through => panic!("{key} goes through"),
        Reserve::Refused(why) => panic!("{key} is refused: {why}"),
        Reserve::NotOwner => panic!("{key} is another process's"),
    }
}

/// Asserts that a write of `key` goes through, counted for `why`.
fn goes_through(outbox: &Outbox, key: &str, why: Through) {
    let before = outbox.written_through(why);
    assert!(
        matches!(outbox.reserve(&behind(), key), Reserve::Through),
        "{key}"
    );
    assert_eq!(outbox.written_through(why), before + 1, "{key}: {why:?}");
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

/// Runs the copier alone until every record has passed, then stops it: what passed waits for the
/// next settling.
async fn copy_all(outbox: &Arc<Outbox>) {
    let copying = tokio::spawn({
        let outbox = Arc::clone(outbox);
        async move { outbox.copier().run().await }
    });
    wait_until("every copy answered", || outbox.copier().unpassed() == 0).await;
    outbox.copier().stop();
    copying.await.unwrap();
}

/// A settling of what passed, run on its own task.
fn settle_on_task(outbox: &Arc<Outbox>) -> tokio::task::JoinHandle<()> {
    let outbox = Arc::clone(outbox);
    tokio::spawn(async move { outbox.settle().await })
}

/// A settling that took what passed out of the index before the cache lost its lock, and had not
/// begun to write into the directory, writes nothing there after the loss: no floor, no lane file
/// removed, none made ahead; and the loss does not wait for it. The settling is held between the
/// two by a write on its way, whose record's one write into its lane is held while it holds the
/// lanes' sequence lock, which the settling takes to find the floor. Catches a settling that writes
/// the floor and removes lane files after the loss, while the process that took the lock may be
/// replaying the directory.
#[tokio::test]
async fn a_settling_past_its_check_when_the_lock_is_lost_writes_nothing_into_the_directory() {
    let fs = MemFs::<LaneName>::default();
    let held = Arc::new(HeldSyncs::new(fs.clone()));
    let upstream = Arc::new(MemoryBackend::new());
    let outbox = Arc::new(outbox(held.clone(), &upstream, 10));
    put(&outbox, "wb/a", b"a").await;
    put(&outbox, "wb/b", b"b").await;
    copy_all(&outbox).await;
    let holding = held.hold_writes();
    let writing = tokio::spawn({
        let outbox = Arc::clone(&outbox);
        async move { put(&outbox, "wb/c", b"c").await }
    });
    wait_until("wb/c's record is being written", || {
        held.held_calls() == (1, 0)
    })
    .await;
    let settling = settle_on_task(&outbox);
    wait_until("the settling took wb/a and wb/b out", || {
        outbox.unpassed() == 0
    })
    .await;
    outbox.lose().await;
    assert!(!outbox.takes_writes());
    drop(holding);
    writing.await.unwrap();
    settling.await.unwrap();
    assert_eq!(outbox.unpassed(), 1, "wb/c is held");
    assert_eq!(outbox.floor(), 0, "no floor is written");
    assert_eq!(LaneFiles::read_floor(&fs).unwrap(), None, "no floor file");
    assert_eq!(files_with_bytes(&fs), 3, "no lane file is removed");
    assert_eq!(
        LaneFiles::list(&fs).unwrap(),
        [LaneName(1), LaneName(2), LaneName(3)],
        "no lane file is made ahead"
    );
}

/// A settling that is writing into the directory when the cache loses its lock ends its writes
/// before the loss returns: the loss waits for it (held in its sync of the directory, once it made
/// the next lane file), and the outbox takes writes until then. Catches a loss that returns while
/// a settling may still write the floor or remove lane files.
#[tokio::test]
async fn the_loss_of_the_lock_waits_for_a_settling_writing_into_the_directory() {
    let fs = MemFs::<LaneName>::default();
    let held = Arc::new(HeldSyncs::new(fs.clone()));
    let upstream = Arc::new(MemoryBackend::new());
    let outbox = Arc::new(outbox(held.clone(), &upstream, 10));
    put(&outbox, "wb/a", b"a").await;
    put(&outbox, "wb/b", b"b").await;
    copy_all(&outbox).await;
    let holding = held.hold_dir_syncs();
    let settling = settle_on_task(&outbox);
    wait_until("the settling made the next lane file", || {
        held.held_calls() == (0, 1)
    })
    .await;
    let losing = outbox.lose();
    tokio::pin!(losing);
    assert!(
        futures::poll!(losing.as_mut()).is_pending(),
        "the loss waits for the settling"
    );
    assert!(outbox.takes_writes(), "not stopped while it waits");
    drop(holding);
    losing.await;
    assert!(!outbox.takes_writes());
    assert_eq!(
        outbox.floor(),
        3,
        "the floor was written before the loss returned"
    );
    assert_eq!(
        LaneFiles::read_floor(&fs).unwrap().as_deref(),
        Some(floor::encode(3).as_slice())
    );
    assert_eq!(files_with_bytes(&fs), 1, "wb/a's lane file was removed");
    settling.await.unwrap();
}

/// Past `max_records` (the records held and the writes on their way), a write of a key with no
/// record goes through, and one of a key with a record is refused, naming the limit; a slot
/// given up is free again.
#[tokio::test]
async fn a_write_past_max_records_goes_through_or_is_held_by_its_key() {
    let fs = MemFs::<LaneName>::default();
    let upstream = Arc::new(MemoryBackend::new());
    let outbox = outbox(Arc::new(fs), &upstream, 1);
    drop(slot(&outbox, "wb/a"));
    put(&outbox, "wb/a", b"one").await;
    goes_through(&outbox, "wb/b", Through::Records);
    let Reserve::Refused(why) = outbox.reserve(&behind(), "wb/a") else {
        panic!("wb/a is taken");
    };
    assert_eq!(
        why,
        "wb/a has a write behind that has not reached the upstream yet, and the outbox is full: \
         outbox_records: budget 1, held 1 (1 in use), needed 1: every item that holds it is in use"
    );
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
    goes_through(&outbox, "wb/a", Through::Unreadable);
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
    goes_through(&outbox, "wb/d", Through::Records);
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
    assert!(matches!(
        outbox.reserve(&behind(), "wb/a"),
        Reserve::Behind(_)
    ));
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

/// A failed sync of the lane file that holds a `page` record and the `disk` record whose sync
/// failed, after the kernel dropped their pages: the `disk` put fails, both records are lost on
/// the live node (named by key in the log, counted, out of the index and never sent), the record
/// synced before them stays and is copied, and from then on a write goes through for
/// `sync_failed`, or is refused for the key whose record stays.
#[tokio::test]
async fn a_failed_sync_names_the_records_it_lost_and_writes_through_after() {
    let held = Arc::new(HeldSyncs::new(MemFs::<LaneName>::default()));
    let upstream = Arc::new(MemoryBackend::new());
    let outbox = Arc::new(
        opened_with(held.clone(), &upstream, |settings| {
            settings.lanes.lane_bytes = 1 << 20;
        })
        .unwrap(),
    );
    put(&outbox, "wb/z", b"synced").await;
    let page = Behind {
        level: Level::Page,
        ..behind()
    };
    put_as(&outbox, &page, "wb/a", b"in the page cache").await;
    held.drop_pages_at_next_sync();
    let log = Logged::default();
    let failed = {
        let _logging = logged(&log, tracing::Level::WARN);
        let body = stream::iter([Ok(Bytes::from_static(b"to be synced"))]).boxed();
        let slot = slot(&outbox, "wb/b");
        outbox.put(slot, &behind(), "wb/b", false, None, body).await
    };
    assert!(failed.is_err(), "{failed:?}");
    let text = log.text();
    for (seq, key) in [(2, "wb/a"), (3, "wb/b")] {
        let line = format!(
            "tierstore: outbox: record {seq} of {key} is lost: a sync of its lane file failed, and it does not read back"
        );
        assert!(text.contains(&line), "{key}: {text}");
    }
    assert!(!text.contains("wb/z"), "{text}");
    assert_eq!(outbox.lost(), 2);
    assert!(outbox.lookup("wb/a").is_none());
    assert!(outbox.lookup("wb/b").is_none());
    assert!(matches!(outbox.lookup("wb/z"), Some(Found::Live(_))));
    assert_eq!(outbox.unpassed(), 1);

    goes_through(&outbox, "wb/c", Through::SyncFailed);
    goes_through(&outbox, "wb/a", Through::SyncFailed);
    assert_eq!(outbox.written_through(Through::SyncFailed), 2);
    let Reserve::Refused(why) = outbox.reserve(&behind(), "wb/z") else {
        panic!("wb/z is not refused");
    };
    assert_eq!(
        why,
        "wb/z has a write behind that has not reached the upstream yet, and the outbox takes no \
         write since a sync of its lane files failed"
    );

    let halt = Arc::new(Notify::new());
    let running = tokio::spawn({
        let (outbox, halt) = (Arc::clone(&outbox), Arc::clone(&halt));
        async move { outbox.run(&halt).await }
    });
    wait_until("wb/z passed", || outbox.unpassed() == 0).await;
    assert_eq!(upstream.get("wb/z", None).await.unwrap(), "synced");
    for key in ["wb/a", "wb/b"] {
        assert!(upstream.get(key, None).await.is_err(), "{key} was sent");
    }
    assert_eq!(outbox.copier().counts().lost, 2);
    halt.notify_one();
    running.await.unwrap();
}

/// A failed sync whose records all read back loses none: they stay and are copied, though the
/// outbox takes no write behind after it.
#[tokio::test]
async fn a_failed_sync_whose_records_read_back_loses_none() {
    let held = Arc::new(HeldSyncs::new(MemFs::<LaneName>::default()));
    let upstream = Arc::new(MemoryBackend::new());
    let outbox = Arc::new(
        opened_with(held.clone(), &upstream, |settings| {
            settings.lanes.lane_bytes = 1 << 20;
        })
        .unwrap(),
    );
    held.fail_next_sync();
    let body = stream::iter([Ok(Bytes::from_static(b"kept"))]).boxed();
    let slot = slot(&outbox, "wb/a");
    let failed = outbox.put(slot, &behind(), "wb/a", false, None, body).await;
    assert!(failed.is_err(), "{failed:?}");
    assert_eq!(outbox.lost(), 0);
    assert!(matches!(outbox.lookup("wb/a"), Some(Found::Live(_))));
    goes_through(&outbox, "wb/b", Through::SyncFailed);
    let halt = Arc::new(Notify::new());
    let running = tokio::spawn({
        let (outbox, halt) = (Arc::clone(&outbox), Arc::clone(&halt));
        async move { outbox.run(&halt).await }
    });
    wait_until("wb/a passed", || outbox.unpassed() == 0).await;
    assert_eq!(upstream.get("wb/a", None).await.unwrap(), "kept");
    halt.notify_one();
    running.await.unwrap();
}
