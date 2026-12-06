//! `trees.prepare_prefetch`: with the default, `background`, a preparation opens the tree's session
//! in the read path and asks the planner's ensures before the `Mount` is answered; with `none`, it
//! places the tree and asks for nothing, the first `Mount` opens the session, and a release or a
//! sweep removes the placement as before. The line the log has at the start of a provider names the
//! mode.

use std::sync::Arc;

use tierstore_fetch_api::ids::Class;

use super::names::SourceId;
use super::prepare::run;
use super::sources::{Stage, mode_line};
use super::testing::{AGENT, MOUNT, Rig, source};
use super::{DEFAULT_FETCH_TIMEOUT, Provider, ProviderFlags};
use crate::Op;
use crate::server::local_cache::trees::{PreparePrefetch, TreesConfig};

/// A rig whose tree store's `prepare_prefetch` is `none`.
async fn lazy(name: &str) -> Rig {
    let config = TreesConfig {
        prepare_prefetch: PreparePrefetch::None,
        ..TreesConfig::default()
    };
    Rig::with(name, config, |_| {}).await
}

/// The GETs the upstream has had of the pack.
fn pack_reads(rig: &Rig) -> u64 {
    rig.bench.rig.calls_on(Op::Get, &rig.bench.pack.key)
}

/// Runs the preparation of the source `run`/0 with `key` to its end; the stage it leaves.
async fn prepared(rig: &Rig, run_name: &str, key: &str) -> Stage {
    let id = SourceId {
        agent: AGENT.to_owned(),
        run: run_name.to_owned(),
        index: 0,
        attempt: 0,
    };
    let (job, seen) = rig.provider.hold(id, key);
    run(Arc::clone(&rig.provider.shared), job).await;
    seen.borrow().clone()
}

/// Asserts that the default mode is `background`, and that with it a preparation run to its end
/// has opened the tree's session and asked the planner's ensures at class `prepare`, all for one
/// job, with no read of the pack by the provider.
#[tokio::test]
async fn by_default_a_preparation_opens_the_session_and_asks_for_the_packs() {
    assert_eq!(
        TreesConfig::default().prepare_prefetch,
        PreparePrefetch::Background
    );
    let rig = Rig::new("prov-lazy-default").await;
    let path = Rig::place_of("js.1", 0);
    assert!(rig.served.trees.at(&path).is_none());
    assert_eq!(prepared(&rig, "js.1", &rig.key).await, Stage::Placed);
    assert!(rig.served.trees.at(&path).is_some());
    let ensures = rig.served.engine.ensures();
    assert!(!ensures.is_empty());
    assert!(ensures.iter().all(|ensure| ensure.class == Class::Prepare));
    assert_eq!(pack_reads(&rig), 0);
}

/// Asserts that with `none` a preparation places the tree, tells the read path of it and opens no
/// session and asks for nothing, and that the first `Mount` of the tree opens the session and
/// still asks for nothing.
#[tokio::test]
async fn with_none_a_tree_is_placed_with_no_session_and_the_first_mount_opens_it() {
    let rig = lazy("prov-lazy-v2").await;
    let path = Rig::place_of("js.1", 0);
    assert_eq!(prepared(&rig, "js.1", &rig.key).await, Stage::Placed);
    assert!(rig.served.trees.holds(&path));
    assert!(rig.served.trees.at(&path).is_none());
    assert!(rig.served.engine.ensures().is_empty());
    assert_eq!(
        rig.provider.mount(source("js.1", 0)).await,
        Ok(Rig::path_of("js.1", 0))
    );
    assert!(rig.served.trees.at(&path).is_some());
    assert!(rig.served.engine.ensures().is_empty());
    assert_eq!(pack_reads(&rig), 0);
}

/// Asserts that with `none` the calls of the contract behave as with the default: a `Mount`
/// answers the source's directory once the tree is placed, a `Release` removes the placement, a
/// `Sweep` removes the placement of a run not kept, and no pack is read or asked for throughout.
#[tokio::test]
async fn with_none_mount_release_and_sweep_behave_as_before() {
    let rig = lazy("prov-lazy-calls").await;
    let store = &rig.bench.store;
    assert_eq!(rig.mounted("js.1", 0).await, Rig::path_of("js.1", 0));
    assert!(store.locate_fs(&Rig::place_of("js.1", 0)).is_some());
    rig.provider.release(source("js.1", 0)).unwrap();
    assert!(store.locate_fs(&Rig::place_of("js.1", 0)).is_none());
    assert_eq!(rig.mounted("js.2", 0).await, Rig::path_of("js.2", 0));
    assert_eq!(rig.provider.sweep(AGENT, &[], &[]), Ok(1));
    assert!(store.locate_fs(&Rig::place_of("js.2", 0)).is_none());
    assert!(store.mount_paths().is_empty());
    assert!(rig.served.engine.ensures().is_empty());
    assert_eq!(pack_reads(&rig), 0);
}

/// Asserts that the line the log has at the start of a provider names the key and its mode, for
/// each mode, and that a provider over a store whose mode is `none` is made.
#[tokio::test]
async fn the_start_line_states_the_mode() {
    assert_eq!(
        mode_line(PreparePrefetch::Background),
        "tierstore: mount provider: trees.prepare_prefetch = \"background\": Prepare asks the read path for every pack of a tree"
    );
    assert_eq!(
        mode_line(PreparePrefetch::None),
        "tierstore: mount provider: trees.prepare_prefetch = \"none\": Prepare asks for no pack: the first Mount of a tree opens it"
    );
    let rig = lazy("prov-lazy-start").await;
    let flags = ProviderFlags {
        socket: rig.bench.rig.dir.path().join("provider.sock"),
        mountpoint: MOUNT.into(),
        fetch_timeout: DEFAULT_FETCH_TIMEOUT,
        served: true,
    };
    let provider = Provider::new(
        rig.bench.store.clone(),
        (rig.bench.rig.cache.clone(), rig.served.trees.clone()),
        &flags,
    );
    assert_eq!(
        provider.shared.store.config().prepare_prefetch,
        PreparePrefetch::None
    );
}
