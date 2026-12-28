//! The times of a preparation, on the cache's clock moved by hand while a step waits: each step
//! sampled on `/metricz` as it ends and the whole of a tree placed, the steps of a tree placed in
//! the answer to `Mount`, none for a tree this process did not place; and a tree whose sidecar the
//! store did not have, remembered once placed from its list, so a preparation of it again reads its
//! list and asks for no sidecar, within the bound of trees remembered, and a tree refused not
//! remembered.

use std::sync::Arc;

use tierstore_limits::{Charge, Manager, Resource};

use super::names::SourceId;
use super::prepare::run;
use super::sources::Stage;
use super::testing::{AGENT, Rig, list_of, member, sidecar_key_of, source};
use super::timings::Timings;
use crate::server::local_cache::PrepareStep as Step;
use crate::server::local_cache::testing::{settled, until};
use crate::server::local_cache::trees::TreesConfig;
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

/// The tree of the pack's files and one more, `n` times, which the rig stores no sidecar of: the
/// rig's own tree has one.
fn bare(rig: &Rig, n: usize) -> TreeList {
    let mut list = list_of(&rig.bench.pack);
    for i in 0..n {
        list.entries
            .push(member(&rig.bench.pack, &format!("more{i}"), 1, 0o644));
    }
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

/// Asserts that a tree with a sidecar is timed step by step: 7 ms waited for the admission of its
/// list while the test held the budget of the tree lists, 11 ms read the sidecar while the test
/// held the rest of its body, and the parse and the
/// place 0 on a clock the test did not move; that `/metricz` samples each step taken in its
/// bucket and the whole as 18 ms, and the list, not read, not at all; and that the `Mount` of the
/// source answers the same times, the steps in the order taken.
#[tokio::test]
async fn each_step_of_a_tree_with_a_sidecar_is_timed_and_answered() {
    let limits = Manager::builder()
        .budget(Resource::TreeLists, 1 << 30, "test")
        .build();
    let full = limits.fixed(Charge::of(Resource::TreeLists, 1 << 30));
    let rig = Rig::limited("prov-timed-sidecar", limits).await;
    let shared = &rig.provider.shared;
    let clock = &rig.bench.rig.clock;
    let gate = rig
        .bench
        .rig
        .tamper
        .mid_body
        .hold(&sidecar_key_of(&rig.key));
    let (job, seen) = rig.provider.hold(id("js.1"), &rig.key);
    let preparing = tokio::spawn(run(Arc::clone(shared), job));
    let waits = || rig.bench.store.limits().row(Resource::TreeLists).waits;
    until("the preparation waits for admission", || waits() == 1).await;
    clock.advance(7);
    drop(full);
    until("the preparation is admitted", || {
        shared.counts.preparing() == 1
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
    sampled(&rig, Step::List, "0", 0);
    sampled(&rig, Step::Parse, "0", 1);
    sampled(&rig, Step::Place, "0", 1);
    sampled(&rig, Step::Size, "0", 2);
    sampled(&rig, Step::Roots, "0", 1);
    sampled(&rig, Step::Open, "0", 1);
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

/// Asserts that the wait for the store's answer to the read of the sidecar, 5 ms while the test
/// held it, is sampled as the span `size` and is the whole of `turn` (the list admitted at once),
/// and that the spans `roots` and `open` are sampled once each, 0 on a clock the test did not move
/// meanwhile; and that the answer to `Mount` has the steps alone, none of the spans.
#[tokio::test]
async fn the_wait_for_the_stores_answer_is_sampled_as_size_and_not_answered() {
    let rig = Rig::new("prov-timed-size").await;
    let sidecar = sidecar_key_of(&rig.key);
    let gate = rig.bench.rig.tamper.hold_key(&sidecar);
    let (job, seen) = rig.provider.hold(id("js.1"), &rig.key);
    let preparing = tokio::spawn(run(Arc::clone(&rig.provider.shared), job));
    until("the sidecar is asked for", || {
        rig.bench.rig.calls_on(Op::Get, &sidecar) == 1
    })
    .await;
    rig.bench.rig.clock.advance(5);
    gate.add_permits(1);
    preparing.await.expect("the preparation ends");
    assert_eq!(*seen.borrow(), Stage::Placed);
    let expected = Timings {
        total_ms: 5,
        steps: vec![
            (Step::Turn, 5),
            (Step::Sidecar, 0),
            (Step::Parse, 0),
            (Step::Place, 0),
        ],
    };
    assert_eq!(mounted(&rig, "js.1").await, Some(expected));
    sampled(&rig, Step::Size, "0.005", 1);
    sampled(&rig, Step::Turn, "0.005", 1);
    sampled(&rig, Step::Roots, "0", 1);
    sampled(&rig, Step::Open, "0", 1);
    placed(&rig, "0.005", 1);
}

/// Asserts that a tree with no sidecar is timed with the read of its list, 13 ms while the test
/// held the rest of its body, after a read of the sidecar that found none and the admission of the
/// list; that the tree is remembered, so a
/// preparation of it for another source reads its list from the cache and asks the store for no
/// sidecar (no HEAD and no GET of it more than the first preparation's), and times no read of a
/// sidecar; and that both are still counted as missing their sidecar and placed from their list.
#[tokio::test]
async fn a_tree_with_no_sidecar_is_timed_and_its_sidecar_not_asked_for_again() {
    let rig = Rig::new("prov-timed-missing").await;
    let key = rig.put_bytes(&bare(&rig, 1).encode_v2().unwrap()).await;
    let sidecar = sidecar_key_of(&key);
    let clock = &rig.bench.rig.clock;
    let gate = rig.bench.rig.tamper.mid_body.hold(&key);
    let (job, seen) = rig.provider.hold(id("js.1"), &key);
    let preparing = tokio::spawn(run(Arc::clone(&rig.provider.shared), job));
    until("the sidecar is found missing", || {
        rig.bench
            .rig
            .cache
            .metrics()
            .contains("tierstore_l2_sidecar_missing_total 1\n")
    })
    .await;
    until("the list is admitted and read", || {
        rig.bench.rig.tamper.mid_body.at_gate() == 1
    })
    .await;
    clock.advance(13);
    gate.add_permits(64);
    preparing.await.expect("the preparation ends");
    assert_eq!(*seen.borrow(), Stage::Placed);
    let first = Timings {
        total_ms: 13,
        steps: vec![
            (Step::Sidecar, 0),
            (Step::Turn, 0),
            (Step::List, 13),
            (Step::Parse, 0),
            (Step::Place, 0),
        ],
    };
    assert_eq!(mounted(&rig, "js.1").await, Some(first));
    let asked = |op| rig.bench.rig.calls_on(op, &sidecar);
    let before = (asked(Op::Head), asked(Op::Get));
    assert!(
        before.0 + before.1 > 0,
        "the store was asked for the sidecar"
    );

    // The list's copy is kept once the first read has passed: the second finds it kept.
    settled(&rig.bench.rig.cache).await;
    assert_eq!(prepared(&rig, "js.2", &key).await, Stage::Placed);
    assert_eq!((asked(Op::Head), asked(Op::Get)), before);
    assert_eq!(rig.bench.rig.calls_on(Op::Get, &key), 1);
    let again = Timings {
        total_ms: 0,
        steps: vec![
            (Step::Turn, 0),
            (Step::List, 0),
            (Step::Parse, 0),
            (Step::Place, 0),
        ],
    };
    assert_eq!(mounted(&rig, "js.2").await, Some(again));
    sampled(&rig, Step::Sidecar, "0", 1);
    sampled(&rig, Step::List, "0.013", 2);
    placed(&rig, "0.013", 2);
    let metricz = rig.bench.rig.cache.metrics();
    for line in [
        "tierstore_l2_sidecar_missing_total 2\n",
        "tierstore_l2_sidecar_fallback_total 2\n",
    ] {
        assert!(metricz.contains(line), "{line} in {metricz}");
    }
}

/// Asserts that a tree with a sidecar is read from the cache when prepared again, once the cache
/// has kept the copy the first read made: the store is asked for its sidecar once for two
/// sources, and the tree is not remembered as missing one.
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
    sampled(&rig, Step::List, "0", 0);
    assert!(
        rig.bench
            .rig
            .cache
            .metrics()
            .contains("tierstore_l2_sidecar_missing_total 0\n")
    );
}

/// Asserts that past the bound of trees remembered with no sidecar (one, here) the tree
/// remembered longest ago is forgotten: its sidecar is asked for again, the newer tree's is not.
#[tokio::test]
async fn past_the_bound_the_tree_remembered_longest_ago_is_asked_for_again() {
    let rig = Rig::with("prov-timed-bound", TreesConfig::default(), |settings| {
        settings.most_missing = 1;
    })
    .await;
    let first = rig.put_bytes(&bare(&rig, 1).encode_v2().unwrap()).await;
    let second = rig.put_bytes(&bare(&rig, 2).encode_v2().unwrap()).await;
    // The calls of any kind the store had of the sidecar of `key`.
    let asked = |key: &str| {
        let sidecar = sidecar_key_of(key);
        let calls = |op| rig.bench.rig.calls_on(op, &sidecar);
        calls(Op::Head) + calls(Op::Get)
    };
    assert_eq!(prepared(&rig, "js.1", &first).await, Stage::Placed);
    assert_eq!(prepared(&rig, "js.2", &second).await, Stage::Placed);
    let (one, two) = (asked(&first), asked(&second));
    assert!(one > 0 && two > 0, "each sidecar was asked for");
    assert_eq!(prepared(&rig, "js.3", &second).await, Stage::Placed);
    assert_eq!(asked(&second), two);
    assert_eq!(prepared(&rig, "js.4", &first).await, Stage::Placed);
    assert!(
        asked(&first) > one,
        "the forgotten tree's sidecar is asked for again"
    );
}

/// Asserts that a refused sidecar samples the steps it took (its admission and the read of the
/// sidecar), and no parse, no place and no whole; that the refusal is not remembered as a missing
/// sidecar; and that the `Mount` is refused with no times.
#[tokio::test]
async fn a_refused_sidecar_samples_the_steps_it_took_and_answers_no_times() {
    let rig = Rig::new("prov-timed-refused").await;
    let key = rig.put_bytes(&bare(&rig, 1).encode_v2().unwrap()).await;
    rig.put_sidecar(&key, b"not a sidecar").await;
    assert!(matches!(
        prepared(&rig, "js.1", &key).await,
        Stage::Refused(_)
    ));
    assert!(rig.provider.mount_timed(source("js.1", 0)).await.is_err());
    sampled(&rig, Step::Turn, "0", 1);
    sampled(&rig, Step::Sidecar, "0", 1);
    sampled(&rig, Step::List, "0", 0);
    sampled(&rig, Step::Parse, "0", 0);
    sampled(&rig, Step::Place, "0", 0);
    placed(&rig, "0", 0);
    let digest = crate::tree_list_digest(&key).expect("a key");
    assert!(!rig.provider.shared.missing.knows(&digest));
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

/// Asserts that a tree with no sidecar whose list is not there either is refused and not
/// remembered: its next preparation asks the store for the sidecar again.
#[tokio::test]
async fn a_tree_refused_after_its_sidecar_was_missing_is_not_remembered() {
    let rig = Rig::new("prov-timed-unlisted").await;
    let key = crate::tree_list_key(b"never written");
    let sidecar = sidecar_key_of(&key);
    let asked =
        || rig.bench.rig.calls_on(Op::Head, &sidecar) + rig.bench.rig.calls_on(Op::Get, &sidecar);
    assert!(matches!(
        prepared(&rig, "js.1", &key).await,
        Stage::Refused(_)
    ));
    let first = asked();
    assert!(first > 0, "the sidecar was asked for");
    let digest = crate::tree_list_digest(&key).expect("a key");
    assert!(!rig.provider.shared.missing.knows(&digest));
    assert!(matches!(
        prepared(&rig, "js.2", &key).await,
        Stage::Refused(_)
    ));
    assert!(asked() > first, "the sidecar is asked for again");
    sampled(&rig, Step::Sidecar, "0", 2);
    sampled(&rig, Step::List, "0", 2);
}
