//! A cache node started from a file with `[local_cache.outbox]` over an outbox directory that
//! holds a record not yet copied: the start replays it and the copier it runs puts it upstream;
//! and a cache that does not hold its lock opens no outbox.

use std::sync::Arc;

use bytes::Bytes;
use futures::{StreamExt as _, stream};

use super::files::{DirLaneFiles, LaneFiles};
use super::floor;
use super::format::Level;
use super::node::{Behind, OpenPrefix, Outbox, OutboxSettings, Reserve};
use crate::server::cache_cli_tests::{Node, serving};
use crate::server::handoff::testing::within;
use crate::server::local_cache::Disk;
use crate::server::local_cache::testing::{FakeDisk, Rig, pattern};
use crate::{Backend, FaultyBackend, MemoryBackend, Op, SystemClock, TokioSleeper};

/// Writes `body` as a `disk` record of `key` into the outbox at `settings.path`, and drops the
/// outbox with its copier never run: the record is in its lane and nowhere else.
async fn pending(settings: &OutboxSettings, key: &str, body: Vec<u8>) {
    let files: Arc<dyn LaneFiles> = Arc::new(DirLaneFiles::new(settings.path.clone()));
    let open = OpenPrefix {
        prefix: "wb/".to_owned(),
        order: None,
        claim_segments: None,
    };
    let nowhere: Arc<dyn Backend> = Arc::new(MemoryBackend::new());
    let settings = OutboxSettings {
        open: vec![open.clone()],
        ..settings.clone()
    };
    let outbox = Outbox::open(
        files,
        &settings,
        nowhere,
        Arc::new(SystemClock),
        Arc::new(TokioSleeper),
        tierstore_limits::Manager::unlimited(),
    )
    .unwrap();
    let behind = Behind {
        level: Level::Disk,
        open,
    };
    let Reserve::Behind(slot) = outbox.reserve(&behind, key) else {
        panic!("{key} is not taken behind");
    };
    let len = u64::try_from(body.len()).unwrap();
    let body = stream::iter([Ok(Bytes::from(body))]).boxed();
    outbox
        .put(slot, &behind, key, true, Some(len), body)
        .await
        .unwrap();
}

/// A node whose file names an outbox directory with a record in it opens the outbox at its
/// start, replays the record and copies it to the upstream once, and writes a floor past the
/// record, so a later start copies nothing again.
#[tokio::test]
async fn a_node_started_with_an_outbox_replays_its_record_and_copies_it_upstream() {
    let node = Node::new("tsoutbox-start");
    let path = node.cache_dir().with_file_name("outbox");
    let body = pattern(5000);
    pending(
        &OutboxSettings::at(path.clone(), 1 << 30),
        "wb/pending",
        body.clone(),
    )
    .await;
    let local = format!(
        "write_through = true\n\n[local_cache.outbox]\npath = {:?}\nbudget = \"1MiB\"\n",
        path.display().to_string()
    );
    let settings = node.settings("", &local);
    let memory = Arc::new(MemoryBackend::new());
    let upstream = Arc::new(FaultyBackend::new(memory.clone()));
    let disk: Arc<dyn Disk> = Arc::new(FakeDisk::new());
    let floor_file = path.join("floor");
    let passed = async move {
        let past = |bytes: Vec<u8>| floor::decode(&bytes).ok() == Some(2);
        while !std::fs::read(&floor_file).is_ok_and(past) {
            tokio::task::yield_now().await;
        }
    };
    let work = |_| within("the replayed record is copied and passed", passed);
    serving(&settings, upstream.clone(), disk, work)
        .await
        .unwrap();
    assert_eq!(memory.get("wb/pending", None).await.unwrap(), body);
    assert_eq!(upstream.calls_on(Op::Put, "wb/pending"), 1);
}

/// Of two caches over one directory with an outbox, the one that holds the lock opens it and the
/// one that waits read-only does not, and writes through: no outbox is attached to it.
#[tokio::test]
async fn a_cache_without_its_lock_opens_no_outbox() {
    let rig = Rig::with("tsoutbox-readonly", |config| {
        config.write_through = true;
        let path = config.path.with_file_name("outbox");
        config.outbox = Some(OutboxSettings::at(path, 1 << 30));
    });
    let holder = rig.locked();
    let reader = rig.locked();
    holder
        .open_outbox(tierstore_limits::Manager::unlimited())
        .await
        .unwrap();
    reader
        .open_outbox(tierstore_limits::Manager::unlimited())
        .await
        .unwrap();
    assert!(holder.outbox().is_some());
    assert!(reader.outbox().is_none());
}

/// The start refuses an outbox whose budget is more than its file system holds beside the cache
/// on the same file system, naming the numbers, and attaches none; a budget that fits exactly
/// opens.
#[tokio::test]
async fn an_outbox_budget_past_its_file_system_beside_the_cache_is_refused_at_start() {
    let with_outbox = |name: &str| {
        Rig::with(name, |config| {
            config.write_through = true;
            let path = config.path.with_file_name("outbox");
            config.outbox = Some(OutboxSettings::at(path, 1000));
        })
    };
    let rig = with_outbox("tsoutbox-budget-over");
    let cache_budget = rig.cache.config().budget;
    let total = cache_budget + 999;
    rig.disk.set_space(total, total);
    let cache = rig.locked();
    let refused = cache
        .open_outbox(tierstore_limits::Manager::unlimited())
        .await
        .unwrap_err();
    assert_eq!(
        refused.to_string(),
        format!(
            "outbox: a budget of 1000 bytes is more than its file system holds for it: {total} \
             bytes, less the cache's budget of {cache_budget} bytes when the cache is on the \
             same file system, leaves 999"
        )
    );
    assert!(cache.outbox().is_none());
    let rig = with_outbox("tsoutbox-budget-fits");
    let total = rig.cache.config().budget + 1000;
    rig.disk.set_space(total, total);
    let cache = rig.locked();
    cache
        .open_outbox(tierstore_limits::Manager::unlimited())
        .await
        .unwrap();
    assert!(cache.outbox().is_some());
}
