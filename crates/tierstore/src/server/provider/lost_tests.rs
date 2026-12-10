//! A tree served from the read path whose fill is lost fails each source that holds it with the
//! retriable cause `tree-lost`, and its reads fail (`docs/design/fetch-cache-serve.md`, 4.6).

use std::sync::Arc;

use tierstore_fetch_api::TREE_LOST_CAUSE;
use tierstore_fetch_api::engine::WaitOutcome;
use tierstore_tree::{ReadFailure, ReadStep, Waited};

use super::ProviderError;
use super::testing::{READ_ONLY, Rig, list_of, source};
use crate::server::local_cache::served::testing::{Served, read};
use crate::server::local_cache::testing::until;

/// A provider over a cache that serves its trees from a read path with a fake engine.
pub(super) async fn served_rig(name: &str) -> (Rig, Served) {
    let rig = Rig::new(name).await;
    let served = Served::new(&format!("{name}-served"), 1 << 30, 1 << 40);
    assert!(rig.bench.rig.cache.serve_trees(served.trees.clone()));
    (rig, served)
}

/// The answer of a `Mount` of a source whose tree was lost.
const LOST: &str = "tree-lost: the tree's packs could not be read: it is being prepared again";

/// Asserts that the answer of a lost source is its cause, then the provider's words.
#[test]
fn the_answer_of_a_lost_source_is_its_cause_then_the_words_of_the_provider() {
    assert_eq!(LOST, format!("{TREE_LOST_CAUSE}: {}", super::sources::LOST));
}

/// Asserts that once a wait of a tree mounted for two jobs is answered `lost`, both jobs are
/// failed with the cause `tree-lost`, a `Mount` of each answers `UNAVAILABLE` with that cause,
/// and a read of the tree fails as lost (`EIO` on the node's mount).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lost_tree_fails_each_holding_job_with_the_retriable_cause_tree_lost() {
    let (rig, served) = served_rig("prov-lost-two-jobs").await;
    rig.mounted("js.1", 0).await;
    rig.mounted("js.2", 0).await;
    let (one, two) = (Rig::place_of("js.1", 0), Rig::place_of("js.2", 0));
    let session = served.trees.at(&one).expect("the tree is served");
    let other = served.trees.at(&two).expect("the tree is served");
    assert!(Arc::ptr_eq(&session, &other), "one session for the tree");
    let tree = Arc::clone(session.tree().unwrap());
    let pack = tree.image().packs()[0].id.clone();
    served.engine.set_outcome(pack, WaitOutcome::Lost);
    let ReadStep::Park(_, wait) = read(&tree, "bin/tool") else {
        panic!("a read of a cell not present parks");
    };
    assert_eq!(tree.wait(&wait).await, Waited::Lost);
    until("both jobs are failed", || {
        served.trees.failed(&one).is_some() && served.trees.failed(&two).is_some()
    })
    .await;
    assert_eq!(served.trees.failed(&one), Some(TREE_LOST_CAUSE));
    assert_eq!(served.trees.failed(&two), Some(TREE_LOST_CAUSE));
    assert!(matches!(
        read(&tree, "bin/tool"),
        ReadStep::Failed(_, ReadFailure::Lost)
    ));
    for run in ["js.1", "js.2"] {
        let answer = rig.provider.mount(source(run, 0)).await;
        assert_eq!(answer, Err(ProviderError::Unavailable(LOST.to_owned())));
    }
}

/// Asserts that a lost tree fails the sources that hold it and no source of another tree, and
/// that a source failed so is prepared again: its next `Mount` is answered with a new session,
/// whose first served read is timed from that Prepare, not the first one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lost_tree_fails_its_holders_with_tree_lost() {
    let (rig, served) = served_rig("prov-lost-holders").await;
    rig.prepared("js.1", 0);
    rig.prepared("js.2", 0);
    let mut list = list_of(&rig.bench.pack);
    list.entries.truncate(1);
    let key = rig.put_list_v2(&list).await;
    rig.provider
        .prepare(source("js.3", 0), &key, READ_ONLY)
        .expect("prepared");
    for run in ["js.1", "js.2", "js.3"] {
        rig.provider.mount(source(run, 0)).await.expect("mounted");
    }
    let (one, two, three) = (
        Rig::place_of("js.1", 0),
        Rig::place_of("js.2", 0),
        Rig::place_of("js.3", 0),
    );
    let lost = served.trees.at(&one).expect("the tree is served");
    let kept = served.trees.at(&three).expect("the tree is served");
    assert!(!Arc::ptr_eq(&lost, &kept), "two trees, two sessions");
    let tree = Arc::clone(lost.tree().unwrap());
    served
        .engine
        .set_outcome(tree.image().packs()[0].id.clone(), WaitOutcome::Lost);
    let ReadStep::Park(_, wait) = read(&tree, "bin/other") else {
        panic!("a read of a cell not present parks");
    };
    assert_eq!(tree.wait(&wait).await, Waited::Lost);
    until("the holders are failed", || {
        served.trees.failed(&one).is_some() && served.trees.failed(&two).is_some()
    })
    .await;
    assert_eq!(served.trees.failed(&three), None);
    assert!(!kept.is_lost());
    served.clock.advance(2_000);
    assert_eq!(
        rig.provider.mount(source("js.1", 0)).await,
        Err(ProviderError::Unavailable(LOST.to_owned()))
    );
    served
        .engine
        .set_outcome(tree.image().packs()[0].id.clone(), WaitOutcome::Ready);
    rig.provider
        .mount(source("js.1", 0))
        .await
        .expect("mounted again");
    assert_eq!(served.trees.failed(&one), None);
    let again = served.trees.at(&one).expect("the tree is served again");
    assert!(!Arc::ptr_eq(&again, &lost), "a new session");
    assert!(!again.is_lost());
    let tree = again.tree().expect("read through the mount protocol");
    served.publish_first(tree, rig.bench.pack.bytes());
    served.clock.advance(700);
    assert!(matches!(read(tree, "bin/other"), ReadStep::Served(_)));
    assert_eq!(served.touched().1, (1, 0.7));
}

/// Asserts that a source whose tree was lost is failed with the cause `tree-lost` and is no
/// longer one whose first open opens a session: `unopened` is false for it, as for a source the
/// read path holds a session of. Catches a failed source being offered to a new session open
/// before its next `Mount` prepares it again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_source_is_not_one_whose_session_is_to_be_opened() {
    let (rig, served) = served_rig("prov-lost-unopened").await;
    rig.mounted("js.1", 0).await;
    let one = Rig::place_of("js.1", 0);
    let session = served.trees.at(&one).expect("the tree is served");
    let tree = Arc::clone(session.tree().unwrap());
    let pack = tree.image().packs()[0].id.clone();
    served.engine.set_outcome(pack, WaitOutcome::Lost);
    let ReadStep::Park(_, wait) = read(&tree, "bin/tool") else {
        panic!("a read of a cell not present parks");
    };
    assert_eq!(tree.wait(&wait).await, Waited::Lost);
    until("the job is failed", || served.trees.failed(&one).is_some()).await;
    assert_eq!(served.trees.failed(&one), Some(TREE_LOST_CAUSE));
    assert!(!served.trees.unopened(&one));
}
