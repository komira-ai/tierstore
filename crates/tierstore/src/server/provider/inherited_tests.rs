//! The trees a process before this one placed, which this process took over (a hand-over): the
//! provider tells the read path of each when it starts and at each take of the cache's write role
//! (`serving.rs`, `resume`), with no session and no ensure; the first `Mount` of such a source
//! opens its session, answers the admission's refusal, and a lost tree; and what the read path is
//! not told of (a tree with no sidecar, a sidecar refused or not read, a source not placed or
//! placed with another tree).

use std::sync::Arc;

use objstore_s3::s3::RequestClass;
use tierstore_fetch_api::TREE_LOST_CAUSE;
use tierstore_fetch_api::engine::WaitOutcome;
use tierstore_fetch_api::entry::EntryStore as _;
use tierstore_list::{TreeListL2, sidecar_key};
use tierstore_tree::{ReadStep, Waited};

use super::serving::{record, resume, resume_path};
use super::sources::LOST_INHERITED;
use super::testing::{READ_ONLY, Rig, settings, sidecar_of, source};
use super::{Provider, ProviderError};
use crate::server::local_cache::Tick;
use crate::server::local_cache::served::testing::{Served, read};
use crate::server::local_cache::testing::until;
use crate::server::local_cache::trees::testing::{Bench, fs_at, open_image};
use crate::server::local_cache::trees::{ImageRequest, TreesConfig};
use crate::server::lock::Received;
use crate::{Op, TreeDigest};

/// A read path with a fake engine and a cache of `budget` bytes on a device with room for every
/// tree: a budget of 1 byte holds no tree (its held limit, 0.8 of it, is 0).
fn read_path(name: &str, budget: u64) -> Served {
    Served::new(&format!("{name}-served"), budget, 1 << 40)
}

/// The tree placed at `path` in `bench`'s store.
fn placed_tree(bench: &Bench, path: &str) -> TreeDigest {
    let Some(placement) = bench
        .store
        .locate_fs(path)
        .and_then(|located| bench.store.placement(&located.placement))
    else {
        panic!("no placement at {path}");
    };
    placement.tree
}

/// A rig whose provider (the process before) prepared and mounted the source `js.1` from the
/// tree's sidecar on a cache with no read path, the read path `served` then attached to the cache,
/// and the provider of the process that took over, which starts over the same tree store.
async fn taken_over(name: &str, budget: u64) -> (Rig, Served, Provider) {
    let rig = Rig::new(name).await;
    rig.mounted("js.1", 0).await;
    let served = read_path(name, budget);
    assert!(rig.bench.rig.cache.serve_trees(served.trees.clone()));
    let next = Provider::with(
        rig.bench.store.clone(),
        rig.bench.rig.cache.clone(),
        settings(),
    );
    (rig, served, next)
}

/// Asserts that a provider that starts over a tree placed from its sidecar before it tells the
/// read path of the source, opens no session and asks no ensure, and holds the tree's groups by
/// name; that a tree placed from its list
/// (no sidecar) is not told of and is remembered as having none; and that a pass after that reads
/// nothing again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_provider_that_starts_tells_the_read_path_of_the_trees_placed_before_it() {
    let rig = Rig::new("prov-inherit-start").await;
    rig.mounted("js.1", 0).await;
    let key = rig
        .put_list(&super::testing::list_of(&rig.bench.pack))
        .await;
    rig.provider
        .prepare(source("js.2", 0), &key, READ_ONLY)
        .expect("prepared");
    rig.provider
        .mount(source("js.2", 0))
        .await
        .expect("mounted");
    let served = read_path("prov-inherit-start", 1 << 40);
    assert!(rig.bench.rig.cache.serve_trees(served.trees.clone()));
    let (one, two) = (Rig::place_of("js.1", 0), Rig::place_of("js.2", 0));
    let listed = placed_tree(&rig.bench, &two);

    let next = Provider::with(
        rig.bench.store.clone(),
        rig.bench.rig.cache.clone(),
        settings(),
    );
    until("the tree with no sidecar is remembered", || {
        next.shared.missing.knows(&listed)
    })
    .await;
    // The pass of the start is done once a pass waited for it.
    resume(&next.shared).await;
    let sidecars = [
        super::testing::sidecar_key_of(&rig.key),
        sidecar_key(listed.as_bytes()),
    ];
    let gets = sidecars
        .clone()
        .map(|key| rig.bench.rig.calls_on(Op::Get, &key));
    resume(&next.shared).await;
    assert_eq!(
        sidecars.map(|key| rig.bench.rig.calls_on(Op::Get, &key)),
        gets,
        "a sidecar read again"
    );
    assert!(served.trees.holds(&one));
    assert!(!served.trees.holds(&two));
    assert!(served.trees.at(&one).is_none(), "no session");
    assert!(served.store.packs().is_empty(), "no pack opened");
    assert!(served.engine.ensures().is_empty());
    // The tree's groups are held by name, with no session (`served/rebuild.rs`): the store's holds
    // are all that is reserved, and the admission holds nothing.
    assert!(served.store.held_bytes() > 0, "the tree is held by name");
    assert_eq!(served.trees.reserved(), served.store.held_bytes());
}

/// Asserts that the first `Mount` of a source the process before placed opens its tree's session
/// (holding its pack, asking no ensure) and answers the source's directory, with no times.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_first_mount_of_a_source_placed_before_opens_its_session() {
    let (_rig, served, next) = taken_over("prov-inherit-mount", 1 << 30).await;
    let path = Rig::place_of("js.1", 0);
    let (dir, timings) = next.mount_timed(source("js.1", 0)).await.expect("mounted");
    assert_eq!(dir, Rig::path_of("js.1", 0));
    assert!(timings.is_none());
    let session = served.trees.at(&path).expect("the mount opened the tree");
    assert_eq!(session.tree().unwrap().image().packs().len(), 1);
    assert!(served.engine.ensures().is_empty());
}

/// Asserts that a `Mount` of a source the process before placed whose tree the admission refuses
/// is answered `UNAVAILABLE` with the admission's reason, and opens nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mount_of_a_source_placed_before_answers_the_refusal_of_the_admission() {
    let (_rig, served, next) = taken_over("prov-inherit-refused", 1).await;
    let answer = next.mount(source("js.1", 0)).await;
    let Err(ProviderError::Unavailable(why)) = answer else {
        panic!("{answer:?}");
    };
    assert!(
        why.starts_with("the cache cannot hold the tree: cache_disk: budget 0, held 0 (0 in use)"),
        "{why}"
    );
    assert!(served.trees.at(&Rig::place_of("js.1", 0)).is_none());
    assert_eq!(served.trees.reserved(), 0);
}

/// Asserts that a `Mount` of a source the process before placed whose tree was lost is answered
/// `UNAVAILABLE` with the cause `tree-lost`, and that the next `Mount` opens a new session.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lost_tree_placed_before_is_answered_tree_lost_and_opened_again() {
    let (_rig, served, next) = taken_over("prov-inherit-lost", 1 << 30).await;
    let path = Rig::place_of("js.1", 0);
    next.mount(source("js.1", 0)).await.expect("mounted");
    let lost = served.trees.at(&path).expect("served");
    let tree = Arc::clone(lost.tree().unwrap());
    let pack = tree.image().packs()[0].id.clone();
    served.engine.set_outcome(pack.clone(), WaitOutcome::Lost);
    let ReadStep::Park(_, wait) = read(&tree, "bin/tool") else {
        panic!("a read of a cell not present parks");
    };
    assert_eq!(tree.wait(&wait).await, Waited::Lost);
    until("the source is failed", || {
        served.trees.failed(&path).is_some()
    })
    .await;
    assert_eq!(
        next.mount(source("js.1", 0)).await,
        Err(ProviderError::Unavailable(format!(
            "{TREE_LOST_CAUSE}: {LOST_INHERITED}"
        )))
    );
    served.engine.set_outcome(pack, WaitOutcome::Ready);
    next.mount(source("js.1", 0)).await.expect("mounted again");
    let again = served.trees.at(&path).expect("served again");
    assert!(!Arc::ptr_eq(&again, &lost), "a new session");
    assert_eq!(served.trees.failed(&path), None);
}

/// Asserts that a take of the cache's write role tells the read path of a tree the process before
/// placed after this process's tree store read its directory, once the store has read it again:
/// before the take, a pass finds nothing to tell.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_take_of_the_write_role_tells_the_read_path_of_trees_placed_since_the_open() {
    let rig = Rig::new("prov-inherit-take").await;
    let cache = &rig.bench.rig;
    let holder = cache.locked();
    let successor = cache.locked();
    let served = read_path("prov-inherit-take", 1 << 40);
    assert!(successor.serve_trees(served.trees.clone()));
    let next = Provider::with(
        Bench::reopen(successor.clone()),
        successor.clone(),
        settings(),
    );
    rig.mounted("js.1", 0).await;
    let path = Rig::place_of("js.1", 0);
    resume(&next.shared).await;
    assert!(!served.trees.holds(&path));

    let (lock, fd) = holder.lock_to_hand().unwrap().unwrap();
    let received = Received::of(fd, &lock).unwrap();
    holder.hand_writes();
    assert_eq!(successor.take_handed(received).unwrap(), Tick::Took);
    until("the read path is told of the tree", || {
        served.trees.holds(&path)
    })
    .await;
    assert!(served.trees.at(&path).is_none(), "no session");
    assert!(served.engine.ensures().is_empty());
}

/// Asserts what the read path is not told of: a source with no placement; a tree whose sidecar is
/// refused (not a list); a tree whose sidecar is not read (over the bound of a list); and a tree
/// that is no longer the one placed at the source's path, or a source the read path knows.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_read_path_is_not_told_of_a_tree_it_cannot_serve() {
    let rig = Rig::with("prov-inherit-not", TreesConfig::default(), |settings| {
        settings.max_list_bytes = 64;
    })
    .await;
    let served = read_path("prov-inherit-not", 1 << 40);
    assert!(rig.bench.rig.cache.serve_trees(served.trees.clone()));
    let shared = &rig.provider.shared;
    let trees = &*served.trees;
    assert!(!resume_path(shared, trees, &Rig::place_of("js.9", 0)).await);

    // A tree whose sidecar is not a list.
    let refused = Rig::place_of("js.1", 0);
    let request = rig.bench.image_request(vec![fs_at(&refused)]);
    let digest = request.digest;
    rig.bench.store.create_image(request).expect("placed");
    let key = sidecar_key(digest.as_bytes());
    rig.bench.rig.put(&key, b"not a tree list").await;
    assert!(!resume_path(shared, trees, &refused).await);
    assert!(!trees.holds(&refused));
    // Its sidecar was asked for as `metadata`, ahead of every read of a pack waiting at the store.
    let classes = &rig.bench.rig.tamper.classes;
    assert_eq!(classes.of(&key, 0), [RequestClass::Metadata]);

    // Another tree, whose sidecar is over the provider's bound of a list.
    let mut list = super::testing::list_of(&rig.bench.pack);
    list.entries.truncate(1);
    let v2 = list.encode_v2().expect("a list");
    let listed = rig.put_list_v2(&list).await;
    let digest = crate::tree_list_digest(&listed).expect("a digest");
    let sidecar = sidecar_of(&rig.bench.pack, &v2);
    assert!(sidecar.len() > 64);
    let over = Rig::place_of("js.2", 0);
    let request = ImageRequest {
        digest,
        image: open_image(v2.into()),
        at: vec![fs_at(&over)],
        ttl: None,
        ready: false,
        staged: None,
    };
    rig.bench.store.create_image(request).expect("placed");
    assert!(!resume_path(shared, trees, &over).await);
    assert!(!trees.holds(&over));
    assert!(
        !shared.missing.knows(&digest),
        "a sidecar not read is not missing"
    );

    // A tree that is not the one placed, and a source the read path knows.
    let list = Arc::new(TreeListL2::open(sidecar).expect("a list"));
    let other = TreeDigest::from_bytes([7; 32]);
    assert!(!record(shared, trees, &over, (other, list.clone())));
    assert!(!trees.holds(&over));
    assert!(record(shared, trees, &over, (digest, list.clone())));
    assert!(!record(shared, trees, &over, (digest, list)));
    assert!(!resume_path(shared, trees, &over).await);
    assert_eq!(trees.tree_at(&over), Some(digest));
}
