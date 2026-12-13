//! One preparation run to its end: the stage it leaves the source at, that it reads no file of the
//! tree and leaves it not marked ready, and a release that comes before the placement or a later
//! preparation of the same source.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use tokio::sync::watch;

use super::names::SourceId;
use super::prepare::{Job, report, run};
use super::sources::Stage;
use super::testing::{AGENT, READ_ONLY, Rig, member, source};
use crate::{BlobSource, ListEntry, ListKind, Mode, Op, TreeDigest, TreeList, tree_list_digest};

/// A preparation of the source `run`/0 with `key` that the provider does not hold (its source was
/// released, or prepared again by another), and the stage it reports.
fn job(run: &str, key: &str, released: bool) -> (Job, watch::Receiver<Stage>) {
    let (stage, seen) = watch::channel(Stage::Preparing);
    let job = Job {
        id: SourceId {
            agent: AGENT.to_owned(),
            run: run.to_owned(),
            index: 0,
            attempt: 0,
        },
        key: key.to_owned(),
        digest: tree_list_digest(key).expect("a list key"),
        stage: Arc::new(stage),
        released: Arc::new(AtomicBool::new(released)),
        began_ms: 0,
        timings: Default::default(),
        rooted: Default::default(),
    };
    (job, seen)
}

/// The preparation of the source `run`/0 with `key`, held by the provider as its own.
fn held(rig: &Rig, run: &str, key: &str) -> (Job, watch::Receiver<Stage>) {
    let id = SourceId {
        agent: AGENT.to_owned(),
        run: run.to_owned(),
        index: 0,
        attempt: 0,
    };
    rig.provider.hold(id, key)
}

/// The GETs the upstream has had of the pack.
fn pack_reads(rig: &Rig) -> u64 {
    rig.bench.rig.calls_on(Op::Get, &rig.bench.pack.key)
}

/// Asserts that a preparation run to its end leaves the source placed, no file in the cache, no
/// read of the pack made, and the tree not marked ready.
#[tokio::test]
async fn a_preparation_leaves_the_tree_placed_with_no_file_read_and_not_marked_ready() {
    let rig = Rig::new("prov-run-ready").await;
    let (job, seen) = held(&rig, "js.1", &rig.key);
    run(Arc::clone(&rig.provider.shared), job).await;
    assert_eq!(*seen.borrow(), Stage::Placed);
    let located = rig
        .bench
        .store
        .locate_fs(&Rig::place_of("js.1", 0))
        .unwrap();
    assert!(!rig.bench.store.placement(&located.placement).unwrap().ready);
    assert!((0..3).all(|blob| !rig.holds(blob)));
    assert_eq!(pack_reads(&rig), 0);
}

/// Asserts that a tree one of whose files has bytes that do not hash to the digest the list gives
/// is placed all the same, with no file read: an open of that file fails as the mount fails a
/// read, and an open of the other file reads it.
#[tokio::test]
async fn a_tree_with_a_file_of_the_wrong_digest_is_placed_and_only_its_open_fails() {
    let rig = Rig::new("prov-run-unready").await;
    let pack = &rig.bench.pack;
    let (_, offset, size) = &pack.blobs[0];
    let wrong = ListEntry {
        path: "bin/tool".to_owned(),
        kind: ListKind::File {
            mode: Mode::new(0o755).unwrap(),
            size: *size,
            source: Some(BlobSource {
                key: pack.key.as_str().into(),
                offset: *offset,
            }),
            // A digest no blob of the pack has: the bytes the fill reads do not hash to it.
            sha256: Some(TreeDigest::of(b"other bytes")),
        },
    };
    let list = TreeList {
        entries: vec![member(pack, "bin/other", 1, 0o644), wrong],
    };
    let key = rig.put_list_v2(&list).await;
    let (job, seen) = held(&rig, "js.1", &key);
    run(Arc::clone(&rig.provider.shared), job).await;
    assert_eq!(*seen.borrow(), Stage::Placed);
    let located = rig
        .bench
        .store
        .locate_fs(&Rig::place_of("js.1", 0))
        .unwrap();
    let store = &rig.bench.store;
    assert!(!store.placement(&located.placement).unwrap().ready);
    assert!(!rig.holds(0) && !rig.holds(1));
    store
        .open_file(&located.placement, "bin/other")
        .await
        .unwrap();
    assert!(rig.holds(1));
    assert!(
        store
            .open_file(&located.placement, "bin/tool")
            .await
            .is_err()
    );
    assert!(!rig.holds(0));
}

/// Asserts that a source released before its tree is placed gives the placement up as soon as it
/// is made: nothing is left at its path, no file is read, and the stage is released.
#[tokio::test]
async fn a_source_released_before_its_tree_is_placed_gives_the_placement_up() {
    let rig = Rig::new("prov-run-released").await;
    let (job, seen) = job("js.1", &rig.key, true);
    run(Arc::clone(&rig.provider.shared), job).await;
    assert_eq!(*seen.borrow(), Stage::Released);
    assert!(rig.bench.store.mount_paths().is_empty());
    assert_eq!(pack_reads(&rig), 0);
}

/// Asserts that a release is the last stage of a source: a stage reported after it does not
/// replace it, and one reported before it does.
#[test]
fn a_released_stage_is_never_replaced() {
    let (stage, seen) = watch::channel(Stage::Preparing);
    report(&stage, Stage::Placed);
    assert_eq!(*seen.borrow(), Stage::Placed);
    stage.send_replace(Stage::Released);
    for later in [
        Stage::Placed,
        Stage::Failed("x".into()),
        Stage::Unmade("z".into()),
        Stage::Refused("y".into()),
    ] {
        report(&stage, later);
        assert_eq!(*seen.borrow(), Stage::Released);
    }
}

/// Asserts that a preparation that places its tree after its source was released and prepared again
/// leaves the placement to the later preparation, whose source it now is: the tree stays at the
/// path and the earlier preparation ends released.
#[tokio::test]
async fn an_earlier_preparation_leaves_a_later_ones_placement() {
    let rig = Rig::new("prov-run-newer").await;
    rig.mounted("js.1", 0).await;
    let (earlier, seen) = job("js.1", &rig.key, false);
    run(Arc::clone(&rig.provider.shared), earlier).await;
    assert_eq!(*seen.borrow(), Stage::Released);
    assert!(
        rig.bench
            .store
            .locate_fs(&Rig::place_of("js.1", 0))
            .is_some()
    );
    assert_eq!(
        rig.provider.mount(source("js.1", 0)).await,
        Ok(Rig::path_of("js.1", 0))
    );
    rig.provider
        .prepare(source("js.1", 0), &rig.key, READ_ONLY)
        .unwrap();
}
