//! The times of a preparation, on the cache's clock moved by hand while a step waits: each step
//! sampled on `/metricz` as it ends and the whole of a tree placed, the steps of a tree placed in
//! the answer to `Mount`, none for a tree this process did not place; and a tree refused (a
//! sidecar that is refused, or is not there) sampling the steps it took alone.

use std::sync::Arc;

use super::ProviderError;
use super::names::SourceId;
use super::prepare::run;
use super::sources::Stage;
use super::testing::{AGENT, Rig, list_of, member, sidecar_key_of, source};
use super::timings::Timings;
use crate::server::local_cache::PrepareStep as Step;
use crate::server::local_cache::testing::{settled, until};
use crate::{Op, TreeList};

/// The source `run`/0 of the tests' agent.
fn id(run: &str) -> SourceId {
    SourceId {
        agent: AGENT.to_owned(),
        run: run.to_owned(),
        index: 0,
        attempt: 0,
    }
}

/// Runs the preparation of the source `run`/0 with `key`, held by the provider as its own and
/// begun now, to its end; the stage it left.
async fn prepared(rig: &Rig, run_id: &str, key: &str) -> Stage {
    let (job, seen) = rig.provider.hold(id(run_id), key);
    run(Arc::clone(&rig.provider.shared), job).await;
    seen.borrow().clone()
}

/// The times the `Mount` of the source `run`/0 answers with.
async fn mounted(rig: &Rig, run: &str) -> Option<Timings> {
    let (_, timings) = rig
        .provider
        .mount_timed(source(run, 0))
        .await
        .expect("mounted");
    timings
}

/// The tree of the pack's files and one more, which the rig stores no sidecar of: the rig's own
/// tree has one.
fn bare(rig: &Rig) -> TreeList {
    let mut list = list_of(&rig.bench.pack);
    list.entries.push(member(&rig.bench.pack, "more", 1, 0o644));
    list
}

/// Asserts `/metricz` samples `count` spans of `step` summing to `sum` seconds.
fn sampled(rig: &Rig, step: Step, sum: &str, count: u64) {
    let metricz = rig.bench.rig.cache.metrics();
    let name = step.name();
    for line in [
        format!("tierstore_prepare_step_seconds_sum{{step=\"{name}\"}} {sum}\n"),
        format!("tierstore_prepare_step_seconds_count{{step=\"{name}\"}} {count}\n"),
    ] {
        assert!(metricz.contains(&line), "{line} in {metricz}");
    }
}

/// Asserts `/metricz` samples `count` trees placed, summing to `sum` seconds.
fn placed(rig: &Rig, sum: &str, count: u64) {
    let metricz = rig.bench.rig.cache.metrics();
    for line in [
        format!("tierstore_prepare_seconds_sum {sum}\n"),
        format!("tierstore_prepare_seconds_count {count}\n"),
    ] {
        assert!(metricz.contains(&line), "{line} in {metricz}");
    }
}

/// Asserts that a tree with a sidecar is timed step by step: 7 ms waited for a turn while the test
/// held every turn, 11 ms read the sidecar while the test held its read, and the parse and the
/// place 0 on a clock the test did not move; that `/metricz` samples each step taken in its
/// bucket and the whole as 18 ms, and the list, not read, not at all; and that the `Mount` of the
/// source answers the same times, the steps in the order taken.
#[tokio::test]
async fn each_step_of_a_tree_with_a_sidecar_is_timed_and_answered() {
    let rig = Rig::new("prov-timed-sidecar").await;
    let shared = &rig.provider.shared;
    let clock = &rig.bench.rig.clock;
    let every = shared.turns.available_permits();
    let turns = shared
        .turns
        .acquire_many(every as u32)
        .await
        .expect("turns");
    let gate = rig.bench.rig.tamper.hold_key(&sidecar_key_of(&rig.key));
    let (job, seen) = rig.provider.hold(id("js.1"), &rig.key);
    let preparing = tokio::spawn(run(Arc::clone(shared), job));
    clock.advance(7);
    drop(turns);
    until("the preparation takes a turn", || {
        shared.counts.counts().1 == 1
    })
    .await;
    clock.advance(11);
    gate.add_permits(1);
    preparing.await.expect("the preparation ends");
    assert_eq!(*seen.borrow(), Stage::Placed);

    let steps = vec![
        (Step::Turn, 7),
        (Step::Sidecar, 11),
        (Step::Parse, 0),
        (Step::Place, 0),
    ];
    let expected = Timings {
        total_ms: 18,
        steps,
    };
    assert_eq!(mounted(&rig, "js.1").await, Some(expected));
    sampled(&rig, Step::Turn, "0.007", 1);
    sampled(&rig, Step::Sidecar, "0.011", 1);
    sampled(&rig, Step::Parse, "0", 1);
    sampled(&rig, Step::Place, "0", 1);
    placed(&rig, "0.018", 1);
    let metricz = rig.bench.rig.cache.metrics();
    for line in [
        "tierstore_prepare_step_seconds_bucket{step=\"turn\",le=\"0.005\"} 0\n",
        "tierstore_prepare_step_seconds_bucket{step=\"turn\",le=\"0.01\"} 1\n",
        "tierstore_prepare_step_seconds_bucket{step=\"sidecar\",le=\"0.01\"} 0\n",
        "tierstore_prepare_step_seconds_bucket{step=\"sidecar\",le=\"0.025\"} 1\n",
        "tierstore_prepare_seconds_bucket{le=\"0.01\"} 0\n",
        "tierstore_prepare_seconds_bucket{le=\"0.025\"} 1\n",
    ] {
        assert!(metricz.contains(line), "{line} in {metricz}");
    }
}

/// Asserts that a tree with a sidecar is read from the cache when prepared again, once the cache
/// has kept the copy the first read made: the store is asked for its sidecar once for two
/// sources.
#[tokio::test]
async fn a_sidecar_is_read_from_the_cache_when_its_tree_is_prepared_again() {
    let rig = Rig::new("prov-timed-kept").await;
    assert_eq!(prepared(&rig, "js.1", &rig.key).await, Stage::Placed);
    settled(&rig.bench.rig.cache).await;
    assert_eq!(prepared(&rig, "js.2", &rig.key).await, Stage::Placed);
    let sidecar = sidecar_key_of(&rig.key);
    assert_eq!(rig.bench.rig.calls_on(Op::Get, &sidecar), 1);
    assert_eq!(rig.bench.rig.calls_on(Op::Get, &rig.key), 0);
    sampled(&rig, Step::Sidecar, "0", 2);
    assert!(
        rig.bench
            .rig
            .cache
            .metrics()
            .contains("tierstore_list_refused_total{reason=\"missing_sidecar\"} 0\n")
    );
}

/// Asserts that a refused sidecar samples the steps it took (the turn and the read of the
/// sidecar), and no parse, no place and no whole; that the refusal is not remembered as a missing
/// sidecar; and that the `Mount` is refused with no times.
#[tokio::test]
async fn a_refused_sidecar_samples_the_steps_it_took_and_answers_no_times() {
    let rig = Rig::new("prov-timed-refused").await;
    let key = rig.put_bytes(&bare(&rig).encode_v2().unwrap()).await;
    rig.put_sidecar(&key, b"not a sidecar").await;
    assert!(matches!(
        prepared(&rig, "js.1", &key).await,
        Stage::Refused(_)
    ));
    assert!(rig.provider.mount_timed(source("js.1", 0)).await.is_err());
    sampled(&rig, Step::Turn, "0", 1);
    sampled(&rig, Step::Sidecar, "0", 1);
    sampled(&rig, Step::Parse, "0", 0);
    sampled(&rig, Step::Place, "0", 0);
    placed(&rig, "0", 0);
}

/// Asserts that the `Mount` of a source whose tree this process did not place (a placement an
/// earlier process made, found by its path) answers its directory with no times.
#[tokio::test]
async fn a_tree_this_process_did_not_place_is_answered_with_no_times() {
    let rig = Rig::new("prov-timed-earlier").await;
    assert_eq!(prepared(&rig, "js.1", &rig.key).await, Stage::Placed);
    let after = super::Provider::with(
        rig.bench.store.clone(),
        rig.bench.rig.cache.clone(),
        super::testing::settings(),
    );
    let (path, timings) = after.mount_timed(source("js.1", 0)).await.expect("mounted");
    assert_eq!(path, Rig::path_of("js.1", 0));
    assert_eq!(timings, None);
}

/// Asserts that a tree with no sidecar is refused after the steps it took (the turn, and the read
/// of the sidecar that found none), samples no parse, no place and no whole, and that its `Mount`
/// is refused with the reason and no times.
#[tokio::test]
async fn a_tree_with_no_manifest_samples_the_steps_it_took_and_answers_no_times() {
    let rig = Rig::new("prov-timed-unlisted").await;
    let key = rig.put_bytes(&bare(&rig).encode_v2().unwrap()).await;
    let refused = "tree list not supported: missing_sidecar";
    assert_eq!(
        prepared(&rig, "js.1", &key).await,
        Stage::Refused(refused.to_owned())
    );
    assert_eq!(
        rig.provider.mount_timed(source("js.1", 0)).await,
        Err(ProviderError::Refused(refused.to_owned()))
    );
    sampled(&rig, Step::Turn, "0", 1);
    sampled(&rig, Step::Sidecar, "0", 1);
    sampled(&rig, Step::Parse, "0", 0);
    sampled(&rig, Step::Place, "0", 0);
    placed(&rig, "0", 0);
}
