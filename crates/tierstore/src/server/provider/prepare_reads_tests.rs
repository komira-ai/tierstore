//! What a preparation asks of the store, and when: the sidecar, read with one GET and no HEAD, and
//! kept so that a preparation of the tree again asks for nothing; a tree with no sidecar, which is
//! refused after that one GET, with no read of its list; and a tree the store does not make, which
//! is not served.

use std::sync::Arc;

use tokio::sync::watch;

use super::names::SourceId;
use super::prepare::{Job, run};
use super::sources::Stage;
use super::testing::{AGENT, Rig, list_of, member, sidecar_key_of};
use crate::Op;
use crate::server::local_cache::testing::settled;
use crate::server::local_cache::trees::{PreparePrefetch, TreesConfig};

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

/// Runs the preparation of the source `run`/0 with `key` to its end; the stage it left.
async fn prepared(rig: &Rig, run_id: &str, key: &str) -> Stage {
    let (job, seen) = held(rig, run_id, key);
    run(Arc::clone(&rig.provider.shared), job).await;
    seen.borrow().clone()
}

/// The HEADs and the GETs the store has had of `key`.
fn asked(rig: &Rig, key: &str) -> (u64, u64) {
    let calls = |op| rig.bench.rig.calls_on(op, key);
    (calls(Op::Head), calls(Op::Get))
}

/// A rig whose preparations open no session, so that the only reads of the store are those of the
/// tree itself.
async fn lazy(name: &str) -> Rig {
    let config = TreesConfig {
        prepare_prefetch: PreparePrefetch::None,
        ..TreesConfig::default()
    };
    Rig::with(name, config, |_| {}).await
}

/// Asserts that a tree whose sidecar the cache does not hold is placed with one GET of the sidecar
/// and no HEAD of it before or after, and no read of its list; and that, once the cache has kept
/// the copy it made beside that GET, a preparation of the tree for another source asks the store
/// for nothing of it.
#[tokio::test]
async fn a_sidecar_not_in_the_cache_is_one_get_and_no_head_and_kept_for_the_next() {
    let rig = lazy("prov-reads-sidecar").await;
    let sidecar = sidecar_key_of(&rig.key);
    let (sidecar_before, list_before) = (asked(&rig, &sidecar), asked(&rig, &rig.key));
    assert_eq!(prepared(&rig, "js.1", &rig.key).await, Stage::Placed);
    let (heads, gets) = asked(&rig, &sidecar);
    assert_eq!((heads - sidecar_before.0, gets - sidecar_before.1), (0, 1));
    assert_eq!(asked(&rig, &rig.key), list_before);

    settled(&rig.bench.rig.cache).await;
    let after_first = (asked(&rig, &sidecar), asked(&rig, &rig.key));
    assert_eq!(prepared(&rig, "js.2", &rig.key).await, Stage::Placed);
    assert_eq!((asked(&rig, &sidecar), asked(&rig, &rig.key)), after_first);
}

/// Asserts that a tree with no sidecar asks for it with one GET and no HEAD (the store answers it
/// has none), is refused `ListVersionUnsupported` with the reason `missing_sidecar` (counted under
/// it), is placed nowhere and served from nowhere, and that its list `cas/l/<id>`, which the store
/// holds, is never asked for.
#[tokio::test]
async fn a_tree_with_no_manifest_is_one_get_of_it_and_refused_with_no_read_of_an_older_format() {
    let rig = lazy("prov-reads-list").await;
    let mut list = list_of(&rig.bench.pack);
    list.entries.push(member(&rig.bench.pack, "more", 1, 0o644));
    let key = rig.put_bytes(&list.encode_v2().unwrap()).await;
    let sidecar = sidecar_key_of(&key);
    let (sidecar_before, list_before) = (asked(&rig, &sidecar), asked(&rig, &key));
    assert_eq!(
        prepared(&rig, "js.1", &key).await,
        Stage::Refused("tree list not supported: missing_sidecar".to_owned())
    );
    let (heads, gets) = asked(&rig, &sidecar);
    assert_eq!((heads - sidecar_before.0, gets - sidecar_before.1), (0, 1));
    assert_eq!(asked(&rig, &key), list_before);
    assert!(rig.bench.store.mount_paths().is_empty());
    assert!(!rig.served.trees.holds(&Rig::place_of("js.1", 0)));
    let metricz = rig.bench.rig.cache.metrics();
    for line in [
        "tierstore_list_refused_total{reason=\"v1_list\"} 0\n",
        "tierstore_list_refused_total{reason=\"missing_sidecar\"} 1\n",
        "tierstore_list_refused_total{reason=\"unknown_cell_digest\"} 0\n",
        "tierstore_list_refused_total{reason=\"unknown_version\"} 0\n",
    ] {
        assert!(metricz.contains(line), "{line} in {metricz}");
    }
}

/// Asserts that a tree with no sidecar is asked for its sidecar again by every preparation (the
/// provider remembers nothing of the refusal), each preparation refused alike and counted once
/// under `missing_sidecar`.
#[tokio::test]
async fn a_tree_with_no_manifest_is_asked_for_its_manifest_by_every_preparation() {
    let rig = lazy("prov-reads-again").await;
    // A list of its own (the rig's has its sidecar in the store), stored with none.
    let mut list = list_of(&rig.bench.pack);
    list.entries.truncate(1);
    let key = rig.put_bytes(&list.encode_v2().unwrap()).await;
    let refused = Stage::Refused("tree list not supported: missing_sidecar".to_owned());
    let sidecar = sidecar_key_of(&key);
    assert_eq!(prepared(&rig, "js.1", &key).await, refused);
    let first = asked(&rig, &sidecar);
    assert!(first.0 + first.1 > 0, "the store was asked for the sidecar");
    assert_eq!(prepared(&rig, "js.2", &key).await, refused);
    let second = asked(&rig, &sidecar);
    assert!(second.0 + second.1 > first.0 + first.1, "asked again");
    let metricz = rig.bench.rig.cache.metrics();
    let counted = "tierstore_list_refused_total{reason=\"missing_sidecar\"} 2\n";
    assert!(metricz.contains(counted), "{metricz}");
}

/// Asserts that a tree the store does not make (no placement is free) is not served: the stage is
/// unmade with the store's reason, and the read path knows nothing of the source.
#[tokio::test]
async fn a_tree_the_store_does_not_make_is_not_served() {
    let config = TreesConfig {
        max_placements: 0,
        ..TreesConfig::default()
    };
    let rig = Rig::with("prov-reads-unmade", config, |_| {}).await;
    let stage = prepared(&rig, "js.1", &rig.key).await;
    assert_eq!(
        stage,
        Stage::Unmade("the tree was not made: too many placements: 0 are alive".to_owned())
    );
    assert!(!rig.served.trees.holds(&Rig::place_of("js.1", 0)));
    assert!(rig.served.engine.ensures().is_empty());
}
