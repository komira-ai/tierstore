//! A node's outbox on the crash-modelling file system: its bounds, the freeing of its lane files
//! as their records pass, and a record it cannot read.

use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::{StreamExt as _, stream};
use tierstore_journal::fake::MemFs;
use tokio::sync::Notify;

use super::files::{LaneFiles, LaneName};
use super::format::{Level, Outcome};
use super::lanes::LaneConfig;
use super::node::{Behind, Found, OpenPrefix, Outbox, OutboxSettings, Reserve, Slot};
use super::replay_tests::{raw_fields, raw_record};
use super::testing::Unmade;
use crate::outbox_copier::CopierConfig;
use crate::server::local_cache::testing::wait_until;
use crate::{Backend, MemoryBackend, TestClock, TokioSleeper};

/// An outbox over `files` whose keys under `wb/` may be written behind, copying to `upstream`: at
/// most `max_records` records, lanes of one byte.
fn outbox(files: Arc<dyn LaneFiles>, upstream: &Arc<MemoryBackend>, max_records: usize) -> Outbox {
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
    };
    let upstream: Arc<dyn Backend> = upstream.clone();
    let open = vec![OpenPrefix {
        prefix: "wb/".to_owned(),
        order: None,
    }];
    let clock = Arc::new(TestClock::new());
    Outbox::open(
        files,
        &settings,
        open,
        upstream,
        clock,
        Arc::new(TokioSleeper),
    )
    .unwrap()
}

fn behind() -> Behind {
    Behind {
        level: Level::Disk,
        open: OpenPrefix {
            prefix: "wb/".to_owned(),
            order: None,
        },
    }
}

fn slot(outbox: &Outbox, key: &str) -> Slot {
    match outbox.reserve(key) {
        Reserve::Behind(slot) => slot,
        Reserve::Through => panic!("{key} goes through"),
        Reserve::Held => panic!("{key} is held"),
    }
}

async fn put(outbox: &Outbox, key: &str, bytes: &'static [u8]) {
    let body = stream::iter([Ok(Bytes::from_static(bytes))]).boxed();
    let slot = slot(outbox, key);
    outbox
        .put(slot, &behind(), key, false, None, body)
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
