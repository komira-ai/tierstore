//! The read path of a node across an update (`docs/design/one-service.md` section 3.2): the
//! instance that takes over opens the packs of the trees the instance it took over from served.
//!
//! Each instance has its own entry store over the one `packs-v2/` directory of the node, and an
//! entry is locked (`flock`) by the store that opened it. The instance taken over from lives on
//! while it drains, so a pack it still had open could not be opened by the successor until it
//! exited. The two instances here are two providers, each with its trees served from a read path
//! of its own over one directory; the hand-over is its `ready` step as the conversation runs it
//! (`handoff/offer.rs`): the cache of the instance taken over from hands its writes over
//! (`LocalCache::hand_writes`), and the successor serves once those have ended
//! (`LocalCache::writes_ended`, which `written` waits for).

use tierstore_fetch_api::entry::Entry as _;
use tierstore_fetch_api::ids::PackId;

use super::testing::{READ_ONLY, Rig, source};
use crate::server::handoff::testing::within;
use crate::server::local_cache::served::testing::Served;

/// A provider over a cache whose trees are served from `served`.
async fn rig_of(name: &str, served: &Served) -> Rig {
    let rig = Rig::new(name).await;
    assert!(rig.bench.rig.cache.serve_trees(served.trees.clone()));
    rig
}

/// The pack of the tree served at the place of the source `index` of `run`.
fn pack_at(served: &Served, run: &str, index: u32) -> PackId {
    let session = served
        .trees
        .at(&Rig::place_of(run, index))
        .unwrap_or_else(|| panic!("no tree is served for {run}"));
    let tree = session.tree().unwrap_or_else(|| panic!("{run} is not mounted"));
    tree.image().packs()[0].id.clone()
}

/// Asserts that a tree mounted by the first instance, whose pack the first had open, is mounted by
/// the second once the first has handed its writes over: the second's `Mount` is answered with the
/// tree's directory, through a session that holds the pack in the second's store, not
/// `UNAVAILABLE` "the tree could not be opened: tree pack 0: the server refused open-pack of ...:
/// UnknownPack"; and the first holds no entry of the pack any more. Catches a successor that cannot
/// open a pack until the instance it took over from has exited.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_the_hand_over_the_second_instance_mounts_a_tree_whose_pack_the_first_had_open() {
    let first_served = Served::new("prov-handed-first-served", 1 << 30, 1 << 40);
    let first = rig_of("prov-handed-first", &first_served).await;
    first.mounted("js.1", 0).await;
    let pack = pack_at(&first_served, "js.1", 0);
    assert!(first_served.store.entry(&pack).is_some());

    let cache = &first.bench.rig.cache;
    cache.hand_writes();
    within("the first instance's writes end", cache.writes_ended()).await;

    let second_served = first_served.beside(1 << 30, 1 << 40);
    let second = rig_of("prov-handed-second", &second_served).await;
    assert_eq!(second.key, first.key, "both instances mount one tree");
    second
        .provider
        .prepare(source("js.2", 0), &second.key, READ_ONLY)
        .expect("prepared");
    match second.provider.mount(source("js.2", 0)).await {
        Ok(path) => assert_eq!(path, Rig::path_of("js.2", 0)),
        Err(why) => panic!("the second instance did not mount the tree: {why:?}"),
    }
    assert_eq!(pack_at(&second_served, "js.2", 0), pack);
    let held = second_served.store.entry(&pack).map(|entry| entry.holders());
    assert_eq!(held, Some(1), "the second's session holds the pack");
    assert!(
        first_served.store.entry(&pack).is_none(),
        "the first let the pack go"
    );
}
