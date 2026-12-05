//! One preparation run to its end: the stage it leaves the source at, the tree served from the read
//! path once it is placed, a release that comes before the placement, and a preparation that places
//! its tree after its source was prepared again.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use tierstore_fetch_api::ids::Class;
use tokio::sync::watch;

use super::names::SourceId;
use super::prepare::{Job, report, run};
use super::sources::Stage;
use super::testing::{AGENT, READ_ONLY, Rig, source};
use crate::{Op, tree_list_digest};

/// A preparation of the source `run`/0 with `key` that the provider does not hold (its source was
/// released, or prepared again by another), and the stage it reports.
fn job(rig: &Rig, run: &str, key: &str, released: bool) -> (Job, watch::Receiver<Stage>) {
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
        served: Arc::clone(&rig.served.trees),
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

/// Asserts that a preparation run to its end leaves the source placed and its tree served from the
/// read path: the tree's session is open, and Prepare asked the planner's ensures for the tree's
/// job at class `prepare`. The provider itself reads no byte of the pack.
#[tokio::test]
async fn a_tree_run_to_its_end_is_placed_and_served_from_the_read_path() {
    let rig = Rig::new("prov-run-served").await;
    let (job, seen) = held(&rig, "js.1", &rig.key);
    run(Arc::clone(&rig.provider.shared), job).await;
    assert_eq!(*seen.borrow(), Stage::Placed);
    let path = Rig::place_of("js.1", 0);
    assert!(rig.bench.store.locate_fs(&path).is_some());
    assert!(rig.served.trees.at(&path).is_some());
    let ensures = rig.served.engine.ensures();
    assert!(!ensures.is_empty());
    assert!(ensures.iter().all(|ensure| ensure.class == Class::Prepare));
    assert_eq!(pack_reads(&rig), 0);
}

/// Asserts that a source released before its tree is placed gives the placement up as soon as it
/// is made: nothing is left at its path, no file is read, and the stage is released.
#[tokio::test]
async fn a_source_released_before_its_tree_is_placed_gives_the_placement_up() {
    let rig = Rig::new("prov-run-released").await;
    let (job, seen) = job(&rig, "js.1", &rig.key, true);
    run(Arc::clone(&rig.provider.shared), job).await;
    assert_eq!(*seen.borrow(), Stage::Released);
    assert!(rig.bench.store.mount_paths().is_empty());
    assert!(rig.served.trees.at(&Rig::place_of("js.1", 0)).is_none());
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
    let (earlier, seen) = job(&rig, "js.1", &rig.key, false);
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
