//! What a preparation asks of the store, and when: the sidecar, and the list of a tree with none,
//! each read with one GET and no HEAD, and kept so that a preparation of the tree again asks for
//! nothing; none of the tree's files read, whatever the tree; and the class of the reads: the
//! tree's `metadata`.

use std::sync::Arc;

use objstore_s3::s3::RequestClass;
use tokio::sync::watch;

use super::names::SourceId;
use super::prepare::{Job, run};
use super::sources::Stage;
use super::testing::{AGENT, NO_PLACEMENTS, Rig, list_of, member, sidecar_key_of};
use crate::Op;
use crate::server::local_cache::testing::settled;
use crate::server::local_cache::trees::TreesConfig;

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

/// The calls of any kind the store has had of the pack the rig's trees read their files from.
fn pack_calls(rig: &Rig) -> u64 {
    let (heads, gets) = asked(rig, &rig.bench.pack.key);
    heads + gets
}

/// Asserts that a tree whose sidecar the cache does not hold is placed with one GET of the sidecar
/// and no HEAD of it before or after, and no read of its list; and that, once the cache has kept
/// the copy it made beside that GET, a preparation of the tree for another source asks the store
/// for nothing of it.
#[tokio::test]
async fn a_sidecar_not_in_the_cache_is_one_get_and_no_head_and_kept_for_the_next() {
    let rig = Rig::new("prov-reads-sidecar").await;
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
/// has none), reads its list with one GET and no HEAD, and is placed from the list.
#[tokio::test]
async fn a_tree_with_no_sidecar_is_one_get_of_each_and_no_head() {
    let rig = Rig::new("prov-reads-list").await;
    let mut list = list_of(&rig.bench.pack);
    list.entries.push(member(&rig.bench.pack, "more", 1, 0o644));
    let key = rig.put_bytes(&list.encode_v2().unwrap()).await;
    let sidecar = sidecar_key_of(&key);
    let (sidecar_before, list_before) = (asked(&rig, &sidecar), asked(&rig, &key));
    assert_eq!(prepared(&rig, "js.1", &key).await, Stage::Placed);
    let (heads, gets) = asked(&rig, &sidecar);
    assert_eq!((heads - sidecar_before.0, gets - sidecar_before.1), (0, 1));
    let (heads, gets) = asked(&rig, &key);
    assert_eq!((heads - list_before.0, gets - list_before.1), (0, 1));
    assert!(
        rig.bench
            .rig
            .cache
            .metrics()
            .contains("tierstore_l2_sidecar_fallback_total 1\n")
    );
}

/// Asserts the class of each request a preparation makes of the store: what the tree is placed
/// from (its sidecar, or the list of a tree with none) is `metadata`, the best class of the
/// store's queue, and the preparation makes no request of the pack at all.
#[tokio::test]
async fn a_preparation_asks_for_its_tree_as_metadata_and_asks_for_no_file() {
    let rig = Rig::new("prov-reads-classes").await;
    let classes = &rig.bench.rig.tamper.classes;
    let (sidecar, pack) = (sidecar_key_of(&rig.key), rig.bench.pack.key.clone());
    let before = (classes.count(&sidecar), classes.count(&pack));
    assert_eq!(prepared(&rig, "js.1", &rig.key).await, Stage::Placed);
    settled(&rig.bench.rig.cache).await;
    assert_eq!(classes.of(&sidecar, before.0), [RequestClass::Metadata]);
    assert_eq!(classes.of(&pack, before.1), []);

    let bare = Rig::new("prov-reads-classes-list").await;
    let mut list = list_of(&bare.bench.pack);
    list.entries
        .push(member(&bare.bench.pack, "more", 1, 0o644));
    let key = bare.put_bytes(&list.encode_v2().unwrap()).await;
    let classes = &bare.bench.rig.tamper.classes;
    let before = classes.count(&key);
    assert_eq!(prepared(&bare, "js.1", &key).await, Stage::Placed);
    assert_eq!(classes.of(&key, before), [RequestClass::Metadata]);
}

/// Asserts that a tree the store does not make (no placement is free) asks the store for none of
/// its files.
#[tokio::test]
async fn a_tree_the_store_does_not_make_reads_none_of_its_files() {
    let config = TreesConfig {
        max_placements: 0,
        ..TreesConfig::default()
    };
    let rig = Rig::with("prov-reads-unmade", config, |_| {}).await;
    let before = pack_calls(&rig);
    let stage = prepared(&rig, "js.1", &rig.key).await;
    assert_eq!(stage, Stage::Unmade(NO_PLACEMENTS.to_owned()));
    assert_eq!(pack_calls(&rig), before);
}
