//! The outbox at a hand-over of the cache lock (6.5), on the crash-modelling file system: what it
//! syncs, what it waits for, and that it takes no write from the stop of its writes on.

use std::io;
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::channel::mpsc;
use futures::{StreamExt as _, stream};
use tierstore_journal::fake::{Crash, Keep, MemFs, Op};
use tierstore_limits::Manager;

use crate::outbox_copier::CopierConfig;
use crate::server::outbox::files::{LaneFiles, LaneName};
use crate::server::outbox::format::Level;
use crate::server::outbox::lanes::LaneConfig;
use crate::server::outbox::node::{
    Behind, Found, OpenPrefix, Outbox, OutboxSettings, PeerSettings, Reserve,
};
use crate::{Backend, Error, MemoryBackend, TestClock, TokioSleeper};

fn open_prefix() -> OpenPrefix {
    OpenPrefix {
        prefix: "wb/".to_owned(),
        order: None,
        claim_segments: None,
    }
}

/// An outbox over `fs` whose keys under `wb/` may be written behind, with two lanes; its copier is
/// not run.
fn outbox(fs: &MemFs<LaneName>) -> Arc<Outbox> {
    let settings = OutboxSettings {
        path: "/unused".into(),
        budget: 1 << 30,
        high_water: 80,
        max_age: Duration::from_secs(60),
        lanes: LaneConfig {
            lanes: NonZeroUsize::MIN.saturating_add(1),
            lane_bytes: 1 << 20,
        },
        copier: CopierConfig {
            copy_parallel: NonZeroUsize::MIN,
            retry_min: Duration::from_millis(1),
            retry_max: Duration::from_millis(1),
            max_records: NonZeroUsize::MIN.saturating_add(9),
        },
        open: vec![open_prefix()],
        barrier_wait: OutboxSettings::BARRIER_WAIT,
        ordered: Vec::new(),
        state_prefix: None,
        report_interval: OutboxSettings::REPORT_INTERVAL,
        report_keys: OutboxSettings::REPORT_KEYS,
        earlier_max: OutboxSettings::EARLIER_MAX,
        peer: PeerSettings::default(),
    };
    let files: Arc<dyn LaneFiles> = Arc::new(fs.clone());
    let upstream: Arc<dyn Backend> = Arc::new(MemoryBackend::new());
    let clock = Arc::new(TestClock::new());
    let sleeper = Arc::new(TokioSleeper);
    let opened = Outbox::open(
        files,
        &settings,
        upstream,
        clock,
        sleeper,
        Manager::unlimited(),
    );
    Arc::new(opened.unwrap())
}

fn page() -> Behind {
    Behind {
        level: Level::Page,
        open: open_prefix(),
    }
}

/// Writes a `page` put of `bytes` to `key` behind.
async fn put(outbox: &Outbox, key: &str, bytes: &'static [u8]) {
    let Reserve::Behind(slot) = outbox.reserve(&page(), key) else {
        panic!("{key} is not taken behind");
    };
    let body = stream::iter([Ok(Bytes::from_static(bytes))]).boxed();
    outbox
        .put(slot, &page(), key, false, None, body)
        .await
        .unwrap();
}

/// The keys a start over `fs` finds live.
fn live_after(fs: &MemFs<LaneName>, keys: &[&str]) -> Vec<String> {
    let replayed = outbox(fs);
    keys.iter()
        .filter(|key| matches!(replayed.lookup(key), Some(Found::Live(_))))
        .map(|key| (*key).to_owned())
        .collect()
}

/// A hand-over syncs every lane file, so the `page` records written before it are durable: a power
/// loss that drops every write not synced keeps all of them, where the same loss just before the
/// hand-over keeps none. From the stop of its writes on, the outbox takes no write, and a second
/// hand-over does nothing more. Catches a hand-over that passes the lock with `page` records only
/// in the page cache.
#[tokio::test]
async fn a_hand_over_syncs_every_lane_so_a_power_loss_after_it_keeps_every_page_record() {
    let fs = MemFs::<LaneName>::default();
    let outbox = outbox(&fs);
    let keys = ["wb/a", "wb/b", "wb/c"];
    for key in keys {
        put(&outbox, key, b"page").await;
    }
    let before = fs.crash(Crash::Power(Keep::Nothing));
    assert!(live_after(&before, &keys).is_empty(), "nothing was synced");

    outbox.hand_over().await;
    assert!(!outbox.takes_writes());
    assert!(matches!(outbox.reserve(&page(), "wb/d"), Reserve::NotOwner));
    assert!(matches!(outbox.reserve(&page(), "wb/a"), Reserve::NotOwner));
    let after = fs.crash(Crash::Power(Keep::Nothing));
    assert_eq!(live_after(&after, &keys), keys);
    outbox.hand_over().await;
    assert_eq!(outbox.unpassed(), 3, "nothing was copied");
}

/// A hand-over waits for a write on its way, which began before the stop of the writes: it
/// returns only once the write has committed its record, and that record is synced with the
/// rest. A write that only held a slot and gave it up frees it too. Catches a hand-over that syncs
/// and passes the lock while a body is still being written into a lane.
#[tokio::test]
async fn a_hand_over_waits_for_the_writes_on_their_way() {
    let fs = MemFs::<LaneName>::default();
    let outbox = outbox(&fs);
    let Reserve::Behind(given_up) = outbox.reserve(&page(), "wb/gone") else {
        panic!("wb/gone is not taken behind");
    };
    let Reserve::Behind(slot) = outbox.reserve(&page(), "wb/slow") else {
        panic!("wb/slow is not taken behind");
    };
    let (chunks, body) = mpsc::unbounded::<Result<Bytes, Error>>();
    let writing = tokio::spawn({
        let outbox = Arc::clone(&outbox);
        async move {
            let body = body.boxed();
            outbox
                .put(slot, &page(), "wb/slow", false, None, body)
                .await
        }
    });
    chunks
        .unbounded_send(Ok(Bytes::from_static(b"first ")))
        .unwrap();
    outbox.stop();
    assert!(matches!(
        outbox.reserve(&page(), "wb/late"),
        Reserve::NotOwner
    ));
    let handing = tokio::spawn({
        let outbox = Arc::clone(&outbox);
        async move { outbox.hand_over().await }
    });
    drop(given_up);
    for _ in 0..1000 {
        tokio::task::yield_now().await;
    }
    assert!(!handing.is_finished(), "a body is on its way");
    chunks
        .unbounded_send(Ok(Bytes::from_static(b"last")))
        .unwrap();
    drop(chunks);
    writing.await.unwrap().unwrap();
    handing.await.unwrap();

    let after = fs.crash(Crash::Power(Keep::Nothing));
    assert_eq!(live_after(&after, &["wb/slow"]), ["wb/slow"]);
}

/// A hand-over of an outbox whose cache lost its lock syncs nothing (the process that takes the
/// lock may be replaying the directory): its `page` records are as durable as before, none is
/// settled, and no write is taken. Catches a lost outbox that still writes into the directory at
/// a hand-over.
#[tokio::test]
async fn a_hand_over_after_the_lock_is_lost_syncs_nothing() {
    let fs = MemFs::<LaneName>::default();
    let outbox = outbox(&fs);
    put(&outbox, "wb/a", b"page").await;
    outbox.lose();
    assert!(matches!(outbox.reserve(&page(), "wb/b"), Reserve::NotOwner));
    outbox.hand_over().await;
    let after = fs.crash(Crash::Power(Keep::Nothing));
    assert!(
        live_after(&after, &["wb/a"]).is_empty(),
        "nothing was synced"
    );
    assert_eq!(outbox.unpassed(), 1);
    assert_eq!(outbox.floor(), 0, "no floor is written");
}

/// A hand-over of an outbox that was never written to has no lane file to sync, and ends at once.
#[tokio::test]
async fn a_hand_over_of_an_outbox_never_written_ends_at_once() {
    let fs = MemFs::<LaneName>::default();
    let outbox = outbox(&fs);
    outbox.hand_over().await;
    assert!(!outbox.takes_writes());
    assert_eq!(outbox.unpassed(), 0);
}

/// A sync that fails at the hand-over is said on stderr and the hand-over goes on: the lock is
/// passed, and the record whose sync failed is as durable as the page cache keeps it. Catches a
/// hand-over that hangs, or never passes the lock, on a failed sync.
#[tokio::test]
async fn a_hand_over_whose_sync_fails_still_ends() {
    let fs = MemFs::<LaneName>::default();
    let outbox = outbox(&fs);
    put(&outbox, "wb/a", b"page").await;
    fs.fail(Op::SyncData, None, 0, io::ErrorKind::Other);
    outbox.hand_over().await;
    assert!(!outbox.takes_writes());
    assert_eq!(outbox.unpassed(), 1);
    let after = fs.crash(Crash::Power(Keep::Nothing));
    assert!(
        live_after(&after, &["wb/a"]).is_empty(),
        "the failed sync kept nothing"
    );
}
